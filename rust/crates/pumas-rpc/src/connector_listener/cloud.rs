//! What a shared caller can ask of a cloud model, and what it is told (ADR
//! 0018 section 6).
//!
//! The caller is a stranger and the owner pays, so both ways are closed
//! lists. A request is written anew from the fields named here. A setting
//! that changes neither the cost nor which model answers is left out, and so
//! is who the caller is. One that could cost more or choose another model is
//! refused, and so is every field not named here. An answer is written anew
//! too, without what the provider adds about itself, the account or the cost.

use super::routes::TOOL_FIELDS;
use crate::contract::CloudSharingRefusal;
use crate::handlers::cloud_sharing::Changes;
use crate::plugins::remote::{chat_fields, is_neutral, likely_tokens, OTHER_MODELS};
use crate::request_rules::chat_names;
use futures::future::BoxFuture;
use pumas_library::usage::AskedFor;
use serde_json::{json, Map, Value};

/// A cloud model that is offered now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloudOffer {
    pub(crate) context_length: Option<u64>,
    /// The longest answer that was counted when it was offered.
    pub(crate) most_output: u64,
    /// The model has a limit of its own for that.
    pub(crate) states_output: bool,
    /// Its tool calls can go back as a shared caller gets them.
    pub(crate) takes_tools: bool,
    /// The provider's own fields that ask the model not to think. Empty when
    /// its list does not say that the model can do without.
    pub(crate) no_thinking: Map<String, Value>,
    /// What one request can cost at most, in US dollars. For the owner.
    pub(crate) most_cost: Option<String>,
}

/// Whether the cloud models an owner shares can be used, as Pumas knows now.
pub(crate) trait CloudSharing: Send + Sync + 'static {
    /// The model, when it is granted to the connector and can be offered.
    fn offer(
        &self,
        connector_id: &str,
        model_id: &str,
    ) -> BoxFuture<'static, Result<CloudOffer, CloudSharingRefusal>>;

    /// Why the owner cannot start to share the model, if so.
    fn cannot_start(
        &self,
        connector_id: &str,
        model_id: &str,
    ) -> BoxFuture<'static, Option<CloudSharingRefusal>>;

    /// Whether a call that runs may go on: nothing it needs was taken back.
    fn may_go_on(&self, connector_id: &str, model_id: &str) -> BoxFuture<'static, bool>;

    /// Tells when one of these answers may have changed.
    fn changes(&self) -> Changes;
}

/// Why a caller's request is not sent, for the caller and for the owner.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct Refusal {
    pub(super) code: &'static str,
    /// Names the field when it is one that Pumas knows. The name of any other
    /// is the caller's own text, which is not repeated.
    pub(super) message: String,
    /// What the owner learns of it.
    pub(super) asked_for: Option<AskedFor>,
}

const FIELD_REASON: &str = "This model takes text only, with these fields: messages, stream, \
     max_tokens, temperature, top_p, stop, seed, presence_penalty, frequency_penalty, \
     response_format and reasoning_effort (none, minimal or low).";

/// Fields of a chat that other servers and providers take, beyond those of
/// OpenAI's API and of the models on this computer.
const OTHER_FIELDS: &[&str] = &[
    "audio",
    "cache_control",
    "enable_thinking",
    "include_reasoning",
    "plugins",
    "prediction",
    "provider",
    "structured_outputs",
    "thinking_budget",
    "top_a",
    "transforms",
    "usage",
    "web_search_options",
];

impl Refusal {
    /// `name` and `value` are the field that was `unfit`.
    fn of(unfit: Unfit, name: &str, value: &Value) -> Self {
        let field = (chat_fields().chain(chat_names()))
            .chain(OTHER_MODELS.iter().copied())
            .chain(OTHER_FIELDS.iter().copied())
            .find(|known| *known == name);
        if unfit == Unfit::Tools {
            return Self {
                code: "tools_not_allowed",
                message: format!(
                    "Tool calls are not offered for this model, and {:?} asks for them.",
                    field.unwrap_or("messages")
                ),
                asked_for: Some(AskedFor::Tools),
            };
        }
        let (asked_for, why) = match field {
            None => (
                AskedFor::UnknownField,
                "The request has a field that Pumas does not know.".to_owned(),
            ),
            Some("messages") if holds_image(value) => {
                (AskedFor::Image, "\"messages\" holds an image.".to_owned())
            }
            Some(field) => (
                if TOOL_FIELDS.contains(&field) || field == "parallel_tool_calls" {
                    AskedFor::Tools
                } else if asks_to_think(value) && THINKING.contains(&field) {
                    AskedFor::MoreThinking
                } else {
                    AskedFor::KnownField
                },
                format!("{field:?} is not offered for this model, or not with this value."),
            ),
        };
        Self {
            code: "field_not_allowed",
            message: format!("{why} {FIELD_REASON}"),
            asked_for: Some(asked_for),
        }
    }

