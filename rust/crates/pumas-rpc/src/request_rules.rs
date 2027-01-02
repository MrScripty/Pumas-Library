//! What a request from somebody else's computer may hold: one on the network
//! listener, or one that a connector brings.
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
    /// Those of [`OPTIONS`], with a text or a list of texts in "stop".
    Options,
    /// One text of a few letters, which the route reads itself.
    Short,
    /// Few texts, or one of as few letters: an engine does some work for each.
    Names,
    /// How likely each token is: an object, or llama.cpp's list of pairs.
    LogitBias,
    /// One text, or one list of tokens: a runtime runs several at once.
    OnePrompt,
    /// Text, tokens, or a list of either.
    Input,
    /// Text or `{"text": …}`.
    Document,
    Documents,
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

/// Who sent a request.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sender {
    /// An app of the owner's on the network. It learns the name of each field
    /// that is not accepted.
    Network,
    /// A stranger, through a connector. Their clients add fields of their own,
    /// so one that is not listed is left out, unless it holds media: the answer
    /// would be about something else.
    Connector,
}

/// How a text is generated, for chat and completions.
const GENERATION: Fields = &[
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
];

const CHAT: Fields = &[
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
];

/// What else a chat through a connector may hold: more of OpenAI's fields, and
/// texts that llama.cpp and Ollama only read.
const CONNECTOR_CHAT: Fields = &[
    ("functions", Shape::Functions),
    ("function_call", Shape::FunctionChoice),
    ("think", Shape::Plain),
    ("thinking", Shape::PlainObject),
    ("options", Shape::Options),
    ("metadata", Shape::PlainObject),
    ("modalities", Shape::Texts),
    ("prompt_cache_key", Shape::Plain),
    ("prompt_cache_retention", Shape::Plain),
    ("safety_identifier", Shape::Plain),
    ("service_tier", Shape::Plain),
    ("verbosity", Shape::Plain),
    ("reasoning_format", Shape::Plain),
    ("grammar", Shape::Plain),
    ("samplers", Shape::Names),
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
    ("dry_sequence_breakers", Shape::Names),
];

/// The names of the fields that a chat with a model on this computer may have.
pub(crate) fn chat_names() -> impl Iterator<Item = &'static str> {
    [GENERATION, CHAT, CONNECTOR_CHAT]
        .into_iter()
        .flatten()
        .map(|(name, _)| *name)
}

/// What clients call a wish for another answer that nothing here fulfils, and
/// what to send instead, if there is something. A caller learns of these; any
/// other field that is not listed is left out without a word.
type Wishes = &'static [(&'static str, &'static str)];

const CHAT_WISHES: Wishes = &[
    ("format", "send \"response_format\" instead"),
    ("guided_choice", "send \"grammar\" instead"),
    ("guided_grammar", "send \"grammar\" instead"),
    ("guided_json", "send \"response_format\" instead"),
    ("guided_regex", "send \"grammar\" instead"),
    ("json_schema", "send \"response_format\" instead"),
    ("structured_outputs", "send \"response_format\" instead"),
];

const IMAGE_WISHES: Wishes = &[
    ("cfg_scale", ""),
    ("guidance", ""),
    ("guidance_scale", ""),
    ("negative_prompt", ""),
    ("num_inference_steps", ""),
    ("quality", ""),
    ("sampler", ""),
    ("scheduler", ""),
    ("steps", ""),
    ("strength", ""),
    ("style", ""),
];

const SPEECH_WISHES: Wishes = &[("instructions", ""), ("language", "")];

/// The options of Ollama that a chat may hold. Others say how its engine loads
/// a model, such as "num_ctx", or what this list has under another name.
const OPTIONS: &[&str] = &[
    "frequency_penalty",
    "min_p",
    "mirostat",
    "mirostat_eta",
    "mirostat_tau",
    "num_predict",
    "penalize_newline",
    "presence_penalty",
    "repeat_last_n",
    "repeat_penalty",
    "seed",
    "stop",
    "temperature",
    "tfs_z",
    "top_k",
    "top_p",
    "typical_p",
];

/// How many of the last tokens a penalty looks at. An engine makes room for as
/// many, and -1 stands for its whole context.
const LOOKS_BACK: &[&str] = &["dry_penalty_last_n", "repeat_last_n"];

/// The same for a model whose context is not known.
const MOST_TOKENS_BACK: u64 = 128 * 1024;

/// How many other tokens a runtime lists for each of the answer, as OpenAI has
/// it.
const MOST_LOGPROBS: u64 = 20;

/// The names in a list for which an engine does some work each.
const MOST_NAMES: usize = 32;

/// The letters of a text that is a few numbers or a word.
const MOST_LETTERS: usize = 32;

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

const COMPLETION: Fields = &[
    ("prompt", Shape::OnePrompt),
    ("suffix", Shape::Plain),
    ("echo", Shape::Plain),
    ("best_of", Shape::One),
];

const EMBEDDING: Fields = &[
    ("model", Shape::Plain),
    ("input", Shape::Input),
    ("encoding_format", Shape::Plain),
    ("dimensions", Shape::Plain),
    ("user", Shape::Plain),
];

const RERANK: Fields = &[
    ("model", Shape::Plain),
    ("query", Shape::Document),
    ("documents", Shape::Documents),
    ("top_n", Shape::Plain),
    ("return_documents", Shape::Plain),
];

