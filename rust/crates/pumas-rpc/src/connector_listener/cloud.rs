//! What a shared caller can ask of a cloud model, and what it is told (ADR
//! 0018 section 6).
//!
//! The caller is a stranger and the owner pays, so both ways are closed
//! lists. A request is written anew from the fields named here: one that
//! could cost more, choose another model or name the caller is refused. An
//! answer is written anew too, without what the provider adds about itself,
//! the account or the cost.

use crate::contract::CloudSharingRefusal;
use crate::handlers::cloud_sharing::Changes;
use futures::future::BoxFuture;
use serde_json::{json, Map, Value};

/// A cloud model that is offered now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CloudOffer {
    pub(crate) context_length: Option<u64>,
    /// The longest answer that was counted when it was offered.
    pub(crate) most_output: u64,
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

/// Why a caller's request is not sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Unfit {
    /// A field that shared callers cannot use, or a wrong value.
    Field,
    Tools,
}

pub(super) const FIELD_REASON: &str = "This model takes text only, with these fields: messages, \
     stream, max_tokens, temperature, top_p, stop, seed, presence_penalty, frequency_penalty and \
     response_format.";

type Checked<T> = Result<T, Unfit>;

/// The caller's request with nothing in it but what a shared caller may ask,
/// for an answer of at most `most_output` tokens. The model is not in it.
pub(super) fn request(
    body: &Map<String, Value>,
    most_output: u64,
    allow_tools: bool,
) -> Checked<Map<String, Value>> {
    let mut out = Map::new();
    for (name, value) in body.iter().filter(|(_, value)| !value.is_null()) {
        let kept = match name.as_str() {
            "model" => continue,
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
            // One answer is what a request gets anyway.
            "n" if value.as_u64() == Some(1) => continue,
            // Asking for no reasoning costs nothing, and not every provider
            // knows the field.
            "think" if *value == Value::Bool(false) => continue,
            "reasoning_effort" if value.as_str() == Some("none") => continue,
            "response_format" => response_format(value)?,
            "tools" | "tool_choice" | "parallel_tool_calls" if !allow_tools => {
                return Err(Unfit::Tools)
            }
            "tools" => {
                let tools = value.as_array().ok_or(Unfit::Field)?;
                Value::Array(tools.iter().map(tool).collect::<Checked<_>>()?)
            }
            "tool_choice" => tool_choice(value)?,
            "parallel_tool_calls" if value.is_boolean() => value.clone(),
            _ => return Err(Unfit::Field),
        };
        out.insert(name.clone(), kept);
    }
    if !out.contains_key("messages") {
        return Err(Unfit::Field);
    }
    Ok(out)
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
                "tool_calls" if !allow_tools => return Err(Unfit::Tools),
                "tool_calls" => {
                    let calls = value.as_array().ok_or(Unfit::Field)?;
                    Value::Array(calls.iter().map(tool_call).collect::<Checked<_>>()?)
                }
                // Clients send an answer back as they got it. The model does
                // not need its earlier reasoning.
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

const FAILED: &str = "The model could not finish this answer.";

impl Retold {
    pub(super) fn new(alias: String) -> Self {
        let id: String = pumas_library::secret_store::generate_ephemeral_key()
            .expose()
            .chars()
            .take(24)
            .collect();
        Self {
            id: format!("chatcmpl-{id}"),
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
                told.insert(
                    "index".into(),
                    json!(choice["index"].as_u64().unwrap_or(place as u64)),
                );
                told.insert(part.into(), said(&choice[part]));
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
                    _ => json!({"error": {"code": "call_failed", "message": FAILED}}).to_string(),
                };
                out.extend_from_slice(format!("data: {told}\n").as_bytes());
            }
        }
        out
    }
}

fn said(message: &Value) -> Value {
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
        let calls = calls.iter().map(|call| {
            let mut told = Map::new();
            for (name, is) in [("index", Value::is_u64 as Kind), ("id", Value::is_string)] {
                if is(&call[name]) {
                    told.insert(name.into(), call[name].clone());
                }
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
            let offer = CloudOffer {
                context_length: Some(2_000),
                most_output: MOST_OUTPUT,
                most_cost: Some("0.012".into()),
            };
            self.set(model_id, Ok(offer));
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
