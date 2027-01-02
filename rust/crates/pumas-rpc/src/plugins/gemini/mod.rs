//! The Gemini family (ADR 0018 section 3): chat over `generateContent`, from
//! and to OpenAI's chat form.
//!
//! What the API has no place for is refused by name, never dropped, except
//! the reasoning of an earlier answer. Images in an answer are in the
//! message's `images`, where OpenRouter's chat API has them, and go back from
//! there. A `thoughtSignature`, which the model needs back, travels in the
//! `extra_content.google.thought_signature` of its tool call, where Google's
//! own OpenAI-compatible API has it, of its image or of the message.

use super::remote::{
    chooses_other_model, count, data_url, envelope, is_neutral, refusal_words, served_tier,
    shown_usage, stop_list, Adapter, Answer, Asked, Call, Events, Most, Unusable, Usage,
    ADDED_INSTRUCTIONS,
};
use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{RemoteModality, RemoteProviderManifest};
use pumas_library::remote_providers::cost::Used;
use serde_json::{json, Map, Value};
use std::collections::{BTreeSet, HashMap};

pub(crate) struct Gemini;

impl Adapter for Gemini {
    fn serves(&self, _manifest: &RemoteProviderManifest, endpoint: GatewayEndpointKey) -> bool {
        endpoint == GatewayEndpointKey::Chat
    }

    fn signs_tool_calls(&self) -> bool {
        true
    }

