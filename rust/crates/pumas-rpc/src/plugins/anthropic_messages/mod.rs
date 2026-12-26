//! The Anthropic Messages family (ADR 0018 section 3): chat over
//! `POST /v1/messages`, from and to OpenAI's chat form.
//!
//! What the API has no place for is refused by name, never dropped. Prompt
//! caching (`cache_control` on a message part), `top_k` and `thinking` are
//! the API's own and are passed on. The API wants the thinking that led to a
//! tool call back as it was signed: a message has those blocks in
//! `extra_content.anthropic.thinking_blocks`. Reasoning sent back without them
//! is left out.

use super::remote::{
    asks_for_cache, chooses_other_model, count, data_url, envelope, is_neutral, refusal_words,
    served_tier, shown_usage, stop_list, Adapter, Answer, Asked, Call, Events, Most, Unusable,
    Usage, ADDED_INSTRUCTIONS,
};
use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{RemoteModality, RemoteProviderManifest};
use pumas_library::remote_providers::cost::{CacheWrites, Used};
use serde_json::{json, Map, Value};

pub(crate) struct AnthropicMessages;

const PATH: &str = "/v1/messages";

impl Adapter for AnthropicMessages {
    fn serves(&self, _manifest: &RemoteProviderManifest, endpoint: GatewayEndpointKey) -> bool {
        endpoint == GatewayEndpointKey::Chat
    }

    fn call(&self, asked: Asked<'_>) -> Result<Call, String> {
        let asked_for = &asked.body;
        chooses_other_model(asked_for)?;
        let mut most = Most {
            answers: 1,
            ..Most::default()
        };
        let limits = [
            count(asked_for, "max_tokens")?,
            count(asked_for, "max_completion_tokens")?,
        ];
        most.output_tokens = limits.into_iter().flatten().max();
        let max_tokens = most.output_tokens.or(asked.model.max_output_tokens).ok_or(
            "the provider needs an output limit and states none for this model. Set max_tokens",
        )?;
        let Value::Object(mut body) = json!({
            "model": asked.model.provider_model_id,
            "max_tokens": max_tokens,
            // The account's own agreements have prices no page states.
            "service_tier": "standard_only",
        }) else {
            return Err("the request could not be made".into());
        };
        let mut no_parallel_tools = false;
        for (name, value) in asked_for.iter().filter(|(_, value)| !value.is_null()) {
            match name.as_str() {
                "model" | "max_tokens" | "max_completion_tokens" | "stream_options" => {}
                "messages" => {
                    let (system, messages) = messages(value, &mut most)?;
                    if !system.is_empty() {
                        body.insert("system".into(), system.into());
                    }
                    body.insert("messages".into(), messages.into());
                }
                "stream" | "temperature" | "top_p" | "top_k" | "thinking" => {
                    body.insert(name.clone(), value.clone());
                }
                "stop" => {
                    body.insert("stop_sequences".into(), json!(stop_list(value)?));
                }
                "tools" => {
                    let tools = tools(value)?;
                    if !tools.is_empty() {
                        most.adds_tokens = ADDED_INSTRUCTIONS;
                        body.insert("tools".into(), tools.into());
                    }
                }
                "tool_choice" => {
                    body.insert("tool_choice".into(), tool_choice(value)?);
                }
                "parallel_tool_calls" => no_parallel_tools = value == &json!(false),
                "reasoning_effort" => match value.as_str() {
                    Some("none") => {
                        return Err(
                            "reasoning_effort \"none\" is not something this provider takes".into(),
                        )
                    }
                    // The API's lowest is `low`.
                    Some("minimal") => output_config(&mut body)["effort"] = json!("low"),
                    _ => output_config(&mut body)["effort"] = value.clone(),
                },
                "response_format" => {
                    match value["type"].as_str() {
                        Some("text") => {}
                        Some("json_schema") => {
                            most.adds_tokens = ADDED_INSTRUCTIONS;
                            output_config(&mut body)["format"] = json!({
                                "type": "json_schema",
                                "schema": value["json_schema"]["schema"],
                            });
                        }
                        _ => return Err(
                            "this provider answers in JSON only by a schema: response_format must \
                             be of type json_schema"
                                .into(),
                        ),
                    }
                }
                "user" => {
                    body.insert("metadata".into(), json!({"user_id": value}));
                }
                _ if is_neutral(name, value) => {}
                _ => return Err(format!("this provider does not take {name:?}")),
            }
        }
        if !body.contains_key("messages") {
            return Err("the request needs a list of \"messages\"".into());
        }
        if no_parallel_tools && body.contains_key("tools") {
            let choice = body
                .entry("tool_choice")
                .or_insert_with(|| json!({"type": "auto"}));
            if choice["type"] != "none" {
                choice["disable_parallel_tool_use"] = json!(true);
            }
        }
        if asks_for_cache(&Value::Object(body.clone())) {
            most.cache_writes = CacheWrites::Asked;
        }
        Ok(Call {
            path: PATH.into(),
            body,
            most,
        })
    }