const IMAGE: Fields = &[
    ("model", Shape::Plain),
    ("prompt", Shape::Plain),
    ("n", Shape::One),
    ("width", Shape::Plain),
    ("height", Shape::Plain),
    // OpenAI's width and height in one, such as "512x768".
    ("size", Shape::Short),
    // A cloud model's; the route refuses it for a local one.
    ("quality", Shape::Plain),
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
    Completion,
    Embedding,
    Rerank,
    Image,
    Speech,
    /// The typed model operations: their contract refuses every field it does
    /// not have and takes only inline media, and Pumas writes the runtime's
    /// request from it. Only the kinds of media are checked here.
    Typed,
    /// An upload whose fields the route itself lists and reads; none of them
    /// is forwarded.
    Upload,
}

/// Why a body is refused.
type Refusal = String;

/// Check `body`, a JSON document, for a route with `rules`.
pub(crate) fn check(rules: BodyRules, from: Sender, body: &mut Value) -> Result<(), Refusal> {
    match rules {
        BodyRules::Upload => return Ok(()),
        BodyRules::Typed => return body.get("input").map_or(Ok(()), typed_media),
        _ => {}
    }
    let body = body
        .as_object_mut()
        .ok_or("the request body must be a JSON object")?;
    check_fields(rules, from, body)
}

/// [`check`] for a body that is known to be an object.
pub(crate) fn check_fields(
    rules: BodyRules,
    from: Sender,
    body: &mut Map<String, Value>,
) -> Result<(), Refusal> {
    let lists: &[Fields] = match rules {
        BodyRules::Chat if from == Sender::Connector => &[GENERATION, CHAT, CONNECTOR_CHAT],
        BodyRules::Chat => &[GENERATION, CHAT],
        BodyRules::Completion => &[GENERATION, COMPLETION],
        BodyRules::Embedding => &[EMBEDDING],
        BodyRules::Rerank => &[RERANK],
        BodyRules::Image => &[IMAGE],
        BodyRules::Speech => &[SPEECH],
        BodyRules::Typed | BodyRules::Upload => return Ok(()),
    };
    drop_empty(body);
    body.retain(|_, value| value.as_object().is_none_or(|object| !object.is_empty()));
    if from == Sender::Connector {
        let wishes = match rules {
            BodyRules::Chat => CHAT_WISHES,
            BodyRules::Image => IMAGE_WISHES,
            BodyRules::Speech => SPEECH_WISHES,
            _ => &[],
        };
        check_wishes(wishes, body)?;
    }
    let shape_of = |name: &str| {
        let mut fields = lists.iter().copied().flatten();
        fields
            .find(|(field, _)| *field == name)
            .map(|(_, shape)| *shape)
    };
    for (name, value) in body.iter_mut() {
        match shape_of(name) {
            Some(shape) => check_shape(shape, from, &shown(name), value)?,
            None if from == Sender::Connector && !is_media(name, value) => {}
            None => return Err(not_accepted(name)),
        }
    }
    body.retain(|name, _| shape_of(name).is_some());
    Ok(())
}

/// Hold the numbers by which an engine makes room, in a chat that a connector
/// brings and that was checked, to what the model can use: `context` tokens, if
/// that is known.
pub(crate) fn bound_numbers(
    body: &mut Map<String, Value>,
    context: Option<u64>,
) -> Result<(), Refusal> {
    let context = context.filter(|tokens| *tokens > 0);
    let most = context.unwrap_or(MOST_TOKENS_BACK);
    look_back_at_most(body, most)?;
    // llama.cpp, which reads them here, takes only a number of tokens; Ollama
    // knows -1 in its options.
    for name in LOOKS_BACK {
        if body.get(*name).and_then(Value::as_i64) == Some(-1) {
            body.remove(*name);
            if let Some(tokens) = context {
                body.insert((*name).into(), json!(tokens));
            }
        }
    }
    if let Some(Value::Object(options)) = body.get_mut("options") {
        look_back_at_most(options, most)?;
    }
    for name in ["logprobs", "top_logprobs"] {
        let fits = |value: &Value| match value {
            Value::Bool(_) => true,
            value => value.as_u64().is_some_and(|count| count <= MOST_LOGPROBS),
        };
        if !body.get(name).is_none_or(fits) {
            return Err(format!(
                "\"{name}\" must be a whole number up to {MOST_LOGPROBS}"
            ));
        }
    }
    Ok(())
}

/// Looking back further than the context has the same effect as all of it.
fn look_back_at_most(object: &mut Map<String, Value>, most: u64) -> Result<(), Refusal> {
    for name in LOOKS_BACK {
        let Some(value) = object.get_mut(*name) else {
            continue;
        };
        match (value.as_i64(), value.as_u64()) {
            (Some(-1), _) => {}
            (_, Some(tokens)) if tokens <= most => {}
            (_, Some(_)) => *value = json!(most),
            _ => {
                return Err(format!(
                    "\"{name}\" must be a whole number of tokens, or -1 for the whole context"
                ))
            }
        }
    }
    Ok(())
}

