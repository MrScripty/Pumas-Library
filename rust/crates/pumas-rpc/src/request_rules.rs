//! What a request that a connector brings from somebody else may hold.
//!
//! A runtime acts on fields Pumas does not know, and some of them make it open
//! a file or an address. So a body may hold only the fields listed for its
//! route, and media must be inside the request. An engine never gets such media
//! as it came: Pumas reads it and writes a file of its own ([`files`]).

use serde_json::{json, Map, Value};
use std::fmt::Write as _;

/// What a field may hold.
#[derive(Clone, Copy)]
enum Shape {
    /// Text, a number, true, false or null.
    Plain,
    /// Text or a list of texts.
    Texts,
    /// An object of plain values.
    PlainObject,
    /// The same, with a text or a list of texts in its "stop".
    Options,
    /// How likely each token is: an object, or llama.cpp's list of pairs.
    LogitBias,
    Messages,
    Tools,
    ToolChoice,
    /// The tools and the choice as OpenAI first had them.
    Functions,
    FunctionChoice,
    ResponseFormat,
    TemplateVariables,
    /// 1 or nothing: each further answer would take another of the runtime's
    /// slots, the owner's included.
    One,
}

type Fields = &'static [(&'static str, Shape)];

/// A chat: OpenAI's fields, and texts that llama.cpp only reads.
const CHAT: Fields = &[
    ("model", Shape::Plain),
    ("stream", Shape::Plain),
    ("stream_options", Shape::PlainObject),
    ("max_tokens", Shape::Plain),
    ("temperature", Shape::Plain),
    ("top_p", Shape::Plain),
    ("top_k", Shape::Plain),
    ("min_p", Shape::Plain),
    ("repeat_penalty", Shape::Plain),
    ("repetition_penalty", Shape::Plain),
    ("presence_penalty", Shape::Plain),
    ("frequency_penalty", Shape::Plain),
    ("seed", Shape::Plain),
    ("stop", Shape::Texts),
    ("logit_bias", Shape::LogitBias),
    ("logprobs", Shape::Plain),
    ("n", Shape::One),
    ("user", Shape::Plain),
    ("messages", Shape::Messages),
    ("max_completion_tokens", Shape::Plain),
    ("top_logprobs", Shape::Plain),
    ("tools", Shape::Tools),
    ("tool_choice", Shape::ToolChoice),
    ("parallel_tool_calls", Shape::Plain),
    ("response_format", Shape::ResponseFormat),
    ("reasoning_effort", Shape::Plain),
    ("reasoning", Shape::PlainObject),
    ("chat_template_kwargs", Shape::TemplateVariables),
    ("functions", Shape::Functions),
    ("function_call", Shape::FunctionChoice),
    ("think", Shape::Plain),
    ("thinking", Shape::PlainObject),
    ("options", Shape::Options),
    ("keep_alive", Shape::Plain),
    ("metadata", Shape::PlainObject),
    ("modalities", Shape::Texts),
    ("prompt_cache_key", Shape::Plain),
    ("prompt_cache_retention", Shape::Plain),
    ("safety_identifier", Shape::Plain),
    ("service_tier", Shape::Plain),
    ("verbosity", Shape::Plain),
    ("reasoning_format", Shape::Plain),
    ("grammar", Shape::Plain),
    ("samplers", Shape::Texts),
    ("typical_p", Shape::Plain),
    ("min_keep", Shape::Plain),
    ("repeat_last_n", Shape::Plain),
    ("dynatemp_range", Shape::Plain),
    ("dynatemp_exponent", Shape::Plain),
    ("xtc_probability", Shape::Plain),
    ("xtc_threshold", Shape::Plain),
    ("mirostat", Shape::Plain),
    ("mirostat_tau", Shape::Plain),
    ("mirostat_eta", Shape::Plain),
    ("dry_multiplier", Shape::Plain),
    ("dry_base", Shape::Plain),
    ("dry_allowed_length", Shape::Plain),
    ("dry_penalty_last_n", Shape::Plain),
    ("dry_sequence_breakers", Shape::Texts),
];