    fn answer(
        &self,
        _manifest: &RemoteProviderManifest,
        _endpoint: GatewayEndpointKey,
        answer: Map<String, Value>,
    ) -> Result<Answer, Unusable> {
        let answer = Value::Object(answer);
        if answer["type"] == "error" {
            return Err(Unusable::Error(answer["error"].clone()));
        }
        let blocks = answer["content"]
            .as_array()
            .ok_or(Unusable::Invalid("it holds no result"))?;
        let mut message = Map::from_iter([("role".to_owned(), json!("assistant"))]);
        let (mut text, mut thinking, mut calls) = (String::new(), String::new(), Vec::new());
        let signed: Vec<_> = blocks.iter().filter_map(thinking_block).collect();
        for block in blocks {
            match block["type"].as_str() {
                Some("text") => text.push_str(block["text"].as_str().unwrap_or_default()),
                Some("thinking") => {
                    thinking.push_str(block["thinking"].as_str().unwrap_or_default());
                }
                Some("tool_use") => calls.push(json!({
                    "id": block["id"],
                    "type": "function",
                    "function": {
                        "name": block["name"],
                        "arguments": block["input"].to_string(),
                    },
                })),
                _ => {}
            }
        }
        let wrote = !blocks.is_empty();
        message.insert(
            "content".into(),
            match text.is_empty() && !calls.is_empty() {
                true => Value::Null,
                false => text.into(),
            },
        );
        if !thinking.is_empty() {
            message.insert("reasoning_content".into(), thinking.into());
        }
        if !signed.is_empty() {
            message.insert("extra_content".into(), thinking_blocks(signed));
        }
        if !calls.is_empty() {
            message.insert("tool_calls".into(), calls.into());
        }
        let mut figures = Figures::default();
        figures.take(&answer["usage"]);
        let usage = figures.usage(wrote);
        let id = answer["id"].as_str().unwrap_or_default();
        let mut body = envelope(id, "chat.completion", chrono::Utc::now().timestamp());
        body.insert(
            "choices".into(),
            json!([{
                "index": 0,
                "message": message,
                "finish_reason": finish_reason(answer["stop_reason"].as_str()),
            }]),
        );
        if let Some(usage) = &usage {
            body.insert("usage".into(), usage.shown.clone());
        }
        Ok(Answer {
            body,
            usage,
            images: 0,
        })
    }

    fn events(
        &self,
        _manifest: &RemoteProviderManifest,
        _endpoint: GatewayEndpointKey,
        _answers: u64,
        with_usage: bool,
    ) -> Box<dyn Events> {
        Box::new(Stream {
            with_usage,
            id: String::new(),
            created: chrono::Utc::now().timestamp(),
            calls: 0,
            bare_call: false,
            thinking: Value::Null,
            thoughts: 0,
            wrote: false,
            figures: Figures::default(),
            finished: false,
            done: false,
        })
    }
}

/// What the API needs back of a thinking block. `None`: it is no whole one.
fn thinking_block(block: &Value) -> Option<Value> {
    let text = |name: &str| block[name].as_str().filter(|text| !text.is_empty());
    match block["type"].as_str()? {
        "thinking" => Some(json!({
            "type": "thinking",
            "thinking": block["thinking"].as_str().unwrap_or_default(),
            "signature": text("signature")?,
        })),
        "redacted_thinking" => Some(json!({"type": "redacted_thinking", "data": text("data")?})),
        _ => None,
    }
}

fn thinking_blocks(blocks: Vec<Value>) -> Value {
    json!({"anthropic": {"thinking_blocks": blocks}})
}

fn output_config(body: &mut Map<String, Value>) -> &mut Value {
    body.entry("output_config").or_insert_with(|| json!({}))
}