    /// The prompt is so long that the caller has to say how long the answer
    /// may be.
    fn too_long() -> Self {
        Self {
            code: "max_tokens_required",
            message: "This prompt is long: say with max_tokens how long the answer may be."
                .to_owned(),
            asked_for: None,
        }
    }
}

/// The fields that say how much a model thinks.
const THINKING: [&str; 7] = [
    "chat_template_kwargs",
    "enable_thinking",
    "reasoning",
    "reasoning_effort",
    "think",
    "thinking",
    "thinking_budget",
];

/// Whether the value of one of those asks for more than a little.
fn asks_to_think(value: &Value) -> bool {
    match value {
        Value::Bool(on) => *on,
        Value::Number(tokens) => tokens.as_f64() != Some(0.0),
        Value::String(much) => {
            !["none", "minimal", "low", "disabled", "false"].contains(&much.as_str())
        }
        Value::Object(fields) => fields.iter().any(|(name, value)| {
            let says = [
                "effort",
                "enabled",
                "enable_thinking",
                "thinking",
                "type",
                "max_tokens",
                "budget_tokens",
            ];
            says.contains(&name.as_str()) && asks_to_think(value)
        }),
        _ => false,
    }
}

fn holds_image(messages: &Value) -> bool {
    let messages = messages.as_array().into_iter().flatten();
    messages
        .flat_map(|message| [&message["content"], &message["images"]])
        .filter_map(Value::as_array)
        .flatten()
        .any(|part| {
            matches!(
                part["type"].as_str(),
                Some("image_url" | "input_image" | "image")
            )
        })
}

/// What is wrong with a field.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Unfit {
    /// Shared callers cannot use it, or not with this value.
    Field,
    Tools,
}

/// What becomes of a field.
enum Kept {
    Sent(Value),
    LeftOut,
    /// It asks the model not to think.
    NoThinking,
}

type Checked<T> = Result<T, Unfit>;

/// The caller's request with nothing in it but what a shared caller may ask,
/// for an answer no longer than the one that was counted for `offer`. The
/// model is not in it.
pub(super) fn request(
    body: &Map<String, Value>,
    offer: &CloudOffer,
    allow_tools: bool,
) -> Result<Map<String, Value>, Refusal> {
    let rules = Rules {
        most_output: offer.most_output,
        allow_tools: allow_tools && offer.takes_tools,
        has_tools: ["tools", "functions"]
            .iter()
            .any(|name| body.get(*name).is_some_and(|tools| !asks_nothing(tools))),
    };
    let mut no_thinking = false;
    let mut out = Map::new();
    let fields = body.iter().filter(|(name, value)| {
        // Which model it is was looked up before.
        !value.is_null() && *name != "model"
    });
    for (name, value) in fields {
        match rules.field(name, value) {
            Ok(Kept::Sent(value)) => {
                out.insert(name.clone(), value);
            }
            Ok(Kept::LeftOut) => {}
            Ok(Kept::NoThinking) => no_thinking = true,
            Err(unfit) => return Err(Refusal::of(unfit, name, value)),
        }
    }
    if !out.contains_key("messages") {
        return Err(Refusal::of(Unfit::Field, "messages", &Value::Null));
    }
    // Where nothing says that the model can do without, it thinks as it does:
    // one that always thinks may refuse to be asked.
    if no_thinking && !offer.no_thinking.is_empty() {
        out.remove("reasoning_effort");
        out.extend(offer.no_thinking.clone());
    }
    let is_limited = ["max_tokens", "max_completion_tokens"]
        .iter()
        .any(|name| out.contains_key(*name));
    if !is_limited && offer.states_output {
        // Without one, a long prompt would be reserved as a longer answer than
        // the one that was counted, and refused while the model is offered. One
        // that does not fit beside the prompt is refused by the provider.
        let prompt = likely_tokens(&out, 0);
        let room = (offer.context_length).map_or(u64::MAX, |all| all.saturating_sub(prompt));
        // Hardly any room would pay for the whole prompt and cut the answer.
        if room < rules.most_output / 8 || room == 0 {
            return Err(Refusal::too_long());
        }
        out.insert("max_tokens".into(), json!(rules.most_output.min(room)));
    }
    Ok(out)
}