/// Refuse a wish that would be left out. One that holds nothing, or leaves it to
/// the model, is no wish.
fn check_wishes(wishes: Wishes, body: &mut Map<String, Value>) -> Result<(), Refusal> {
    for (name, instead) in wishes {
        let Some(value) = body.remove(*name) else {
            continue;
        };
        if value != "" && value != "auto" {
            let instead = match *instead {
                "" => "leave it out",
                instead => instead,
            };
            return Err(format!(
                "the field \"{name}\" is not accepted, and the answer would be another one \
                 without it; {instead}"
            ));
        }
    }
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
pub(crate) fn shown(name: &str) -> String {
    let mut short: String = name.chars().take(64).collect();
    if short.len() < name.len() {
        short.push('…');
    }
    let mut quoted = String::new();
    let _ = write!(quoted, "{short:?}");
    quoted
}

fn not_accepted(name: &str) -> Refusal {
    format!("the field {} is not accepted", shown(name))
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

fn check_shape(shape: Shape, from: Sender, name: &str, value: &mut Value) -> Result<(), Refusal> {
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
        Shape::Options => {
            let options = value
                .as_object_mut()
                .ok_or_else(|| format!("{name} must be an object"))?;
            if let Some((media, _)) = options.iter().find(|(key, value)| is_media(key, value)) {
                return Err(format!(
                    "the field {} is not accepted in {name}",
                    shown(media)
                ));
            }
            options.retain(|key, _| OPTIONS.contains(&key.as_str()));
            let holds = options.iter().all(|(key, value)| {
                is_plain(value) || (key == "stop" && all(value, Value::is_string))
            });
            must(
                holds,
                "an object of plain values, or a list of texts in \"stop\"",
            )
        }
        Shape::Short => must(
            value
                .as_str()
                .is_some_and(|text| text.chars().count() <= MOST_LETTERS),
            &format!("text of at most {MOST_LETTERS} letters"),
        ),
        Shape::Names => must(
            match value {
                Value::String(names) => names.chars().count() <= MOST_NAMES,
                Value::Array(names) => {
                    names.len() <= MOST_NAMES && names.iter().all(Value::is_string)
                }
                _ => false,
            },
            &format!("a list of at most {MOST_NAMES} texts"),
        ),
        Shape::LogitBias => must(
            all(value, |pair| all(pair, is_plain))
                || value
                    .as_object()
                    .is_some_and(|object| object.values().all(is_plain)),
            "an object of plain values or a list of pairs",
        ),
        Shape::OnePrompt => must(
            value.is_string()
                || all(value, Value::is_u64)
                || value.as_array().is_some_and(|prompts| {
                    prompts.len() == 1
                        && (prompts[0].is_string() || all(&prompts[0], Value::is_u64))
                }),
            "one text or one list of tokens; send one request for each prompt",
        ),
        Shape::Input => must(
            value.is_string()
                || all(value, Value::is_u64)
                || all(value, |item| item.is_string() || all(item, Value::is_u64)),
            "text, a list of tokens, or a list of either",
        ),
        Shape::Document => must(is_document(value), "text"),
        Shape::Documents => must(all(value, is_document), "a list of texts"),
        Shape::One => must(
            value.as_u64() == Some(1),
            "1; send one request for each answer",
        ),
        Shape::Messages => {
            let messages = value
                .as_array_mut()
                .ok_or_else(|| format!("{name} must be a list"))?;
            messages
                .iter_mut()
                .try_for_each(|value| message(value, from))
        }
        Shape::Tools => {
            let tools = value
                .as_array_mut()
                .ok_or_else(|| format!("{name} must be a list"))?;
            tools.iter_mut().try_for_each(|tool| {
                let tool = only(tool, from, name, &["type", "function"])?;
                function_type(tool, name)?;
                let described = tool
                    .get_mut("function")
                    .ok_or_else(|| format!("a tool in {name} must have a \"function\""))?;
                function(described, from, name)
            })
        }
        Shape::Functions => value
            .as_array_mut()
            .ok_or_else(|| format!("{name} must be a list"))?
            .iter_mut()
            .try_for_each(|described| function(described, from, name)),
        Shape::FunctionChoice => {
            if value.is_string() {
                return Ok(());
            }
            plain_except(only(value, from, name, &["name"])?, name, "")
        }
        Shape::ToolChoice => {
            if value.is_string() {
                return Ok(());
            }
            let choice = only(value, from, name, &["type", "function"])?;
            function_type(choice, name)?;
            match choice.get_mut("function") {
                Some(function) => {
                    let function = only(function, from, name, &["name"])?;
                    plain_except(function, name, "")
                }
                None => Ok(()),
            }
        }
        Shape::ResponseFormat => {
            let format = only(value, from, name, &["type", "json_schema", "schema"])?;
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
                    let schema = only(
                        schema,
                        from,
                        name,
                        &["name", "description", "schema", "strict"],
                    )?;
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
                from,
                name,
                &["enable_thinking", "thinking", "reasoning_effort"],
            )?;
            plain_except(variables, name, "")
        }
    }
}

fn is_document(value: &Value) -> bool {
    value.is_string()
        || value.as_object().is_some_and(|document| {
            document.len() == 1 && document.get("text").is_some_and(Value::is_string)
        })
}