/// The system text and the turns of a chat.
fn messages(messages: &Value, most: &mut Most) -> Result<(Vec<Value>, Vec<Value>), String> {
    let messages = messages.as_array().ok_or("messages must be a list")?;
    let (mut system, mut turns) = (Vec::new(), Vec::<Value>::new());
    for (index, message) in messages.iter().enumerate() {
        let wrong = |what: &str| format!("messages[{index}]: {what}");
        let mut blocks = content(&message["content"], most).map_err(|what| wrong(&what))?;
        let role = match message["role"].as_str() {
            Some("system" | "developer") => {
                system.append(&mut blocks);
                continue;
            }
            Some("user") => "user",
            Some("assistant") => {
                let refusal = refusal_words(message).map_err(|what| wrong(&what))?;
                if !matches!(
                    message["images"].as_array().map(Vec::as_slice),
                    None | Some([])
                ) {
                    return Err(wrong("this provider does not take a message's \"images\""));
                }
                // They come first in an answer, in this order.
                let signed = &message["extra_content"]["anthropic"]["thinking_blocks"];
                let signed = signed.as_array().into_iter().flatten().map(|block| {
                    thinking_block(block)
                        .ok_or_else(|| wrong("a thinking block is not as the provider sent it"))
                });
                blocks.splice(0..0, signed.collect::<Result<Vec<_>, _>>()?);
                blocks.extend(refusal.map(|words| json!({"type": "text", "text": words})));
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    let function = &call["function"];
                    let input: Value = match function["arguments"].as_str() {
                        None | Some("") => json!({}),
                        Some(arguments) => serde_json::from_str(arguments)
                            .map_err(|_| wrong("a tool call's arguments are not JSON"))?,
                    };
                    blocks.push(json!({
                        "type": "tool_use",
                        "id": call["id"],
                        "name": function["name"],
                        "input": input,
                    }));
                }
                "assistant"
            }
            Some("tool") => {
                blocks = vec![json!({
                    "type": "tool_result",
                    "tool_use_id": message["tool_call_id"],
                    "content": blocks,
                })];
                "user"
            }
            _ => return Err(wrong("the role is not one this provider takes")),
        };
        if blocks.is_empty() {
            continue;
        }
        // All results of one turn's tool calls belong in one message.
        match turns.last_mut().filter(|turn| turn["role"] == role) {
            Some(turn) => {
                if let Some(earlier) = turn["content"].as_array_mut() {
                    earlier.append(&mut blocks);
                }
            }
            None => turns.push(json!({"role": role, "content": blocks})),
        }
    }
    if turns.is_empty() {
        return Err("messages must hold at least one that is not a system message".into());
    }
    Ok((system, turns))
}

/// A message's content as blocks.
fn content(content: &Value, most: &mut Most) -> Result<Vec<Value>, String> {
    let parts = match content {
        Value::Null => return Ok(Vec::new()),
        Value::String(text) if text.is_empty() => return Ok(Vec::new()),
        Value::String(text) => return Ok(vec![json!({"type": "text", "text": text})]),
        Value::Array(parts) => parts,
        _ => return Err("the content must be text or a list of parts".into()),
    };
    parts
        .iter()
        .map(|part| {
            let mut block = match part["type"].as_str() {
                Some("text") => json!({"type": "text", "text": part["text"]}),
                Some("image_url") => {
                    let url = part["image_url"]["url"]
                        .as_str()
                        .ok_or("an image needs a url")?;
                    let source = match data_url(url) {
                        Some((kind, data)) => {
                            json!({"type": "base64", "media_type": kind, "data": data})
                        }
                        None => json!({"type": "url", "url": url}),
                    };
                    most.input_images += 1;
                    most.media.insert(RemoteModality::Image);
                    most.adds_input = Some("images in a prompt");
                    json!({"type": "image", "source": source})
                }
                kind => {
                    return Err(format!(
                        "this provider does not take a part of type {:?}",
                        kind.unwrap_or("none")
                    ))
                }
            };
            if let Some(cache) = part.get("cache_control").filter(|cache| !cache.is_null()) {
                block["cache_control"] = cache.clone();
            }
            Ok(block)
        })
        .collect()
}