/// What a call may hold, beside what is the same for all of them.
struct Rules {
    most_output: u64,
    allow_tools: bool,
    has_tools: bool,
}

impl Rules {
    fn field(&self, name: &str, value: &Value) -> Checked<Kept> {
        let Self {
            most_output,
            allow_tools,
            has_tools,
        } = *self;
        Ok(Kept::Sent(match name {
            "messages" => messages(value, allow_tools)?,
            "stream" if value.is_boolean() => value.clone(),
            "stream_options" => {
                let given = value.as_object().ok_or(Unfit::Field)?;
                let usage = given.get("include_usage").and_then(Value::as_bool);
                json!({"include_usage": usage.unwrap_or(false)})
            }
            "max_tokens" | "max_completion_tokens" => {
                let asked = value.as_u64().filter(|asked| *asked > 0);
                json!(asked.ok_or(Unfit::Field)?.min(most_output))
            }
            "temperature" | "top_p" | "presence_penalty" | "frequency_penalty"
                if value.is_number() =>
            {
                value.clone()
            }
            "seed" if value.is_i64() || value.is_u64() => value.clone(),
            "stop" if value.is_string() || is_texts(value) => value.clone(),
            // How the answer is picked, where it costs the same. Not every
            // provider knows these.
            "top_k" | "min_p" | "repetition_penalty" | "repeat_penalty" if value.is_number() => {
                return Ok(Kept::LeftOut)
            }
            // They name the caller, which is not the provider's to know.
            "user" | "metadata" | "safety_identifier" => return Ok(Kept::LeftOut),
            "reasoning" | "thinking" | "chat_template_kwargs" if asks_nothing(value) => {
                return Ok(Kept::LeftOut)
            }
            // A gateway also writes it as a variable of the chat template, for
            // a model whose name it knows.
            "think" | "enable_thinking" if *value == Value::Bool(false) => {
                return Ok(Kept::NoThinking)
            }
            "reasoning_effort" if value.as_str() == Some("none") => return Ok(Kept::NoThinking),
            "thinking" if *value == json!({"type": "disabled"}) => return Ok(Kept::NoThinking),
            // Whether the answer shows what was thought does not matter then.
            "reasoning"
                if (value.get("effort").or(value.get("enabled"))).is_some()
                    && is_only(
                        value,
                        &[
                            ("effort", json!("none")),
                            ("enabled", json!(false)),
                            ("exclude", json!(true)),
                            ("exclude", json!(false)),
                        ],
                    ) =>
            {
                return Ok(Kept::NoThinking)
            }
            "chat_template_kwargs"
                if is_only(
                    value,
                    &[
                        ("enable_thinking", json!(false)),
                        ("thinking", json!(false)),
                    ],
                ) =>
            {
                return Ok(Kept::NoThinking)
            }
            // Less than a model does by itself. The gateway asks for it where a
            // model always thinks.
            "reasoning_effort" if matches!(value.as_str(), Some("low" | "minimal")) => {
                value.clone()
            }
            "response_format" => response_format(value)?,
            "tools" | "functions" if asks_nothing(value) => return Ok(Kept::LeftOut),
            // How to use tools, when there are none.
            "tool_choice" | "function_call"
                if !has_tools && matches!(value.as_str(), Some("none" | "auto")) =>
            {
                return Ok(Kept::LeftOut)
            }
            "parallel_tool_calls" if !has_tools && value.is_boolean() => return Ok(Kept::LeftOut),
            "tools" | "tool_choice" | "parallel_tool_calls" | "functions" | "function_call"
                if !allow_tools =>
            {
                return Err(Unfit::Tools)
            }
            "tools" => {
                let tools = value.as_array().ok_or(Unfit::Field)?;
                Value::Array(tools.iter().map(tool).collect::<Checked<_>>()?)
            }
            "tool_choice" => tool_choice(value)?,
            "parallel_tool_calls" if value.is_boolean() => value.clone(),
            _ if is_neutral(name, value) => return Ok(Kept::LeftOut),
            _ => return Err(Unfit::Field),
        }))
    }
}