/// What clients and engines call media outside a message.
const MEDIA: &[&str] = &[
    "attachments",
    "audio",
    "audio_file",
    "audio_url",
    "control_image",
    "file",
    "file_id",
    "file_url",
    "files",
    "image",
    "image_data",
    "image_embeds",
    "image_url",
    "image_urls",
    "images",
    "init_image",
    "init_images",
    "input_audio",
    "input_file",
    "input_image",
    "input_reference",
    "input_video",
    "mask",
    "mask_image",
    "mask_url",
    "media",
    "multi_modal_data",
    "multimodal_data",
    "ref_audio",
    "ref_image",
    "ref_images",
    "reference_audio",
    "reference_image",
    "reference_images",
    "video",
    "video_url",
    "videos",
];

const IMAGE: Fields = &[
    ("model", Shape::Plain),
    ("prompt", Shape::Plain),
    ("n", Shape::One),
    ("width", Shape::Plain),
    ("height", Shape::Plain),
    ("response_format", Shape::Plain),
    ("seed", Shape::Plain),
];

const SPEECH: Fields = &[
    ("model", Shape::Plain),
    ("input", Shape::Plain),
    ("voice", Shape::Plain),
    ("response_format", Shape::Plain),
    ("speed", Shape::Plain),
];

/// The rules of one route.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum BodyRules {
    Chat,
    Image,
    Speech,
    /// An upload whose fields the route itself lists and reads; none of them
    /// is forwarded.
    Upload,
}

/// Why a body is refused.
type Refusal = String;

/// Check `body` for a route with `rules`. Clients add fields of their own, so
/// one that is not listed is left out, unless it holds media: the answer would be
/// about something else. What is unknown inside a known object is left out too.
pub(crate) fn check(rules: BodyRules, body: &mut Map<String, Value>) -> Result<(), Refusal> {
    let fields = match rules {
        BodyRules::Chat => CHAT,
        BodyRules::Image => IMAGE,
        BodyRules::Speech => SPEECH,
        BodyRules::Upload => return Ok(()),
    };
    drop_empty(body);
    body.retain(|_, value| value.as_object().is_none_or(|object| !object.is_empty()));
    let shape_of = |name: &str| {
        let mut fields = fields.iter();
        fields
            .find(|(field, _)| *field == name)
            .map(|(_, shape)| *shape)
    };
    for (name, value) in body.iter_mut() {
        match shape_of(name) {
            Some(shape) => check_shape(shape, &shown(name), value)?,
            None if !is_media(name, value) => {}
            None => return Err(format!("the field {} is not accepted", shown(name))),
        }
    }
    body.retain(|name, _| shape_of(name).is_some());
    Ok(())
}

/// Whether a field that is not listed holds a file, or says where one is.
fn is_media(name: &str, value: &Value) -> bool {
    MEDIA.contains(&name) && has_text(value)
}

/// Clients send answers back with fields that hold nothing. Those say
/// nothing, so they are not sent on, and need no listing.
fn drop_empty(object: &mut Map<String, Value>) {
    object.retain(|_, value| match value {
        Value::Null => false,
        Value::Array(items) => !items.is_empty(),
        _ => true,
    });
}

/// A field's name as a refusal shows it: a caller chose it, so it is cut
/// short and written as text.
fn shown(name: &str) -> String {
    let mut short: String = name.chars().take(64).collect();
    if short.len() < name.len() {
        short.push('…');
    }
    let mut quoted = String::new();
    let _ = write!(quoted, "{short:?}");
    quoted
}

fn has_text(value: &Value) -> bool {
    match value {
        Value::Array(items) => items.iter().any(has_text),
        Value::Object(object) => object.values().any(has_text),
        _ => value.is_string(),
    }
}

fn is_plain(value: &Value) -> bool {
    !value.is_array() && !value.is_object()
}

fn all(value: &Value, item: impl Fn(&Value) -> bool) -> bool {
    value.as_array().is_some_and(|items| items.iter().all(item))
}