fn tools(tools: &Value) -> Result<Vec<Value>, String> {
    let tools = tools.as_array().ok_or("tools must be a list")?;
    tools
        .iter()
        .map(|tool| {
            if tool["type"] != "function" {
                return Err("this provider takes only tools of type \"function\" here".into());
            }
            let function = &tool["function"];
            let mut taken = json!({
                "name": function["name"],
                "input_schema": match &function["parameters"] {
                    Value::Null => json!({"type": "object"}),
                    parameters => parameters.clone(),
                },
            });
            for name in ["description", "strict"] {
                if !function[name].is_null() {
                    taken[name] = function[name].clone();
                }
            }
            if !tool["cache_control"].is_null() {
                taken["cache_control"] = tool["cache_control"].clone();
            }
            Ok(taken)
        })
        .collect()
}

fn tool_choice(choice: &Value) -> Result<Value, String> {
    Ok(match (choice.as_str(), &choice["function"]["name"]) {
        (Some("auto"), _) => json!({"type": "auto"}),
        (Some("required"), _) => json!({"type": "any"}),
        (Some("none"), _) => json!({"type": "none"}),
        (None, Value::String(name)) => json!({"type": "tool", "name": name}),
        _ => return Err("tool_choice must be auto, required, none or a function".into()),
    })
}

fn finish_reason(reason: Option<&str>) -> &'static str {
    match reason {
        Some("max_tokens" | "model_context_window_exceeded") => "length",
        Some("tool_use") => "tool_calls",
        Some("refusal") => "content_filter",
        _ => "stop",
    }
}

/// The figures of an answer. A stream sends them in two parts, the later one
/// with what has changed.
#[derive(Default)]
struct Figures {
    fields: Map<String, Value>,
}

impl Figures {
    fn take(&mut self, usage: &Value) {
        for (name, value) in usage.as_object().into_iter().flatten() {
            if !value.is_null() {
                self.fields.insert(name.clone(), value.clone());
            }
        }
    }

    /// `None` when they cannot be right.
    fn usage(&self, wrote: bool) -> Option<Usage> {
        let figure = |pointer: &str| -> Option<u64> {
            let mut names = pointer.split('/');
            let mut value = self.fields.get(names.next()?);
            for name in names {
                value = value.and_then(|value| value.get(name));
            }
            value.map_or(Some(0), Value::as_u64)
        };
        let word = |name: &str| self.fields.get(name).and_then(Value::as_str);
        let (read, written) = (
            figure("cache_read_input_tokens")?,
            figure("cache_creation_input_tokens")?,
        );
        let mut used = Used {
            input_tokens: figure("input_tokens")?
                .checked_add(read)?
                .checked_add(written)?,
            cached_input_tokens: read,
            cache_write_tokens: written,
            long_cache_write_tokens: Some(figure("cache_creation/ephemeral_1h_input_tokens")?),
            output_tokens: figure("output_tokens")?,
            reasoning_tokens: figure("output_tokens_details/thinking_tokens")?,
            tier: served_tier(word("service_tier")),
            ..Used::default()
        };
        let tools = self
            .fields
            .get("server_tool_use")
            .and_then(Value::as_object);
        if tools.is_some_and(|tools| tools.values().any(|uses| uses.as_u64() != Some(0))) {
            used.uncounted = Some("the provider used tools of its own".into());
        }
        // Where the model ran and how fast change the price.
        let place = word("inference_geo").filter(|geo| !matches!(*geo, "global" | "not_available"));
        let speed = word("speed").filter(|speed| *speed != "standard");
        if let Some(what) = place.or(speed) {
            used.uncounted = Some(format!("the price of {what:?} is not known"));
        }
        let agree = used.long_cache_write_tokens <= Some(written)
            && used.reasoning_tokens <= used.output_tokens
            && used.input_tokens > 0
            && (used.output_tokens > 0 || !wrote);
        agree.then(|| Usage {
            shown: shown_usage(&used),
            used,
            cost: None,
        })
    }
}

struct Stream {
    with_usage: bool,
    id: String,
    created: i64,
    /// Tool calls begun so far.
    calls: u64,
    /// The last one has no arguments yet.
    bare_call: bool,
    /// The thinking block that is under way.
    thinking: Value,
    /// Thinking blocks completed so far.
    thoughts: u64,
    wrote: bool,
    figures: Figures,
    finished: bool,
    done: bool,
}

impl Stream {
    fn chunk(&self, delta: Value, finish: Option<&str>) -> Map<String, Value> {
        let mut chunk = envelope(&self.id, "chat.completion.chunk", self.created);
        chunk.insert(
            "choices".into(),
            json!([{"index": 0, "delta": delta, "finish_reason": finish}]),
        );
        chunk
    }