/// An empty list or object.
fn asks_nothing(value: &Value) -> bool {
    match value {
        Value::Null => true,
        Value::Array(items) => items.is_empty(),
        Value::Object(fields) => fields.is_empty(),
        _ => false,
    }
}

/// Whether `object` says nothing but some of `facts`.
fn is_only(object: &Value, facts: &[(&str, Value)]) -> bool {
    object.as_object().is_some_and(|object| {
        object
            .iter()
            .all(|(name, value)| facts.iter().any(|(known, is)| name == known && value == is))
    })
}

fn is_texts(value: &Value) -> bool {
    value
        .as_array()
        .is_some_and(|texts| texts.iter().all(Value::is_string))
}

fn text<'a>(object: &'a Value, name: &str) -> Checked<&'a str> {
    object.get(name).and_then(Value::as_str).ok_or(Unfit::Field)
}

/// Whether a value is of the kind a field takes.
type Kind = fn(&Value) -> bool;

/// `object` with only `names`, each of its kind, when given.
fn only(object: &Value, names: &[(&str, Kind)]) -> Checked<Map<String, Value>> {
    let object = object.as_object().ok_or(Unfit::Field)?;
    let mut out = Map::new();
    for (name, value) in object.iter().filter(|(_, value)| !value.is_null()) {
        match names.iter().find(|(known, _)| known == name) {
            Some((_, is)) if is(value) => out.insert(name.clone(), value.clone()),
            _ => return Err(Unfit::Field),
        };
    }
    Ok(out)
}

fn messages(value: &Value, allow_tools: bool) -> Checked<Value> {
    let messages = value.as_array().ok_or(Unfit::Field)?;
    let one = |message: &Value| {
        let object = message.as_object().ok_or(Unfit::Field)?;
        let role = text(message, "role")?;
        if !["system", "developer", "user", "assistant", "tool"].contains(&role) {
            return Err(Unfit::Field);
        }
        let mut out = Map::new();
        for (name, value) in object.iter().filter(|(_, value)| !value.is_null()) {
            let kept = match name.as_str() {
                "role" | "name" | "tool_call_id" | "refusal" if value.is_string() => value.clone(),
                "content" => content(value)?,
                "tool_calls" if asks_nothing(value) => continue,
                "tool_calls" if !allow_tools => return Err(Unfit::Tools),
                "tool_calls" => {
                    let calls = value.as_array().ok_or(Unfit::Field)?;
                    Value::Array(calls.iter().map(tool_call).collect::<Checked<_>>()?)
                }
                // Clients send an answer back as they got it. Some models take
                // a tool call back only with the reasoning that led to it; no
                // other request needs it.
                "reasoning_content" | "reasoning"
                    if allow_tools && role == "assistant" && value.is_string() =>
                {
                    value.clone()
                }
                "reasoning_content" | "reasoning" => continue,
                _ => return Err(Unfit::Field),
            };
            out.insert(name.clone(), kept);
        }
        Ok(Value::Object(out))
    };
    Ok(Value::Array(
        messages.iter().map(one).collect::<Checked<_>>()?,
    ))
}

/// Text, whole or in parts. A part of another kind has a price of its own, or
/// an address that the provider would fetch.
fn content(value: &Value) -> Checked<Value> {
    if value.is_string() {
        return Ok(value.clone());
    }
    let parts = value.as_array().ok_or(Unfit::Field)?;
    let part = |part: &Value| {
        let part = only(
            part,
            &[("type", Value::is_string), ("text", Value::is_string)],
        )?;
        let is_text = part.get("type").and_then(Value::as_str) == Some("text");
        (is_text && part.contains_key("text"))
            .then_some(Value::Object(part))
            .ok_or(Unfit::Field)
    };
    Ok(Value::Array(
        parts.iter().map(part).collect::<Checked<_>>()?,
    ))
}