fn check_shape(shape: Shape, name: &str, value: &mut Value) -> Result<(), Refusal> {
    let must = |holds: bool, what: &str| {
        if holds {
            Ok(())
        } else {
            Err(format!("{name} must be {what}"))
        }
    };
    match shape {
        Shape::Plain => must(is_plain(value), "text, a number, true or false"),
        Shape::Texts => must(
            value.is_string() || all(value, Value::is_string),
            "text or a list of texts",
        ),
        Shape::PlainObject => must(
            value
                .as_object()
                .is_some_and(|object| object.values().all(is_plain)),
            "an object of plain values",
        ),
        Shape::Options => must(
            value.as_object().is_some_and(|object| {
                object.iter().all(|(name, value)| {
                    is_plain(value) || (name == "stop" && all(value, Value::is_string))
                })
            }),
            "an object of plain values, or a list of texts in \"stop\"",
        ),
        Shape::LogitBias => must(
            all(value, |pair| all(pair, is_plain))
                || value
                    .as_object()
                    .is_some_and(|object| object.values().all(is_plain)),
            "an object of plain values or a list of pairs",
        ),
        Shape::One => must(
            value.as_u64() == Some(1),
            "1; send one request for each answer",
        ),
        Shape::Messages => {
            let messages = value
                .as_array_mut()
                .ok_or_else(|| format!("{name} must be a list"))?;
            messages.iter_mut().try_for_each(message)
        }
        Shape::Tools => {
            let tools = value
                .as_array_mut()
                .ok_or_else(|| format!("{name} must be a list"))?;
            tools.iter_mut().try_for_each(|tool| {
                let tool = only(tool, name, &["type", "function"])?;
                function_type(tool, name)?;
                let described = tool
                    .get_mut("function")
                    .ok_or_else(|| format!("a tool in {name} must have a \"function\""))?;
                function(described, name)
            })
        }
        Shape::Functions => value
            .as_array_mut()
            .ok_or_else(|| format!("{name} must be a list"))?
            .iter_mut()
            .try_for_each(|described| function(described, name)),
        Shape::FunctionChoice => {
            if value.is_string() {
                return Ok(());
            }
            plain_except(only(value, name, &["name"])?, name, "")
        }
        Shape::ToolChoice => {
            if value.is_string() {
                return Ok(());
            }
            let choice = only(value, name, &["type", "function"])?;
            function_type(choice, name)?;
            match choice.get_mut("function") {
                Some(function) => {
                    let function = only(function, name, &["name"])?;
                    plain_except(function, name, "")
                }
                None => Ok(()),
            }
        }
        Shape::ResponseFormat => {
            let format = only(value, name, &["type", "json_schema", "schema"])?;
            let kind = format.get("type").and_then(Value::as_str);
            if !matches!(kind, Some("text" | "json_object" | "json_schema")) {
                return Err(format!(
                    "the \"type\" of {name} must be text, json_object or json_schema"
                ));
            }
            // llama.cpp also takes the schema here.
            format.get("schema").map_or(Ok(()), local_references)?;
            match format.get_mut("json_schema") {
                Some(schema) => {
                    let schema = only(schema, name, &["name", "description", "schema", "strict"])?;
                    plain_except(schema, name, "schema")?;
                    schema.get("schema").map_or(Ok(()), local_references)
                }
                None => Ok(()),
            }
        }
        // A runtime hands these to its chat template beside its own
        // arguments, which must not be replaced.
        Shape::TemplateVariables => {
            let variables = only(
                value,
                name,
                &["enable_thinking", "thinking", "reasoning_effort"],
            )?;
            plain_except(variables, name, "")
        }
    }
}

/// `value` as an object that has no other fields than `fields`: others are left
/// out.
fn only<'a>(
    value: &'a mut Value,
    within: &str,
    fields: &[&str],
) -> Result<&'a mut Map<String, Value>, Refusal> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{within} must hold an object there"))?;
    drop_empty(object);
    object.retain(|key, _| fields.contains(&key.as_str()));
    Ok(object)
}

/// Refuse a value that is not plain in any field but `except`.
fn plain_except(object: &Map<String, Value>, within: &str, except: &str) -> Result<(), Refusal> {
    match object
        .iter()
        .find(|(key, value)| *key != except && !is_plain(value))
    {
        Some((key, _)) => Err(format!(
            "{} in {within} must be text, a number, true or false",
            shown(key)
        )),
        None => Ok(()),
    }
}