    /// More of the last tool call's arguments.
    fn arguments(&self, part: &str) -> Map<String, Value> {
        let index = self.calls.saturating_sub(1);
        let call = json!({"index": index, "function": {"arguments": part}});
        self.chunk(json!({"tool_calls": [call]}), None)
    }
}

impl Events for Stream {
    fn read(&mut self, data: &str) -> Result<Vec<Map<String, Value>>, Unusable> {
        let event: Value = serde_json::from_str(data)
            .map_err(|_| Unusable::Invalid("an event is not a JSON object"))?;
        let one = |chunk| Ok(vec![chunk]);
        match event["type"].as_str() {
            Some("error") => Err(Unusable::Error(event["error"].clone())),
            Some("message_start") => {
                let message = &event["message"];
                self.id = message["id"].as_str().unwrap_or_default().to_owned();
                self.figures.take(&message["usage"]);
                one(self.chunk(json!({"role": "assistant", "content": ""}), None))
            }
            Some("content_block_start") if event["content_block"]["type"] == "tool_use" => {
                let (block, index) = (&event["content_block"], self.calls);
                self.calls += 1;
                self.bare_call = true;
                self.wrote = true;
                one(self.chunk(
                    json!({"tool_calls": [{
                        "index": index,
                        "id": block["id"],
                        "type": "function",
                        "function": {"name": block["name"], "arguments": ""},
                    }]}),
                    None,
                ))
            }
            Some("content_block_start") => {
                self.thinking = event["content_block"].clone();
                Ok(Vec::new())
            }
            Some("content_block_delta") => {
                let delta = &event["delta"];
                self.wrote = true;
                for name in ["thinking", "signature"] {
                    if let (Some(block), Some(part)) =
                        (self.thinking.as_object_mut(), delta[name].as_str())
                    {
                        match block.entry(name).or_insert_with(|| "".into()) {
                            Value::String(text) => text.push_str(part),
                            wrong => *wrong = part.into(),
                        }
                    }
                }
                match delta["type"].as_str() {
                    Some("text_delta") => one(self.chunk(json!({"content": delta["text"]}), None)),
                    Some("thinking_delta") => {
                        one(self.chunk(json!({"reasoning_content": delta["thinking"]}), None))
                    }
                    Some("input_json_delta") if self.calls > 0 => {
                        let part = delta["partial_json"].as_str().unwrap_or_default();
                        self.bare_call &= part.is_empty();
                        one(self.arguments(part))
                    }
                    _ => Ok(Vec::new()),
                }
            }
            // OpenAI's clients read the arguments as JSON, also when a tool
            // takes none.
            Some("content_block_stop") if std::mem::take(&mut self.bare_call) => {
                one(self.arguments("{}"))
            }
            Some("content_block_stop") => {
                let Some(mut block) = thinking_block(&std::mem::take(&mut self.thinking)) else {
                    return Ok(Vec::new());
                };
                // OpenAI's clients put a list together by its indexes.
                block["index"] = self.thoughts.into();
                self.thoughts += 1;
                one(self.chunk(json!({"extra_content": thinking_blocks(vec![block])}), None))
            }
            Some("message_delta") => {
                self.figures.take(&event["usage"]);
                match event["delta"]["stop_reason"].as_str() {
                    Some(reason) if !self.finished => {
                        self.finished = true;
                        one(self.chunk(json!({}), Some(finish_reason(Some(reason)))))
                    }
                    _ => Ok(Vec::new()),
                }
            }
            Some("message_stop") => {
                self.done = true;
                let mut chunks = Vec::new();
                if let Some(usage) = self.usage().filter(|_| self.with_usage) {
                    let mut chunk = envelope(&self.id, "chat.completion.chunk", self.created);
                    chunk.insert("usage".into(), usage.shown);
                    chunks.push(chunk);
                }
                Ok(chunks)
            }
            Some(_) => Ok(Vec::new()),
            None => Err(Unusable::Invalid("an event has no type")),
        }
    }

    fn ended(&self) -> bool {
        self.done
    }

    fn finished(&self) -> bool {
        self.finished && self.done
    }

    fn usage(&self) -> Option<Usage> {
        self.figures.usage(self.wrote)
    }

    fn images(&self) -> u64 {
        0
    }
}

#[cfg(test)]
mod tests;