fn tool_call(value: &Value) -> Checked<Value> {
    let mut call = only(
        value,
        &[
            ("id", Value::is_string),
            ("type", |kind| kind.as_str() == Some("function")),
            ("function", Value::is_object),
            // Streamed answers number the calls.
            ("index", Value::is_u64),
        ],
    )?;
    call.remove("index");
    let function = only(
        call.get("function").ok_or(Unfit::Field)?,
        &[("name", Value::is_string), ("arguments", Value::is_string)],
    )?;
    call.insert("function".into(), Value::Object(function));
    Ok(Value::Object(call))
}

/// A function of the caller's own. Any other tool runs at the provider, which
/// charges for it.
fn tool(value: &Value) -> Checked<Value> {
    let tool = only(
        value,
        &[("type", Value::is_string), ("function", Value::is_object)],
    )?;
    if tool.get("type").and_then(Value::as_str) != Some("function") {
        return Err(Unfit::Field);
    }
    let function = only(
        tool.get("function").ok_or(Unfit::Field)?,
        &[
            ("name", Value::is_string),
            ("description", Value::is_string),
            ("parameters", Value::is_object),
            ("strict", Value::is_boolean),
        ],
    )?;
    Ok(json!({"type": "function", "function": function}))
}

fn tool_choice(value: &Value) -> Checked<Value> {
    if matches!(value.as_str(), Some("none" | "auto" | "required")) {
        return Ok(value.clone());
    }
    if text(value, "type")? != "function" {
        return Err(Unfit::Field);
    }
    let name = text(value.get("function").ok_or(Unfit::Field)?, "name")?;
    Ok(json!({"type": "function", "function": {"name": name}}))
}

fn response_format(value: &Value) -> Checked<Value> {
    match text(value, "type")? {
        kind @ ("text" | "json_object") => Ok(json!({"type": kind})),
        "json_schema" => {
            let schema = only(
                value.get("json_schema").ok_or(Unfit::Field)?,
                &[
                    ("name", Value::is_string),
                    ("description", Value::is_string),
                    ("schema", Value::is_object),
                    ("strict", Value::is_boolean),
                ],
            )?;
            Ok(json!({"type": "json_schema", "json_schema": schema}))
        }
        _ => Err(Unfit::Field),
    }
}

/// Writes a provider's answer anew for a shared caller.
#[derive(Clone, Debug)]
pub(crate) struct Retold {
    id: String,
    created: i64,
    model: String,
}

const CHAT: &str = "chatcmpl-";

impl Retold {
    pub(super) fn new(alias: String) -> Self {
        let id: String = pumas_library::secret_store::generate_ephemeral_key()
            .expose()
            .chars()
            .take(24)
            .collect();
        Self {
            id: format!("{CHAT}{id}"),
            created: chrono::Utc::now().timestamp(),
            model: alias,
        }
    }

    pub(super) fn whole(&self, answer: &[u8]) -> Vec<u8> {
        let answer: Value = serde_json::from_slice(answer).unwrap_or_default();
        self.object(&answer, "chat.completion", "message")
            .to_string()
            .into_bytes()
    }

    fn object(&self, answer: &Value, object: &str, part: &str) -> Value {
        let choices = answer["choices"].as_array().into_iter().flatten();
        let choices: Vec<Value> = choices
            .enumerate()
            .map(|(place, choice)| {
                let reason = choice["finish_reason"].as_str().map(|reason| match reason {
                    known @ ("stop" | "length" | "tool_calls" | "content_filter") => known,
                    _ => "stop",
                });
                let mut told = Map::new();
                let index = choice["index"].as_u64().unwrap_or(place as u64);
                told.insert("index".into(), json!(index));
                told.insert(part.into(), self.said(index, &choice[part]));
                told.insert("finish_reason".into(), json!(reason));
                Value::Object(told)
            })
            .collect();
        let mut told = json!({
            "id": self.id,
            "object": object,
            "created": self.created,
            "model": self.model,
            "choices": choices,
        });
        if let Some(usage) = usage(&answer["usage"]) {
            told["usage"] = usage;
        }
        told
    }