fn function_type(object: &Map<String, Value>, within: &str) -> Result<(), Refusal> {
    if object.get("type").and_then(Value::as_str) == Some("function") {
        Ok(())
    } else {
        Err(format!(
            "{within} may hold only functions that the caller runs itself (\"type\": \"function\")"
        ))
    }
}

/// What a function that the caller runs is called and takes.
fn function(value: &mut Value, within: &str) -> Result<(), Refusal> {
    let fields = &["name", "description", "parameters", "strict"];
    let function = only(value, within, fields)?;
    plain_except(function, within, "parameters")?;
    function.get("parameters").map_or(Ok(()), local_references)
}

/// A JSON schema may refer only to its own parts, never to one elsewhere.
fn local_references(schema: &Value) -> Result<(), Refusal> {
    match schema {
        Value::Object(object) => {
            for (key, value) in object {
                let refers = matches!(key.as_str(), "$ref" | "$dynamicRef" | "$recursiveRef");
                // A property may be called "$ref": it is then an object.
                if refers && value.as_str().is_some_and(|to| !to.starts_with('#')) {
                    return Err(format!(
                        "{} in a schema may refer only to a part of the same schema",
                        shown(key)
                    ));
                }
                local_references(value)?;
            }
            Ok(())
        }
        Value::Array(items) => items.iter().try_for_each(local_references),
        _ => Ok(()),
    }
}

fn message(message: &mut Value) -> Result<(), Refusal> {
    const WITHIN: &str = "a message";
    // A message that says nothing says so: a runtime may ask for the field.
    let empty = message
        .get("content")
        .filter(|content| content.is_null() || *content == &json!([]))
        .cloned();
    let message = only(
        message,
        WITHIN,
        &[
            "role",
            "content",
            "name",
            "refusal",
            "reasoning",
            "reasoning_content",
            "tool_calls",
            "tool_call_id",
            "function_call",
        ],
    )?;
    if let Some(empty) = empty {
        message.insert("content".into(), empty);
    }
    for (key, value) in message.iter_mut() {
        match key.as_str() {
            "content" => content(value)?,
            // Its first form, before "tool_calls".
            "function_call" => {
                only(value, WITHIN, &["name", "arguments"])?;
            }
            "tool_calls" => {
                let calls = value
                    .as_array_mut()
                    .ok_or("\"tool_calls\" must be a list")?;
                for call in calls {
                    let call = only(call, "\"tool_calls\"", &["id", "type", "index", "function"])?;
                    if let Some(function) = call.get_mut("function") {
                        // Arguments are text, or the object some clients send.
                        only(function, "\"tool_calls\"", &["name", "arguments"])?;
                    }
                    for field in ["id", "type", "index"] {
                        if !call.get(field).is_none_or(is_plain) {
                            return Err(format!(
                                "\"{field}\" in \"tool_calls\" must be text, a number, true or false"
                            ));
                        }
                    }
                }
            }
            _ if is_plain(value) => {}
            _ => {
                return Err(format!(
                    "{} in {WITHIN} must be text, a number, true or false",
                    shown(key)
                ))
            }
        }
    }
    Ok(())
}

fn content(content: &mut Value) -> Result<(), Refusal> {
    let parts = match content {
        Value::String(_) | Value::Null => return Ok(()),
        Value::Array(parts) => parts,
        _ => return Err("the content of a message must be text or a list of parts".into()),
    };
    for part in parts {
        let kind = part
            .get("type")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_owned();
        match kind.as_str() {
            "text" => {
                let part = only(part, "a text part", &["type", "text"])?;
                plain_except(part, "a text part", "")?;
            }
            "refusal" => {
                let part = only(part, "a refusal part", &["type", "refusal"])?;
                plain_except(part, "a refusal part", "")?;
            }
            "image_url" | "input_image" => image_part(part)?,
            "input_audio" => {
                let part = only(part, "an audio part", &["type", "input_audio"])?;
                let audio = part
                    .get_mut("input_audio")
                    .ok_or("an audio part must have an \"input_audio\"")?;
                let audio = only(audio, "an audio part", &["data", "format"])?;
                plain_except(audio, "an audio part", "")?;
                if !audio
                    .get("data")
                    .and_then(Value::as_str)
                    .is_some_and(is_base64)
                {
                    return Err("audio must be inside the request, as base64 \"data\"; audio at an address or in a file is not accepted".into());
                }
            }
            _ => {
                return Err(format!(
                "a message part of type {} is not accepted; send text, image_url or input_audio",
                shown(&kind)
            ))
            }
        }
    }
    Ok(())
}