/// `value` as an object that has no other fields than `fields`. Another is
/// left out of what a connector brings, and refused otherwise.
fn only<'a>(
    value: &'a mut Value,
    from: Sender,
    within: &str,
    fields: &[&str],
) -> Result<&'a mut Map<String, Value>, Refusal> {
    let object = value
        .as_object_mut()
        .ok_or_else(|| format!("{within} must hold an object there"))?;
    drop_empty(object);
    if from == Sender::Connector {
        object.retain(|key, _| fields.contains(&key.as_str()));
    }
    match object.keys().find(|key| !fields.contains(&key.as_str())) {
        Some(unknown) => Err(format!("{} in {within}", not_accepted(unknown))),
        None => Ok(object),
    }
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
fn function(value: &mut Value, from: Sender, within: &str) -> Result<(), Refusal> {
    let fields = &["name", "description", "parameters", "strict"];
    let function = only(value, from, within, fields)?;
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

fn message(message: &mut Value, from: Sender) -> Result<(), Refusal> {
    const WITHIN: &str = "a message";
    // A message that says nothing says so: a runtime may ask for the field.
    let empty = message
        .get("content")
        .filter(|content| content.is_null() || *content == &json!([]))
        .cloned();
    let message = only(
        message,
        from,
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
            "images",
            "extra_content",
        ],
    )?;
    if let Some(empty) = empty {
        message.insert("content".into(), empty);
    }
    for (key, value) in message.iter_mut() {
        match key.as_str() {
            "content" => content(value, from)?,
            // Its first form, before "tool_calls".
            "function_call" => {
                only(value, from, WITHIN, &["name", "arguments"])?;
            }
            "tool_calls" => {
                let calls = value
                    .as_array_mut()
                    .ok_or("\"tool_calls\" must be a list")?;
                for call in calls {
                    let call = only(
                        call,
                        from,
                        "\"tool_calls\"",
                        &["id", "type", "index", "function", "extra_content"],
                    )?;
                    if let Some(extra) = call.get_mut("extra_content") {
                        extra_content(extra, from)?;
                    }
                    if let Some(function) = call.get_mut("function") {
                        // Arguments are text, or the object some clients send.
                        only(function, from, "\"tool_calls\"", &["name", "arguments"])?;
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
            // Images an earlier answer made.
            "images" => {
                let images = value.as_array_mut().ok_or("\"images\" must be a list")?;
                for image in images {
                    image_part(
                        image,
                        from,
                        &["type", "image_url", "index", "extra_content"],
                    )?;
                }
            }
            "extra_content" => extra_content(value, from)?,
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

fn content(content: &mut Value, from: Sender) -> Result<(), Refusal> {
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
                let part = only(part, from, "a text part", &["type", "text"])?;
                plain_except(part, "a text part", "")?;
            }
            "refusal" => {
                let part = only(part, from, "a refusal part", &["type", "refusal"])?;
                plain_except(part, "a refusal part", "")?;
            }
            "image_url" | "input_image" => image_part(part, from, &["type", "image_url"])?,
            "input_audio" => {
                let part = only(part, from, "an audio part", &["type", "input_audio"])?;
                let audio = part
                    .get_mut("input_audio")
                    .ok_or("an audio part must have an \"input_audio\"")?;
                let audio = only(audio, from, "an audio part", &["data", "format"])?;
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

fn image_part(part: &mut Value, from: Sender, fields: &[&str]) -> Result<(), Refusal> {
    const WITHIN: &str = "an image part";
    let part = only(part, from, WITHIN, fields)?;
    if let Some(extra) = part.get_mut("extra_content") {
        extra_content(extra, from)?;
    }
    if !["type", "index"]
        .iter()
        .all(|field| part.get(*field).is_none_or(is_plain))
    {
        return Err(format!("{WITHIN} must have plain values"));
    }
    let image = part
        .get_mut("image_url")
        .ok_or("an image part must have an \"image_url\"")?;
    let url = if image.is_string() {
        &*image
    } else {
        let image = only(image, from, WITHIN, &["url", "detail"])?;
        plain_except(image, WITHIN, "")?;
        image.get("url").unwrap_or(&Value::Null)
    };
    if url.as_str().is_some_and(is_inline_image) {
        Ok(())
    } else {
        Err("an image must be inside the request, as data:image/png;base64,… (or jpeg, webp, gif or bmp); one at an address or in a file is not accepted".into())
    }
}

/// What a cloud provider signed in an earlier answer, which it wants back.
fn extra_content(value: &mut Value, from: Sender) -> Result<(), Refusal> {
    const WITHIN: &str = "\"extra_content\"";
    let of = only(value, from, WITHIN, &["google", "anthropic"])?;
    if let Some(google) = of.get_mut("google") {
        let google = only(google, from, WITHIN, &["thought_signature"])?;
        plain_except(google, WITHIN, "")?;
    }
    if let Some(anthropic) = of.get_mut("anthropic") {
        let anthropic = only(anthropic, from, WITHIN, &["thinking_blocks"])?;
        if let Some(blocks) = anthropic.get_mut("thinking_blocks") {
            let blocks = blocks
                .as_array_mut()
                .ok_or("\"thinking_blocks\" must be a list")?;
            for block in blocks {
                let fields = &["type", "thinking", "signature", "data", "index"];
                plain_except(only(block, from, WITHIN, fields)?, WITHIN, "")?;
            }
        }
    }
    Ok(())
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
    /// A picture of a typed operation: its "encoding" and its "data_base64".
    Typed(&'a mut Map<String, Value>),
}

/// The files in a body that was checked. The rules let none in elsewhere.
pub(crate) fn files(rules: BodyRules, body: &mut Map<String, Value>) -> Vec<File<'_>> {
    let mut found = Vec::new();
    match rules {
        BodyRules::Chat => {
            let messages = body.get_mut("messages").and_then(Value::as_array_mut);
            let fields = messages
                .into_iter()
                .flatten()
                .filter_map(Value::as_object_mut)
                .flatten()
                .filter(|(name, _)| matches!(name.as_str(), "content" | "images"));
            for (_, parts) in fields {
                let parts = parts.as_array_mut().into_iter().flatten();
                found.extend(parts.filter_map(file));
            }
        }
        BodyRules::Typed => {
            if let Some(input) = body.get_mut("input") {
                typed_files(input, &mut found);
            }
        }
        _ => {}
    }
    found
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

/// The caller's own words to a decision model, whatever is in them.
const STATE: &str = "state";

/// Refuse media in a typed operation's input that Pumas cannot write anew.
/// Audio reaches every engine as samples in a WAV that Pumas writes.
fn typed_media(input: &Value) -> Result<(), Refusal> {
    match input {
        Value::Array(items) => items.iter().try_for_each(typed_media),
        Value::Object(object) if object.contains_key("data_base64") => {
            match object.get("encoding").and_then(Value::as_str) {
                None | Some("png" | "jpeg" | "pcm_s16le" | "pcm_f32le" | "file") => Ok(()),
                Some(other) => Err(format!(
                    "media with the encoding {} is not accepted; send images or audio",
                    shown(other)
                )),
            }
        }
        Value::Object(object) => object
            .iter()
            .filter(|(name, _)| *name != STATE)
            .try_for_each(|(_, value)| typed_media(value)),
        _ => Ok(()),
    }
}

fn typed_files<'a>(input: &'a mut Value, found: &mut Vec<File<'a>>) {
    match input {
        Value::Array(items) => items.iter_mut().for_each(|item| typed_files(item, found)),
        Value::Object(object) => {
            let encoding = object.get("encoding").and_then(Value::as_str);
            match object.contains_key("data_base64") {
                true if matches!(encoding, Some("png" | "jpeg")) => {
                    found.push(File::Typed(object));
                }
                true => {}
                false => object
                    .iter_mut()
                    .filter(|(name, _)| *name != STATE)
                    .for_each(|(_, value)| typed_files(value, found)),
            }
        }
        _ => {}
    }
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
    use serde_json::json;

    fn chat(change: Value) -> Value {
        let mut body = json!({"model": "writer",
            "messages": [{"role": "user", "content": "hi"}]});
        for (key, value) in change.as_object().unwrap() {
            body[key] = value.clone();
        }
        body
    }

    fn part(part: Value) -> Value {
        chat(json!({"messages": [{"role": "user", "content": [part]}]}))
    }

    #[test]
    fn what_openai_clients_send_passes_unchanged() {
        let schema = json!({"type": "object", "properties": {"$ref": {"type": "string"},
            "a": {"$ref": "#/$defs/a"}}, "$defs": {"a": {"type": "string"}}});
        for body in [
            chat(
                json!({"stream": true, "stream_options": {"include_usage": true},
                "temperature": 0.2, "top_k": 40, "stop": ["a", "b"], "n": 1,
                "logit_bias": {"5": -100}, "reasoning_effort": "low",
                "chat_template_kwargs": {"enable_thinking": false},
                "tools": [{"type": "function", "function": {"name": "f",
                    "description": "d", "parameters": schema, "strict": true}}],
                "tool_choice": {"type": "function", "function": {"name": "f"}},
                "response_format": {"type": "json_schema",
                    "json_schema": {"name": "a", "strict": true, "schema": schema}}}),
            ),
            chat(json!({"messages": [
                {"role": "system", "content": "s"},
                {"role": "assistant", "content": "", "tool_calls": [{"id": "1",
                    "type": "function", "function": {"name": "f", "arguments": "{}"}}]},
                {"role": "tool", "tool_call_id": "1", "content": [{"type": "text", "text": "r"}]}]})),
            part(json!({"type": "image_url",
                "image_url": {"url": "data:image/png;base64,AAAA", "detail": "low"}})),
            part(json!({"type": "input_audio", "input_audio": {"data": "AAAA", "format": "wav"}})),
            // An earlier answer of a cloud model, sent back.
            chat(json!({"messages": [{"role": "assistant", "content": "a",
                "extra_content": {"anthropic": {"thinking_blocks": [
                    {"type": "thinking", "thinking": "hm", "signature": "s", "index": 0},
                    {"type": "redacted_thinking", "data": "d"}]}},
                "images": [{"type": "image_url", "index": 0,
                    "image_url": {"url": "data:image/png;base64,AAAA"},
                    "extra_content": {"google": {"thought_signature": "s"}}}],
                "tool_calls": [{"id": "1", "type": "function",
                    "function": {"name": "f", "arguments": "{}"},
                    "extra_content": {"google": {"thought_signature": "s"}}}]}]})),
        ] {
            let mut checked = body.clone();
            check(BodyRules::Chat, Sender::Network, &mut checked).unwrap();
            assert_eq!(checked, body);
        }
        for (rules, body) in [
            (
                BodyRules::Completion,
                json!({"model": "m", "prompt": "hi", "echo": false}),
            ),
            (
                BodyRules::Completion,
                json!({"model": "m", "prompt": [1, 2]}),
            ),
            (
                BodyRules::Completion,
                json!({"model": "m", "prompt": ["a"]}),
            ),
            (
                BodyRules::Embedding,
                json!({"model": "m", "input": ["a", "b"], "dimensions": 8}),
            ),
            (
                BodyRules::Embedding,
                json!({"model": "m", "input": [[1, 2], [3]]}),
            ),
            (
                BodyRules::Rerank,
                json!({"model": "m", "query": "q", "documents": ["a", {"text": "b"}], "top_n": 1}),
            ),
            (
                BodyRules::Image,
                json!({"model": "m", "prompt": "p", "width": 64, "height": 64}),
            ),
            (BodyRules::Speech, json!({"model": "m", "input": "hi"})),
        ] {
            check(rules, Sender::Network, &mut body.clone()).unwrap();
        }
    }

    #[test]
    fn fields_that_hold_nothing_are_not_sent_on() {
        let mut body = chat(json!({"messages": [{"role": "assistant", "content": "hi",
            "annotations": [], "audio": null, "function_call": null, "refusal": null}],
            "kv_transfer_params": null}));
        check(BodyRules::Chat, Sender::Network, &mut body).unwrap();
        assert_eq!(
            body,
            chat(json!({"messages": [{"role": "assistant", "content": "hi"}]}))
        );
    }

    #[test]
    fn other_forms_that_clients_use_pass() {
        let change = json!({"response_format": {"type": "json_object", "schema": {"type": "object"}},
            "logit_bias": [[5, -100], ["a", false]],
            "messages": [{"role": "assistant", "content": null, "reasoning": "a"},
                {"role": "assistant", "content": []}]});
        let mut body = chat(change.clone());
        check(BodyRules::Chat, Sender::Network, &mut body).unwrap();
        assert_eq!(body, chat(change));
        // The rest are what more a connector's callers may send.
        let more = json!({"thinking": {"type": "disabled"}, "options": {"stop": ["a"]}});
        let mut body = chat(more.clone());
        check(BodyRules::Chat, Sender::Connector, &mut body).unwrap();
        assert_eq!(body, chat(more));
    }

    #[test]
    fn what_a_listed_field_holds_is_checked_for_everybody() {
        for change in [
            json!({"n": 2}),
            json!({"logit_bias": {"a": {"b": 1}}}),
            json!({"logit_bias": [1]}),
            json!({"response_format": {"type": "json_object", "schema": {"$ref": "other.json"}}}),
        ] {
            for from in [Sender::Network, Sender::Connector] {
                let mut body = chat(change.clone());
                assert!(check(BodyRules::Chat, from, &mut body).is_err(), "{change}");
            }
        }
    }

    #[test]
    fn a_connectors_callers_have_fields_that_are_not_listed_left_out() {
        for (rules, body) in [
            (BodyRules::Chat, chat(json!({}))),
            (BodyRules::Completion, json!({"model": "m", "prompt": "a"})),
            (BodyRules::Embedding, json!({"model": "m", "input": "a"})),
            (BodyRules::Rerank, json!({"query": "a", "documents": ["b"]})),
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
            check(rules, Sender::Connector, &mut more).unwrap();
            assert_eq!(more, body);
        }
        let mut best = chat(json!({"best_of": 4}));
        check(BodyRules::Chat, Sender::Connector, &mut best).unwrap();
        assert_eq!(best, chat(json!({})));
    }

    #[test]
    fn the_size_of_an_image_is_left_to_the_route_and_means_nothing_elsewhere() {
        for sender in [Sender::Network, Sender::Connector] {
            let image = |size: Value| json!({"model": "m", "prompt": "a", "size": size});
            for size in ["512x768", "auto", "", "big"] {
                let mut body = image(json!(size));
                check(BodyRules::Image, sender, &mut body).unwrap();
                assert_eq!(body, image(json!(size)));
            }
            for wrong in [json!("1".repeat(33)), json!(512), json!([512, 768])] {
                let reason = check(BodyRules::Image, sender, &mut image(wrong)).unwrap_err();
                assert!(
                    reason.contains("size\" must be text of at most 32"),
                    "{reason}"
                );
            }
        }
        let speech = json!({"model": "m", "input": "a"});
        let mut sized = speech.clone();
        sized["size"] = json!("512x768");
        check(BodyRules::Speech, Sender::Network, &mut sized.clone()).unwrap_err();
        check(BodyRules::Speech, Sender::Connector, &mut sized).unwrap();
        assert_eq!(sized, speech);
    }

    #[test]
    fn a_wish_that_would_be_left_out_is_refused_by_name() {
        for (rules, name, value, instead) in [
            (
                BodyRules::Image,
                "negative_prompt",
                json!("rain"),
                "leave it out",
            ),
            (BodyRules::Image, "steps", json!(30), "leave it out"),
            (BodyRules::Image, "quality", json!("high"), "leave it out"),
            (
                BodyRules::Speech,
                "instructions",
                json!("slow"),
                "leave it out",
            ),
            (
                BodyRules::Chat,
                "json_schema",
                json!({"type": "object"}),
                "\"response_format\"",
            ),
            (
                BodyRules::Chat,
                "format",
                json!("json"),
                "\"response_format\"",
            ),
            (BodyRules::Chat, "guided_grammar", json!("a"), "\"grammar\""),
        ] {
            let with = |value: Value| json!({"model": "m", name: value});
            let reason = check(rules, Sender::Connector, &mut with(value)).unwrap_err();
            assert!(
                reason.contains(&format!("the field \"{name}\" is not accepted")),
                "{reason}"
            );
            assert!(reason.contains(instead), "{reason}");
            // Nothing is wished for here.
            for value in [json!(null), json!(""), json!("auto"), json!({})] {
                let mut body = with(value);
                check(rules, Sender::Connector, &mut body).unwrap();
                assert_eq!(body, json!({"model": "m"}));
            }
        }
        // A grammar is passed on.
        let mut body = chat(json!({"grammar": "root ::= \"a\""}));
        let sent = body.clone();
        let rules = BodyRules::Chat;
        check(rules, Sender::Connector, &mut body).unwrap();
        assert_eq!(body, sent);
    }

    #[test]
    fn numbers_by_which_an_engine_makes_room_are_held_to_the_context() {
        let bounded = |body: Value, context| {
            let mut body = body;
            bound_numbers(body.as_object_mut().unwrap(), context).map(|()| body)
        };
        for name in ["repeat_last_n", "dry_penalty_last_n"] {
            for (asked, context, given) in [
                (json!(0), Some(4096), json!(0)),
                (json!(4096), Some(4096), json!(4096)),
                (json!(2_000_000_000), Some(4096), json!(4096)),
                (json!(u64::MAX), Some(4096), json!(4096)),
                (json!(2_000_000_000), None, json!(MOST_TOKENS_BACK)),
                (json!(2_000_000_000), Some(0), json!(MOST_TOKENS_BACK)),
            ] {
                let body = bounded(json!({name: asked, "options": {name: asked}}), context);
                assert_eq!(
                    body.unwrap(),
                    json!({name: given, "options": {name: given}})
                );
            }
            // The whole context, which only Ollama's options have a number for.
            let whole = json!({name: -1, "options": {name: -1}});
            assert_eq!(
                bounded(whole.clone(), Some(4096)).unwrap(),
                json!({name: 4096, "options": {name: -1}})
            );
            for unknown in [None, Some(0)] {
                assert_eq!(
                    bounded(whole.clone(), unknown).unwrap(),
                    json!({"options": {name: -1}})
                );
            }
            for wrong in [json!(-2), json!(1e12), json!("64"), json!(true)] {
                for body in [json!({name: wrong}), json!({"options": {name: wrong}})] {
                    let reason = bounded(body, Some(4096)).unwrap_err();
                    assert!(reason.contains(name), "{reason}");
                }
            }
        }
        for name in ["logprobs", "top_logprobs"] {
            for fits in [json!(true), json!(false), json!(0), json!(20)] {
                assert!(bounded(json!({name: fits}), None).is_ok());
            }
            for wrong in [json!(21), json!(-1), json!("5")] {
                assert!(bounded(json!({name: wrong}), None).is_err());
            }
        }
    }

    #[test]
    fn only_options_for_an_answer_are_passed_on_and_lists_of_names_are_short() {
        let rules = BodyRules::Chat;
        let kept = json!({"temperature": 0.5, "repeat_last_n": 64, "stop": ["a"]});
        let mut options = kept.clone();
        for (name, value) in [
            ("num_ctx", json!(1 << 30)),
            ("num_batch", json!(1 << 30)),
            ("num_gpu", json!(99)),
            ("num_thread", json!(999)),
            ("use_mmap", json!(false)),
        ] {
            options[name] = value;
        }
        let mut body = chat(json!({"options": options, "keep_alive": -1}));
        check(rules, Sender::Connector, &mut body).unwrap();
        assert_eq!(body, chat(json!({"options": kept})));

        for name in ["samplers", "dry_sequence_breakers"] {
            for short in [json!("edkypmxt"), json!(vec!["top_k"; 32])] {
                let mut body = chat(json!({name: short}));
                check(rules, Sender::Connector, &mut body).unwrap();
                assert_eq!(body[name], short);
            }
            for long in [json!("e".repeat(33)), json!(vec!["top_k"; 33])] {
                let reason =
                    check(rules, Sender::Connector, &mut chat(json!({name: long}))).unwrap_err();
                assert!(reason.contains("at most 32"), "{reason}");
            }
        }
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
            for body in [json!({"input": "a"}), chat(json!({}))] {
                let mut body = body;
                body[name] = value.clone();
                let rules = match body.get("input") {
                    Some(_) => BodyRules::Speech,
                    None => BodyRules::Chat,
                };
                let reason = check(rules, Sender::Connector, &mut body).unwrap_err();
                assert_eq!(reason, format!("the field \"{name}\" is not accepted"));
            }
        }
    }

    #[test]
    fn a_field_that_is_not_listed_is_refused_by_name() {
        for field in [
            "kv_transfer_params",
            "bootstrap_host",
            "lora_path",
            "lora",
            "grammar",
            "chat_template",
            "json_schema",
            "guided_json",
            "structured_outputs",
            "mm_processor_kwargs",
            "media_io_kwargs",
            "documents",
            "add_generation_prompt",
            "continue_final_message",
            "vllm_xargs",
            "session_params",
            "slot_id",
            "id_slot",
            "cache_prompt",
            "web_search_options",
            "mcp_servers",
            "Model",
            "messages ",
        ] {
            let reason = check(
                BodyRules::Chat,
                Sender::Network,
                &mut chat(json!({field: "x"})),
            )
            .unwrap_err();
            assert!(reason.contains(field), "{reason}");
        }
        let long = "x".repeat(5000);
        let reason = check(
            BodyRules::Chat,
            Sender::Network,
            &mut chat(json!({long: 1})),
        )
        .unwrap_err();
        assert!(reason.len() < 200, "{reason}");
    }

    #[test]
    fn media_must_be_inside_the_request() {
        for url in [
            "http://127.0.0.1:1/a.png",
            "https://example.org/a.png",
            "HTTP://127.0.0.1/a.png",
            "file:///etc/passwd",
            "FILE:///etc/passwd",
            "/etc/passwd",
            "ftp://a/b",
            " data:image/png;base64,AAAA",
            "data:image/svg+xml;base64,AAAA",
            "data:image/png;base64,http://127.0.0.1/",
            "data:image/png,AAAA",
            "data:text/html;base64,AAAA",
            "data:image/png;base64,",
            "",
        ] {
            for image in [json!(url), json!({"url": url})] {
                let mut body = part(json!({"type": "image_url", "image_url": image}));
                let reason = check(BodyRules::Chat, Sender::Network, &mut body).unwrap_err();
                assert!(reason.contains("inside the request"), "{url}: {reason}");
            }
        }
        for data in ["file:///a", "http://127.0.0.1/a.wav", "/etc/passwd", ""] {
            let mut body = part(json!({"type": "input_audio",
                "input_audio": {"data": data, "format": "wav"}}));
            assert!(
                check(BodyRules::Chat, Sender::Network, &mut body).is_err(),
                "{data}"
            );
        }
        for (part_of, named) in [
            (
                json!({"type": "input_audio", "input_audio": {"url": "http://a", "data": "AAAA"}}),
                "url",
            ),
            (
                json!({"type": "video_url", "video_url": {"url": "data:video/mp4;base64,AAAA"}}),
                "video_url",
            ),
            (
                json!({"type": "audio_url", "audio_url": {"url": "x"}}),
                "audio_url",
            ),
            (json!({"type": "file", "file": {"file_id": "x"}}), "file"),
            (
                json!({"type": "image_embeds", "image_embeds": "x"}),
                "image_embeds",
            ),
            (json!({"image_url": "http://a"}), "type"),
            (
                json!({"type": "text", "text": "a", "image_url": "http://a"}),
                "image_url",
            ),
            (
                json!({"type": "image_url", "image_url": "data:image/png;base64,AAAA", "uuid": "x"}),
                "uuid",
            ),
            (
                json!({"type": "text", "text": {"image_url": "http://a"}}),
                "text",
            ),
        ] {
            let reason = check(BodyRules::Chat, Sender::Network, &mut part(part_of)).unwrap_err();
            assert!(reason.contains(named), "{reason}");
        }
    }

    #[test]
    fn nothing_is_run_or_read_for_the_caller_elsewhere() {
        let function = |parameters: Value| {
            json!({"tools": [{"type": "function",
                "function": {"name": "f", "parameters": parameters}}]})
        };
        for change in [
            json!({"tools": [{"type": "mcp", "server_url": "http://127.0.0.1"}]}),
            json!({"tools": [{"type": "web_search"}]}),
            json!({"tool_choice": {"type": "mcp"}}),
            function(json!({"$ref": "http://127.0.0.1/schema"})),
            function(json!({"anyOf": [{"a": {"$ref": "file:///etc/passwd"}}]})),
            json!({"response_format": {"type": "structural_tag"}}),
            json!({"response_format": {"type": "json_schema",
                "json_schema": {"name": "a", "schema": {"$ref": "other.json"}}}}),
            json!({"chat_template_kwargs": {"chat_template": "x"}}),
            json!({"chat_template_kwargs": {"tokenize": false}}),
            json!({"stream_options": {"a": {"b": 1}}}),
            json!({"model": ["writer"]}),
            json!({"messages": [{"role": "user", "content": {"image_url": "x"}}]}),
            json!({"messages": [{"role": "user", "content": "a", "tool_calls": [
                {"function": {"name": "f", "url": "x"}}]}]}),
            json!({"messages": [{"role": "assistant", "content": "a", "images": [
                {"type": "image_url", "image_url": {"url": "http://127.0.0.1/a.png"}}]}]}),
            json!({"messages": [{"role": "assistant", "content": "a", "images": "a.png"}]}),
            json!({"messages": [{"role": "assistant", "content": "a",
                "extra_content": {"google": {"file_uri": "x"}}}]}),
            json!({"messages": [{"role": "assistant", "content": "a",
                "extra_content": {"anthropic": {"thinking_blocks": [{"type": {"a": 1}}]}}}]}),
            json!({"messages": "hi"}),
            json!({"n": 2}),
        ] {
            let mut body = chat(change.clone());
            assert!(
                check(BodyRules::Chat, Sender::Network, &mut body).is_err(),
                "{change}"
            );
        }
        for (rules, body) in [
            (
                BodyRules::Completion,
                json!({"prompt": {"prompt_string": "a", "multimodal_data": ["x"]}}),
            ),
            (BodyRules::Completion, json!({"prompt": ["a", "b"]})),
            (BodyRules::Completion, json!({"prompt": "a", "best_of": 3})),
            (
                BodyRules::Embedding,
                json!({"input": [{"image_url": "http://a"}]}),
            ),
            (
                BodyRules::Embedding,
                json!({"messages": []  , "input": {"a": 1}}),
            ),
            (
                BodyRules::Rerank,
                json!({"documents": [{"text": "a", "image": "file:///a"}]}),
            ),
            (BodyRules::Image, json!({"image": "file:///a"})),
            (BodyRules::Speech, json!({"ref_audio": "http://a"})),
            (BodyRules::Chat, json!(["a"])),
        ] {
            assert!(
                check(rules, Sender::Network, &mut body.clone()).is_err(),
                "{body}"
            );
        }
    }
}