    /// What answer number `answer` says.
    fn said(&self, answer: u64, message: &Value) -> Value {
        let id = self.id.trim_start_matches(CHAT);
        let mut told = Map::new();
        if message["role"].is_string() {
            told.insert("role".into(), json!("assistant"));
        }
        for name in ["content", "refusal", "reasoning_content", "reasoning"] {
            if message[name].is_string() || (name == "content" && message.get(name).is_some()) {
                told.insert(name.into(), json!(message[name].as_str()));
            }
        }
        if let Some(calls) = message["tool_calls"].as_array() {
            let calls = calls.iter().enumerate().map(|(number, call)| {
                let mut told = Map::new();
                if call["index"].is_u64() {
                    told.insert("index".into(), call["index"].clone());
                }
                if call["id"].is_string() {
                    // The provider's own shows whose model it is, or names the
                    // request. Whoever sends this one back sends it with its call.
                    let number = call["index"].as_u64().unwrap_or(number as u64);
                    told.insert("id".into(), json!(format!("call_{id}_{answer}_{number}")));
                }
                if call["type"].is_string() {
                    told.insert("type".into(), json!("function"));
                }
                let mut function = Map::new();
                for name in ["name", "arguments"] {
                    if call["function"][name].is_string() {
                        function.insert(name.into(), call["function"][name].clone());
                    }
                }
                told.insert("function".into(), Value::Object(function));
                Value::Object(told)
            });
            told.insert("tool_calls".into(), calls.collect());
        }
        Value::Object(told)
    }

    /// The complete `lines` of an event stream.
    pub(super) fn events(&self, lines: &[u8]) -> Vec<u8> {
        let mut out = Vec::with_capacity(lines.len());
        for line in lines.split_inclusive(|byte| *byte == b'\n') {
            let content = line.trim_ascii();
            if content.is_empty() {
                out.extend_from_slice(line);
            } else if content.starts_with(b":") {
                // It keeps the connection open. What it says is the provider's.
                out.extend_from_slice(b":\n");
            } else if let Some(data) = content.strip_prefix(b"data:") {
                let data = data.trim_ascii();
                let told = match serde_json::from_slice::<Value>(data) {
                    _ if data == b"[DONE]" => "[DONE]".to_owned(),
                    Ok(event) if event.get("error").is_none_or(Value::is_null) => self
                        .object(&event, "chat.completion.chunk", "delta")
                        .to_string(),
                    _ => super::usage::failed().to_string(),
                };
                out.extend_from_slice(format!("data: {told}\n").as_bytes());
            }
        }
        out
    }
}

/// How many tokens were used, without what they cost.
fn usage(usage: &Value) -> Option<Value> {
    let counts = ["prompt_tokens", "completion_tokens", "total_tokens"];
    let told: Map<String, Value> = counts
        .into_iter()
        .filter_map(|name| Some((name.to_owned(), json!(usage.get(name)?.as_u64()?))))
        .collect();
    (!told.is_empty()).then_some(Value::Object(told))
}