fn image_part(part: &mut Value) -> Result<(), Refusal> {
    const WITHIN: &str = "an image part";
    let part = only(part, WITHIN, &["type", "image_url"])?;
    let image = part
        .get_mut("image_url")
        .ok_or("an image part must have an \"image_url\"")?;
    let url = if image.is_string() {
        &*image
    } else {
        let image = only(image, WITHIN, &["url", "detail"])?;
        plain_except(image, WITHIN, "")?;
        image.get("url").unwrap_or(&Value::Null)
    };
    if url.as_str().is_some_and(is_inline_image) {
        Ok(())
    } else {
        Err("an image must be inside the request, as data:image/png;base64,… (or jpeg, webp, gif or bmp); one at an address or in a file is not accepted".into())
    }
}

/// `data:image/<format>;base64,<base64>`, and nothing else a runtime could
/// read as an address or a path.
fn is_inline_image(url: &str) -> bool {
    url.strip_prefix("data:image/")
        .and_then(|rest| rest.split_once(";base64,"))
        .is_some_and(|(format, data)| {
            matches!(format, "png" | "jpeg" | "jpg" | "webp" | "gif" | "bmp") && is_base64(data)
        })
}

/// A file in a body that was checked.
pub(crate) enum File<'a> {
    /// A picture, as a data URL.
    Picture(&'a mut Value),
    /// A recording: its "data" and its "format".
    Recording(&'a mut Map<String, Value>),
}

/// The files in a body that was checked. The rules let none in elsewhere.
pub(crate) fn files(body: &mut Map<String, Value>) -> Vec<File<'_>> {
    let messages = body.get_mut("messages").and_then(Value::as_array_mut);
    messages
        .into_iter()
        .flatten()
        .filter_map(|message| message.get_mut("content")?.as_array_mut())
        .flatten()
        .filter_map(file)
        .collect()
}

fn file(part: &mut Value) -> Option<File<'_>> {
    part.as_object_mut()?
        .iter_mut()
        .find_map(|(name, value)| match (name.as_str(), value) {
            ("input_audio", Value::Object(audio)) => Some(File::Recording(audio)),
            ("image_url", Value::Object(image)) => image.get_mut("url").map(File::Picture),
            ("image_url", url) => Some(File::Picture(url)),
            _ => None,
        })
}