    fn call(&self, asked: Asked<'_>) -> Result<Call, String> {
        let asked_for = &asked.body;
        chooses_other_model(asked_for)?;
        let model = &asked.model.provider_model_id;
        let plain = |ch: char| ch.is_ascii_alphanumeric() || "-_.".contains(ch);
        if model.is_empty() || !model.chars().all(plain) {
            return Err("the model's name cannot be part of an address".into());
        }
        let limits = [
            count(asked_for, "max_tokens")?,
            count(asked_for, "max_completion_tokens")?,
        ];
        let answers = count(asked_for, "n")?.unwrap_or(1);
        let mut most = Most {
            answers,
            output_tokens: limits.into_iter().flatten().max(),
            ..Most::default()
        };
        let mut config = Map::new();
        let mut body = Map::new();
        if let Some(tokens) = most.output_tokens {
            config.insert("maxOutputTokens".into(), json!(tokens));
        }
        if answers > 1 {
            config.insert("candidateCount".into(), json!(answers));
        }
        let mut stream = false;
        for (name, value) in asked_for.iter().filter(|(_, value)| !value.is_null()) {
            let own_name = match name.as_str() {
                "temperature" => Some("temperature"),
                "top_p" => Some("topP"),
                "top_k" => Some("topK"),
                "seed" => Some("seed"),
                "presence_penalty" => Some("presencePenalty"),
                "frequency_penalty" => Some("frequencyPenalty"),
                _ => None,
            };
            if let Some(own_name) = own_name {
                config.insert(own_name.into(), value.clone());
                continue;
            }
            match name.as_str() {
                "model" | "max_tokens" | "max_completion_tokens" | "n" | "stream_options" => {}
                "stream" => stream = value == &json!(true),
                "messages" => {
                    let (system, contents) = contents(value, &mut most)?;
                    if !system.is_empty() {
                        body.insert("systemInstruction".into(), json!({"parts": system}));
                    }
                    body.insert("contents".into(), contents.into());
                }
                "stop" => {
                    config.insert("stopSequences".into(), json!(stop_list(value)?));
                }
                "tools" => {
                    let functions = functions(value)?;
                    if !functions.is_empty() {
                        most.adds_tokens = ADDED_INSTRUCTIONS;
                        body.insert("tools".into(), json!([{"functionDeclarations": functions}]));
                    }
                }
                "tool_choice" => {
                    let config = calling_config(value)?;
                    body.insert(
                        "toolConfig".into(),
                        json!({"functionCallingConfig": config}),
                    );
                }
                "reasoning_effort" => {
                    config.insert("thinkingConfig".into(), json!({"thinkingLevel": value}));
                }
                "response_format" => match value["type"].as_str() {
                    Some("text") => {}
                    Some("json_object") => {
                        config.insert("responseMimeType".into(), json!("application/json"));
                    }
                    Some("json_schema") => {
                        most.adds_tokens = ADDED_INSTRUCTIONS;
                        config.insert("responseMimeType".into(), json!("application/json"));
                        config.insert(
                            "responseJsonSchema".into(),
                            value["json_schema"]["schema"].clone(),
                        );
                    }
                    _ => return Err("response_format is not of a type this provider takes".into()),
                },
                // The API always lets a model call several functions.
                "parallel_tool_calls" if value == &json!(true) => {}
                _ if is_neutral(name, value) => {}
                _ => return Err(format!("this provider does not take {name:?}")),
            }
        }
        if !body.contains_key("contents") {
            return Err("the request needs a list of \"messages\"".into());
        }
        if !config.is_empty() {
            body.insert("generationConfig".into(), config.into());
        }
        let action = if stream {
            "streamGenerateContent?alt=sse"
        } else {
            "generateContent"
        };
        Ok(Call {
            path: format!("/v1beta/models/{model}:{action}"),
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
        let mut reader = Reader::default();
        let mut choices = Vec::new();
        for part in reader.read(&answer)? {
            let mut message = part.message;
            message.insert("role".into(), json!("assistant"));
            if !message.contains_key("content") {
                let calls = message.contains_key("tool_calls");
                message.insert(
                    "content".into(),
                    if calls { Value::Null } else { json!("") },
                );
            }
            choices.push(json!({
                "index": part.index,
                "message": message,
                "finish_reason": part.finish.unwrap_or("stop"),
            }));
        }
        if choices.is_empty() {
            return Err(Unusable::Invalid("it holds no result"));
        }
        let usage = reader.usage();
        let mut body = envelope(
            &reader.id,
            "chat.completion",
            chrono::Utc::now().timestamp(),
        );
        body.insert("choices".into(), choices.into());
        if let Some(usage) = &usage {
            body.insert("usage".into(), usage.shown.clone());
        }
        Ok(Answer {
            body,
            usage,
            images: reader.images.values().sum(),
        })
    }

    fn events(
        &self,
        _manifest: &RemoteProviderManifest,
        _endpoint: GatewayEndpointKey,
        answers: u64,
        with_usage: bool,
    ) -> Box<dyn Events> {
        Box::new(Stream {
            answers,
            with_usage,
            created: chrono::Utc::now().timestamp(),
            reader: Reader::default(),
            begun: BTreeSet::new(),
        })
    }
}

/// The system text and the turns of a chat.
fn contents(messages: &Value, most: &mut Most) -> Result<(Vec<Value>, Vec<Value>), String> {
    let messages = messages.as_array().ok_or("messages must be a list")?;
    let (mut system, mut turns) = (Vec::new(), Vec::<Value>::new());
    // A result names the function it is of, not only the call.
    let mut called: HashMap<&str, &Value> = HashMap::new();
    for (index, message) in messages.iter().enumerate() {
        let wrong = |what: &str| format!("messages[{index}]: {what}");
        let mut parts = parts(&message["content"], most).map_err(|what| wrong(&what))?;
        let role = match message["role"].as_str() {
            Some("system" | "developer") => {
                system.append(&mut parts);
                continue;
            }
            Some("user") => "user",
            Some("assistant") => {
                let refusal = refusal_words(message).map_err(|what| wrong(&what))?;
                parts.extend(refusal.map(|words| json!({"text": words})));
                if let Some(first) = parts.first_mut() {
                    put_signature(first, message);
                }
                for image in message["images"].as_array().into_iter().flatten() {
                    let mut part = image_part(image, most).map_err(|what| wrong(&what))?;
                    put_signature(&mut part, image);
                    parts.push(part);
                }
                for call in message["tool_calls"].as_array().into_iter().flatten() {
                    let function = &call["function"];
                    let arguments: Value = match function["arguments"].as_str() {
                        None | Some("") => json!({}),
                        Some(arguments) => serde_json::from_str(arguments)
                            .map_err(|_| wrong("a tool call's arguments are not JSON"))?,
                    };
                    if let Some(id) = call["id"].as_str() {
                        called.insert(id, &function["name"]);
                    }
                    let mut part = json!({
                        "functionCall": {"name": function["name"], "args": arguments},
                    });
                    put_signature(&mut part, call);
                    parts.push(part);
                }
                "model"
            }
            Some("tool") => {
                let name = message["tool_call_id"]
                    .as_str()
                    .and_then(|id| called.get(id))
                    .ok_or_else(|| wrong("no earlier message made the tool call it answers"))?;
                if parts.iter().any(|part| part["text"].is_null()) {
                    return Err(wrong("this provider takes only text as a tool's result"));
                }
                let text: String = parts
                    .iter()
                    .filter_map(|part| part["text"].as_str())
                    .collect();
                let result = serde_json::from_str::<Value>(&text)
                    .ok()
                    .filter(Value::is_object)
                    .unwrap_or_else(|| json!({"result": text}));
                parts = vec![json!({"functionResponse": {"name": name, "response": result}})];
                "user"
            }
            _ => return Err(wrong("the role is not one this provider takes")),
        };
        if parts.is_empty() {
            continue;
        }
        match turns.last_mut().filter(|turn| turn["role"] == role) {
            Some(turn) => {
                if let Some(earlier) = turn["parts"].as_array_mut() {
                    earlier.append(&mut parts);
                }
            }
            None => turns.push(json!({"role": role, "parts": parts})),
        }
    }
    if turns.is_empty() {
        return Err("messages must hold at least one that is not a system message".into());
    }
    Ok((system, turns))
}

/// Gives a part back the signature that came with it.
fn put_signature(part: &mut Value, from: &Value) {
    let signature = &from["extra_content"]["google"]["thought_signature"];
    if !signature.is_null() {
        part["thoughtSignature"] = signature.clone();
    }
}

fn signed(signature: &Value) -> Value {
    json!({"google": {"thought_signature": signature}})
}

fn image_part(part: &Value, most: &mut Most) -> Result<Value, String> {
    let (kind, data) = part["image_url"]["url"]
        .as_str()
        .and_then(data_url)
        .ok_or("this provider takes an image only as a base64 data URL")?;
    holds(most, RemoteModality::Image);
    Ok(json!({"inlineData": {"mimeType": kind, "data": data}}))
}

fn holds(most: &mut Most, kind: RemoteModality) {
    most.media.insert(kind);
    most.adds_input = Some("images or audio in a prompt");
    most.input_images += u64::from(kind == RemoteModality::Image);
}

/// A message's content as parts.
fn parts(content: &Value, most: &mut Most) -> Result<Vec<Value>, String> {
    let parts = match content {
        Value::Null => return Ok(Vec::new()),
        Value::String(text) if text.is_empty() => return Ok(Vec::new()),
        Value::String(text) => return Ok(vec![json!({"text": text})]),
        Value::Array(parts) => parts,
        _ => return Err("the content must be text or a list of parts".into()),
    };
    parts
        .iter()
        .map(|part| match part["type"].as_str() {
            Some("text") => Ok(json!({"text": part["text"]})),
            Some("image_url") => image_part(part, most),
            Some("input_audio") => {
                let audio = &part["input_audio"];
                let format = audio["format"].as_str().ok_or("audio needs a format")?;
                holds(most, RemoteModality::Audio);
                Ok(json!({"inlineData": {
                    "mimeType": format!("audio/{format}"),
                    "data": audio["data"],
                }}))
            }
            kind => Err(format!(
                "this provider does not take a part of type {:?}",
                kind.unwrap_or("none")
            )),
        })
        .collect()
}

fn functions(tools: &Value) -> Result<Vec<Value>, String> {
    let tools = tools.as_array().ok_or("tools must be a list")?;
    tools
        .iter()
        .map(|tool| {
            if tool["type"] != "function" {
                return Err("this provider takes only tools of type \"function\" here".into());
            }
            let function = &tool["function"];
            let mut taken = json!({"name": function["name"]});
            for (from, to) in [
                ("description", "description"),
                ("parameters", "parametersJsonSchema"),
            ] {
                if !function[from].is_null() {
                    taken[to] = function[from].clone();
                }
            }
            Ok(taken)
        })
        .collect()
}

fn calling_config(choice: &Value) -> Result<Value, String> {
    Ok(match (choice.as_str(), &choice["function"]["name"]) {
        (Some("auto"), _) => json!({"mode": "AUTO"}),
        (Some("required"), _) => json!({"mode": "ANY"}),
        (Some("none"), _) => json!({"mode": "NONE"}),
        (None, Value::String(name)) => json!({"mode": "ANY", "allowedFunctionNames": [name]}),
        _ => return Err("tool_choice must be auto, required, none or a function".into()),
    })
}

/// What one response adds to one answer.
struct Part {
    index: u64,
    /// The message's or delta's fields, without its role.
    message: Map<String, Value>,
    finish: Option<&'static str>,
}

/// Reads responses. Those of a stream follow each other.
#[derive(Default)]
struct Reader {
    id: String,
    usage: Value,
    wrote: bool,
    /// An answer holds an image.
    pictured: bool,
    /// An answer rests on a search, which has a price of its own.
    searched: bool,
    /// Tool calls so far, by answer.
    calls: HashMap<u64, u64>,
    /// Images so far, by answer.
    images: HashMap<u64, u64>,
    /// The answers whose text came with a signature. OpenAI's clients would
    /// join a second one to the first.
    signed: BTreeSet<u64>,
    finished: BTreeSet<u64>,
}

impl Reader {
    fn read(&mut self, response: &Value) -> Result<Vec<Part>, Unusable> {
        if !response["error"].is_null() {
            return Err(Unusable::Error(response["error"].clone()));
        }
        if let Some(id) = response["responseId"].as_str() {
            self.id = id.to_owned();
        }
        if response["usageMetadata"].is_object() {
            self.usage = response["usageMetadata"].clone();
        }
        // A refused prompt has a reason and no answer.
        if !response["promptFeedback"]["blockReason"].is_null() {
            self.finished.insert(0);
            return Ok(vec![Part {
                index: 0,
                message: Map::new(),
                finish: Some("content_filter"),
            }]);
        }
        let mut parts = Vec::new();
        for (position, candidate) in response["candidates"]
            .as_array()
            .into_iter()
            .flatten()
            .enumerate()
        {
            let index = candidate["index"].as_u64().unwrap_or(position as u64);
            self.searched |= (candidate["groundingMetadata"].as_object())
                .is_some_and(|grounds| !grounds.is_empty());
            let mut message = Map::new();
            let (mut text, mut thoughts, mut calls) = (String::new(), String::new(), Vec::new());
            let mut images = Vec::new();
            for part in candidate["content"]["parts"]
                .as_array()
                .into_iter()
                .flatten()
            {
                self.wrote = true;
                let signature = &part["thoughtSignature"];
                if let Some(words) = part["text"].as_str() {
                    match part["thought"].as_bool() {
                        Some(true) => thoughts.push_str(words),
                        _ => {
                            text.push_str(words);
                            if !signature.is_null() && self.signed.insert(index) {
                                message.insert("extra_content".into(), signed(signature));
                            }
                        }
                    }
                }
                let data = &part["inlineData"];
                if data.is_object() {
                    let kind = data["mimeType"].as_str().unwrap_or_default();
                    let Some(bytes) = data["data"].as_str().filter(|_| kind.starts_with("image/"))
                    else {
                        return Err(Unusable::Invalid(
                            "it holds data that is neither text nor an image",
                        ));
                    };
                    self.pictured = true;
                    // OpenAI's clients put a list together by its indexes.
                    let number = self.images.entry(index).or_default();
                    let mut image = json!({
                        "index": number,
                        "type": "image_url",
                        "image_url": {"url": format!("data:{kind};base64,{bytes}")},
                    });
                    *number += 1;
                    if !signature.is_null() {
                        image["extra_content"] = signed(signature);
                    }
                    images.push(image);
                }
                let call = &part["functionCall"];
                if call.is_object() {
                    let number = self.calls.entry(index).or_default();
                    let id = call["id"].as_str().map_or_else(
                        || format!("call_{}_{index}_{number}", self.id),
                        str::to_owned,
                    );
                    let arguments = match &call["args"] {
                        Value::Null => "{}".to_owned(),
                        arguments => arguments.to_string(),
                    };
                    let mut taken = json!({
                        "index": number,
                        "id": id,
                        "type": "function",
                        "function": {"name": call["name"], "arguments": arguments},
                    });
                    *number += 1;
                    if !signature.is_null() {
                        taken["extra_content"] = signed(signature);
                    }
                    calls.push(taken);
                }
            }
            if !text.is_empty() {
                message.insert("content".into(), text.into());
            }
            if !thoughts.is_empty() {
                message.insert("reasoning_content".into(), thoughts.into());
            }
            if !calls.is_empty() {
                message.insert("tool_calls".into(), calls.into());
            }
            if !images.is_empty() {
                message.insert("images".into(), images.into());
            }
            let finish = candidate["finishReason"]
                .as_str()
                .map(|reason| match reason {
                    "STOP" if self.calls.get(&index).is_some_and(|calls| *calls > 0) => {
                        "tool_calls"
                    }
                    "MAX_TOKENS" => "length",
                    "SAFETY" | "RECITATION" | "BLOCKLIST" | "PROHIBITED_CONTENT" | "SPII"
                    | "IMAGE_SAFETY" => "content_filter",
                    _ => "stop",
                });
            if finish.is_some() {
                self.finished.insert(index);
            }
            parts.push(Part {
                index,
                message,
                finish,
            });
        }
        Ok(parts)
    }

    /// `None` when there are no figures that can be right.
    fn usage(&self) -> Option<Usage> {
        let figure = |name: &str| self.usage.get(name).map_or(Some(0), Value::as_u64);
        let (thoughts, tools) = (
            figure("thoughtsTokenCount")?,
            figure("toolUsePromptTokenCount")?,
        );
        // The output's tokens by kind, where the answer states them.
        let kinds = self.usage["candidatesTokensDetails"].as_array();
        let of = |kind: &Value| kind["tokenCount"].as_u64();
        let mut kinds = kinds
            .into_iter()
            .flatten()
            .filter(|kind| kind["modality"] != "TEXT");
        let image_tokens = kinds.try_fold(0u64, |sum, kind| {
            (kind["modality"] == "IMAGE").then(|| sum.checked_add(of(kind)?))?
        });
        let used = Used {
            image_tokens: image_tokens.filter(|tokens| *tokens > 0 || !self.pictured),
            input_tokens: figure("promptTokenCount")?.checked_add(tools)?,
            cached_input_tokens: figure("cachedContentTokenCount")?,
            output_tokens: figure("candidatesTokenCount")?.checked_add(thoughts)?,
            reasoning_tokens: thoughts,
            tier: served_tier(self.usage["serviceTier"].as_str()),
            uncounted: (self.searched).then(|| "the provider searched the web".to_owned()),
            ..Used::default()
        };
        let agree = used.input_tokens > 0
            && used.cached_input_tokens <= used.input_tokens
            && (used.output_tokens > 0 || !self.wrote);
        agree.then(|| Usage {
            shown: shown_usage(&used),
            used,
            cost: None,
        })
    }
}

struct Stream {
    answers: u64,
    with_usage: bool,
    created: i64,
    reader: Reader,
    /// The answers whose role was sent.
    begun: BTreeSet<u64>,
}

impl Events for Stream {
    fn read(&mut self, data: &str) -> Result<Vec<Map<String, Value>>, Unusable> {
        let response: Value = serde_json::from_str(data)
            .map_err(|_| Unusable::Invalid("an event is not a JSON object"))?;
        let parts = self.reader.read(&response)?;
        let mut chunks = Vec::new();
        for part in parts {
            let mut delta = part.message;
            if self.begun.insert(part.index) {
                delta.insert("role".into(), json!("assistant"));
            }
            let mut chunk = envelope(&self.reader.id, "chat.completion.chunk", self.created);
            chunk.insert(
                "choices".into(),
                json!([{"index": part.index, "delta": delta, "finish_reason": part.finish}]),
            );
            chunks.push(chunk);
        }
        if let Some(usage) = self
            .reader
            .usage()
            .filter(|_| self.with_usage && self.finished())
        {
            let mut chunk = envelope(&self.reader.id, "chat.completion.chunk", self.created);
            chunk.insert("usage".into(), usage.shown);
            chunks.push(chunk);
        }
        Ok(chunks)
    }

    /// The API sends no end of its own: the stream closes.
    fn ended(&self) -> bool {
        false
    }

    fn finished(&self) -> bool {
        self.reader.finished.len() as u64 >= self.answers.max(1)
            // A refused prompt has one answer, however many were asked for.
            || (self.reader.finished.len() == 1 && !self.reader.wrote)
    }

    fn usage(&self) -> Option<Usage> {
        self.reader.usage()
    }

    fn images(&self) -> u64 {
        self.reader.images.values().sum()
    }
}

#[cfg(test)]
mod tests;