/// Cloud models that a test offers and takes back.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use crate::contract::CloudSharingCode;
    use std::collections::BTreeMap;
    use std::sync::{Arc, Mutex};
    use tokio::sync::watch;

    #[derive(Clone)]
    pub(crate) struct FakeCloud {
        /// By model id. A model that is not there cannot be shared.
        models: Arc<Mutex<BTreeMap<String, Result<CloudOffer, CloudSharingCode>>>>,
        changed: Arc<watch::Sender<u64>>,
    }

    impl Default for FakeCloud {
        fn default() -> Self {
            Self {
                models: Default::default(),
                changed: Arc::new(watch::Sender::new(0)),
            }
        }
    }

    pub(crate) const MOST_OUTPUT: u64 = 500;

    fn refused(code: CloudSharingCode) -> CloudSharingRefusal {
        CloudSharingRefusal {
            code,
            reason: format!("the fixture says {code:?}"),
        }
    }

    impl FakeCloud {
        pub(crate) fn offer_now(&self, model_id: &str) {
            self.offer_with(model_id, true);
        }

        pub(crate) fn offer_with(&self, model_id: &str, takes_tools: bool) {
            let offer = CloudOffer {
                context_length: Some(2_000),
                most_output: MOST_OUTPUT,
                states_output: true,
                takes_tools,
                no_thinking: Map::new(),
                most_cost: Some("0.012".into()),
            };
            self.set(model_id, Ok(offer));
        }

        /// The model is offered, and `fields` ask it not to think.
        pub(crate) fn offer_without_thinking(&self, model_id: &str, fields: Value) {
            self.offer_now(model_id);
            let mut models = self.models.lock().unwrap();
            if let Some(Ok(offer)) = models.get_mut(model_id) {
                offer.no_thinking = fields.as_object().unwrap().clone();
            }
        }

        /// How many calls wait for a change.
        pub(crate) fn watchers(&self) -> usize {
            self.changed.receiver_count()
        }

        pub(crate) fn withhold(&self, model_id: &str, code: CloudSharingCode) {
            self.set(model_id, Err(code));
        }

        fn set(&self, model_id: &str, offer: Result<CloudOffer, CloudSharingCode>) {
            self.models.lock().unwrap().insert(model_id.into(), offer);
            self.changed.send_modify(|count| *count += 1);
        }

        fn get(&self, model_id: &str) -> Result<CloudOffer, CloudSharingRefusal> {
            let models = self.models.lock().unwrap();
            let offer = models.get(model_id).cloned();
            offer
                .unwrap_or(Err(CloudSharingCode::UnknownModel))
                .map_err(refused)
        }
    }

    impl CloudSharing for FakeCloud {
        fn offer(
            &self,
            _connector_id: &str,
            model_id: &str,
        ) -> BoxFuture<'static, Result<CloudOffer, CloudSharingRefusal>> {
            Box::pin(std::future::ready(self.get(model_id)))
        }

        fn cannot_start(
            &self,
            _connector_id: &str,
            model_id: &str,
        ) -> BoxFuture<'static, Option<CloudSharingRefusal>> {
            Box::pin(std::future::ready(self.get(model_id).err()))
        }

        /// A spent budget does not end a call, as in the real one.
        fn may_go_on(&self, _connector_id: &str, model_id: &str) -> BoxFuture<'static, bool> {
            let goes_on = match self.get(model_id) {
                Ok(_) => true,
                Err(refusal) => refusal.code == CloudSharingCode::BudgetSpent,
            };
            Box::pin(std::future::ready(goes_on))
        }

        fn changes(&self) -> Changes {
            Changes::from_signals(vec![self.changed.subscribe()])
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_tool_call_does_not_show_whose_model_made_it() {
        let retold = Retold::new("cloudy".into());
        let call = |name: &str| {
            json!({"id": "call_responseId7_0_0", "type": "function",
            "function": {"name": name, "arguments": "{}"}, "extra_content": {"google": "x"}})
        };
        let whole = json!({"choices": [{"index": 0, "finish_reason": "tool_calls",
            "message": {"role": "assistant", "content": null, "tool_calls": [call("a"), call("b")]}}]});
        let told = retold.whole(whole.to_string().as_bytes());
        let told: Value = serde_json::from_slice(&told).unwrap();
        let calls = &told["choices"][0]["message"]["tool_calls"];
        assert_eq!(calls[1]["function"]["name"], "b");
        assert_ne!(calls[0]["id"], calls[1]["id"]);

        // A stream names a call once, by the same rule.
        let mut second = call("b");
        second["index"] = json!(1);
        let event = json!({"choices": [{"index": 0, "delta": {"tool_calls": [second]}}]});
        let events = retold.events(format!("data: {event}\n").as_bytes());
        let event: Value = serde_json::from_slice(events.strip_prefix(b"data: ").unwrap()).unwrap();
        let streamed = &event["choices"][0]["delta"]["tool_calls"][0]["id"];
        assert_eq!(*streamed, calls[1]["id"]);
        for text in [told.to_string(), event.to_string()] {
            assert!(!text.contains("responseId7") && !text.contains("google"));
        }
        // Another answer's calls have other ids: both can be in one request.
        let other = Retold::new("cloudy".into()).whole(whole.to_string().as_bytes());
        let other: Value = serde_json::from_slice(&other).unwrap();
        assert_ne!(
            other["choices"][0]["message"]["tool_calls"][0]["id"],
            calls[0]["id"]
        );
    }
}