fn is_base64(data: &str) -> bool {
    let digits = data.trim_end_matches('=');
    !digits.is_empty()
        && data.len() - digits.len() <= 2
        && digits
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'+' | b'/'))
        && data.len().is_multiple_of(4)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn checked(change: Value) -> Result<Value, Refusal> {
        let mut body = json!({"model": "writer", "messages": [{"role": "user", "content": "hi"}]});
        for (key, value) in change.as_object().unwrap() {
            body[key] = value.clone();
        }
        check(BodyRules::Chat, body.as_object_mut().unwrap()).map(|()| body)
    }

    #[test]
    fn what_openai_clients_send_passes_unchanged() {
        let schema = json!({"type": "object", "properties": {"$ref": {"type": "string"},
            "a": {"$ref": "#/$defs/a"}}, "$defs": {"a": {"type": "string"}}});
        for change in [
            json!({"stream": true, "stream_options": {"include_usage": true},
                "temperature": 0.2, "top_k": 40, "stop": ["a", "b"], "n": 1,
                "logit_bias": {"5": -100}, "reasoning_effort": "low",
                "tools": [{"type": "function", "function": {"name": "f",
                    "description": "d", "parameters": schema, "strict": true}}],
                "tool_choice": {"type": "function", "function": {"name": "f"}},
                "response_format": {"type": "json_schema",
                    "json_schema": {"name": "a", "strict": true, "schema": schema}}}),
            json!({"response_format": {"type": "json_object", "schema": schema},
                "logit_bias": [[5, -100], ["a", false]], "thinking": {"type": "disabled"},
                "options": {"stop": ["a"], "seed": 1}}),
            json!({"messages": [{"role": "assistant", "content": null,
                "function_call": {"name": "f", "arguments": "{}"}}]}),
            json!({"messages": [{"role": "user", "content": [
                {"type": "text", "text": "a"},
                {"type": "image_url",
                    "image_url": {"url": "data:image/png;base64,AAAA", "detail": "low"}},
                {"type": "input_audio", "input_audio": {"data": "AAAA", "format": "wav"}}]}]}),
        ] {
            let passed = checked(change.clone()).unwrap();
            for (key, value) in change.as_object().unwrap() {
                assert_eq!(&passed[key], value);
            }
        }
    }

    fn whole(change: Value) -> Value {
        checked(change).unwrap()
    }

    #[test]
    fn a_connectors_callers_have_fields_that_are_not_listed_left_out() {
        for (rules, body) in [
            (BodyRules::Chat, whole(json!({}))),
            (BodyRules::Image, json!({"model": "m", "prompt": "a"})),
            (BodyRules::Speech, json!({"model": "m", "input": "a"})),
        ] {
            let mut more = body.clone();
            for (name, value) in [
                ("session_id", json!("a")),
                ("lora_path", json!("/a")),
                ("some", json!({"thing": ["http://127.0.0.1"]})),
                // Other names of a limit that is listed.
                ("n_cmpl", json!(4)),
                ("num_return_sequences", json!(4)),
                ("n_predict", json!(-1)),
                ("max_new_tokens", json!(9)),
                ("Model", json!("a")),
                ("n ", json!(4)),
                // A name of media, but none is there.
                ("image", json!([1, 2])),
                ("audio", json!(false)),
            ] {
                more[name] = value;
            }
            check(rules, more.as_object_mut().unwrap()).unwrap();
            assert_eq!(more, body);
        }
        let mut best = whole(json!({"best_of": 4}));
        check(BodyRules::Chat, best.as_object_mut().unwrap()).unwrap();
        assert_eq!(best, whole(json!({})));
    }

    #[test]
    fn a_connectors_callers_are_told_when_media_would_be_left_out() {
        for (name, value) in [
            ("image", json!("http://127.0.0.1/a.png")),
            ("images", json!(["AAAA"])),
            ("input_image", json!({"url": "file:///a"})),
            ("ref_audio", json!("a.wav")),
            ("multi_modal_data", json!({"image": ["/a"]})),
        ] {
            for body in [json!({"input": "a"}), whole(json!({}))] {
                let mut body = body;
                body[name] = value.clone();
                let rules = match body.get("input") {
                    Some(_) => BodyRules::Speech,
                    None => BodyRules::Chat,
                };
                let reason = check(rules, body.as_object_mut().unwrap()).unwrap_err();
                assert_eq!(reason, format!("the field \"{name}\" is not accepted"));
            }
        }
    }

    #[test]
    fn what_a_runtime_could_open_or_run_is_refused() {
        let part = |part: Value| json!({"messages": [{"role": "user", "content": [part]}]});
        for change in [
            json!({"image": "a.png"}),
            json!({"n": 2}),
            json!({"logit_bias": {"a": {"b": 1}}}),
            json!({"options": {"images": ["a"]}}),
            json!({"tools": [{"type": "mcp", "server_url": "x"}]}),
            json!({"response_format": {"type": "json_object", "schema": {"$ref": "other.json"}}}),
            json!({"response_format": {"type": "structural_tag"}}),
            json!({"messages": "hi"}),
            part(json!({"type": "image_url", "image_url": {"url": "https://example.org/a.png"}})),
            part(json!({"type": "image_url", "image_url": "data:image/svg+xml;base64,AAAA"})),
            part(json!({"type": "input_audio", "input_audio": {"data": "a.wav"}})),
            part(json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AAAA"}})),
        ] {
            assert!(checked(change.clone()).is_err(), "{change}");
        }
    }
}
