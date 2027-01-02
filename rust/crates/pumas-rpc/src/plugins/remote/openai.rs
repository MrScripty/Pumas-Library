//! The OpenAI-compatible family: requests and answers pass through in their
//! own form. A provider differs only in what its manifest says.

use super::{
    asks_for_cache, chooses_other_model, count, given, is_standard_tier, served_tier, text_bytes,
    Adapter, Answer, Asked, Call, Events, Most, Unusable, Usage, ADDED_INSTRUCTIONS,
};
use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{RemoteModality, RemoteProviderManifest};
use pumas_library::remote_providers::catalog::RemoteModel;
use pumas_library::remote_providers::cost::{CacheWrites, Used};
use pumas_library::usage::Nanos;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;

pub(super) struct OpenAiCompatible;

/// Fields of every endpoint that cost nothing by themselves, or whose cost
/// is counted below.
const COMMON: &[&str] = &["model", "user", "metadata", "safety_identifier"];
const TEXT: &[&str] = &[
    "stream",
    "stream_options",
    "max_tokens",
    "n",
    "temperature",
    "top_p",
    "stop",
    "seed",
    "presence_penalty",
    "frequency_penalty",
    "logit_bias",
    "logprobs",
];
const CHAT: &[&str] = &[
    "messages",
    "max_completion_tokens",
    "top_logprobs",
    "response_format",
    "tools",
    "tool_choice",
    "parallel_tool_calls",
    "functions",
    "function_call",
    "reasoning_effort",
    "verbosity",
    "service_tier",
    "store",
    "prompt_cache_key",
    "prompt_cache_retention",
    "modalities",
];
const COMPLETION: &[&str] = &["prompt", "suffix", "echo", "best_of"];
const EMBEDDING: &[&str] = &["input", "dimensions", "encoding_format"];
const IMAGE: &[&str] = &[
    "prompt",
    "n",
    "size",
    "quality",
    "style",
    "background",
    "moderation",
    "output_format",
    "output_compression",
    "response_format",
];

fn known_fields(endpoint: GatewayEndpointKey) -> [&'static [&'static str]; 3] {
    match endpoint {
        GatewayEndpointKey::Chat => [COMMON, TEXT, CHAT],
        GatewayEndpointKey::Completion => [COMMON, TEXT, COMPLETION],
        GatewayEndpointKey::Embedding => [COMMON, EMBEDDING, &[]],
        GatewayEndpointKey::ImageGeneration => [COMMON, IMAGE, &[]],
        _ => [COMMON, &[], &[]],
    }
}

/// The names of the family's fields for a text. Clients also send those of a
/// completion with a chat.
pub(crate) fn text_fields() -> impl Iterator<Item = &'static str> {
    [COMMON, TEXT, CHAT, COMPLETION]
        .into_iter()
        .flatten()
        .copied()
}

impl Adapter for OpenAiCompatible {
    fn serves(&self, manifest: &RemoteProviderManifest, endpoint: GatewayEndpointKey) -> bool {
        manifest.adapter.endpoints.contains_key(&endpoint)
            && matches!(
                endpoint,
                GatewayEndpointKey::Chat
                    | GatewayEndpointKey::Completion
                    | GatewayEndpointKey::Embedding
                    | GatewayEndpointKey::ImageGeneration
            )
    }

    /// Some providers keep a prompt by themselves and charge for it.
    fn unasked_cache_writes(&self) -> CacheWrites {
        CacheWrites::Short
    }

    fn call(&self, asked: Asked<'_>) -> Result<Call, String> {
        let Asked {
            manifest,
            model,
            endpoint,
            mut body,
            is_owner,
        } = asked;
        let path = manifest
            .adapter
            .endpoints
            .get(&endpoint)
            .ok_or("the provider has no such endpoint")?;
        chooses_other_model(&body)?;
        let rules = manifest.pipeline.request.get(&endpoint);
        // Only what the caller sends: the manifest's own fields cost nothing.
        let known = known_fields(endpoint);
        let unknown = body.iter().find(|(name, value)| {
            !value.is_null()
                && !known.iter().any(|known| known.contains(&name.as_str()))
                && !rules.is_some_and(|rules| rules.fields.contains(*name))
        });
        let unknown = unknown.map(|(name, _)| name.clone());
        for (name, value) in rules.iter().flat_map(|rules| &rules.defaults) {
            if given(&body, name).is_none() {
                body.insert(name.clone(), value.clone());
            }
        }
        for (from, to) in rules.iter().flat_map(|rules| &rules.rename) {
            // With both given, the provider says what is wrong.
            if given(&body, to).is_none() {
                if let Some(value) = body.remove(from) {
                    body.insert(to.clone(), value);
                }
            }
        }
        let mut most = Most {
            answers: 1,
            cache_writes: if asks_for_cache(&Value::Object(body.clone())) {
                CacheWrites::Asked
            } else {
                self.unasked_cache_writes()
            },
            ..Most::default()
        };
        if let Some(name) = unknown {
            if !is_owner {
                return Err(format!(
                    "Pumas does not know what {name:?} asks the provider for, so only its owner \
                     may send it"
                ));
            }
            most.may_cost_more(format!("Pumas does not know what {name:?} costs"));
        }
        let n = count(&body, "n")?.unwrap_or(1);
        match endpoint {
            GatewayEndpointKey::Chat => {
                most.answers = n;
                chat(&body, &mut most)?;
            }
            GatewayEndpointKey::Completion => {
                let best_of = count(&body, "best_of")?.unwrap_or(1);
                most.prompts = prompts(&body, "prompt")?;
                most.answers = n
                    .max(best_of)
                    .checked_mul(most.prompts)
                    .ok_or("it asks for too many answers to count")?;
                most.output_tokens = count(&body, "max_tokens")?;
            }
            GatewayEndpointKey::Embedding => {
                most.no_output = true;
                most.prompts = prompts(&body, "input")?;
                embedding_media(&body, &mut most);
            }
            _ => {
                most.images = n;
                if !given(&body, "prompt").is_some_and(Value::is_string) {
                    return Err("the request needs a \"prompt\" text".into());
                }
            }
        }
        if !most.no_output && most.images == 0 && most.output_tokens.is_none() {
            let name = rules.and_then(|rules| rules.rename.get("max_tokens"));
            limit_output(
                &mut body,
                name.map_or("max_tokens", String::as_str),
                model,
                &mut most,
            );
        }
        if given(&body, "stream").is_some_and(|stream| stream != &json!(false)) {
            if !matches!(
                endpoint,
                GatewayEndpointKey::Chat | GatewayEndpointKey::Completion
            ) {
                return Err("\"stream\" is not available for this operation".into());
            }
            let options = body.entry("stream_options").or_insert_with(|| json!({}));
            if options.is_null() {
                *options = json!({});
            }
            options
                .as_object_mut()
                .ok_or("stream_options must be an object")?
                .insert("include_usage".into(), json!(true));
        }
        body.insert("model".into(), json!(model.provider_model_id));
        Ok(Call {
            path: path.clone(),
            body,
            most,
        })
    }

    fn answer(
        &self,
        manifest: &RemoteProviderManifest,
        endpoint: GatewayEndpointKey,
        mut answer: Map<String, Value>,
    ) -> Result<Answer, Unusable> {
        if let Some(error) = answer.get("error").filter(|error| !error.is_null()) {
            return Err(Unusable::Error(error.clone()));
        }
        if let Some(error) = answer.get("choices").and_then(failed_choice) {
            return Err(Unusable::Error(error));
        }
        let list = |name: &str| answer.get(name).and_then(Value::as_array);
        let items = match endpoint {
            GatewayEndpointKey::Embedding | GatewayEndpointKey::ImageGeneration => list("data"),
            _ => list("choices"),
        };
        let Some(items) = items.filter(|items| !items.is_empty()) else {
            return Err(Unusable::Invalid("it holds no result"));
        };
        let images = match endpoint {
            GatewayEndpointKey::ImageGeneration => items.len() as u64,
            _ => items.iter().map(pictures).sum(),
        };
        let wrote = items.iter().any(wrote);
        let cites = items.iter().any(cites_pages);
        let usage = answer
            .get("usage")
            .and_then(|usage| read_usage(manifest, usage, answer.get("service_tier")))
            .filter(|usage| endpoint_agrees(endpoint, usage, wrote))
            .map(|mut usage| {
                if endpoint == GatewayEndpointKey::ImageGeneration {
                    usage.used.images = images;
                }
                if cites {
                    searched(&mut usage);
                }
                usage
            });
        answer.insert("model".into(), json!(""));
        Ok(Answer {
            usage,
            images,
            body: answer,
        })
    }

    fn events(
        &self,
        manifest: &RemoteProviderManifest,
        _endpoint: GatewayEndpointKey,
        answers: u64,
        with_usage: bool,
    ) -> Box<dyn Events> {
        Box::new(Stream {
            manifest: manifest.clone(),
            answers,
            with_usage,
            begun: BTreeSet::new(),
            finished: BTreeSet::new(),
            wrote: false,
            cites: false,
            images: 0,
            usage: None,
            tier: None,
            done: false,
        })
    }
}

/// A provider that passes requests on to several hosts states the output
/// limit of one of them. With no limit of the caller's, that one is sent
/// where the prompt should leave room for it: a provider refuses a request
/// that does not fit, and charges nothing. Otherwise no host can write more
/// than fits the model's context.
fn limit_output(body: &mut Map<String, Value>, name: &str, model: &RemoteModel, most: &mut Most) {
    let window = model.context_length;
    let fits = |limit: &u64| {
        let whole = limit.checked_add(likely_tokens(body, most.input_images));
        window.is_none_or(|window| whole.is_some_and(|whole| whole <= window))
    };
    match model.max_output_tokens.filter(fits) {
        Some(limit) => {
            body.insert(name.to_owned(), json!(limit));
            most.output_tokens = Some(limit);
        }
        None => most.output_tokens = window.max(model.max_output_tokens),
    }
}

/// About how many tokens a prompt has, rather too many. Nothing is reserved by
/// this.
pub(crate) fn likely_tokens(body: &Map<String, Value>, images: u64) -> u64 {
    /// More than the providers' documents give for a photo.
    const IMAGE: u64 = 6_000;
    fn image_bytes(value: &Value) -> u64 {
        match value {
            Value::String(text) if text.starts_with("data:image/") => text.len() as u64,
            Value::Array(items) => items.iter().map(image_bytes).sum(),
            Value::Object(fields) => fields.values().map(image_bytes).sum(),
            _ => 0,
        }
    }
    let text = text_bytes(body).saturating_sub(body.values().map(image_bytes).sum());
    // Texts have three to four bytes for each token.
    (text / 2).saturating_add(images.saturating_mul(IMAGE))
}

/// The error a choice has in place of the rest of its answer.
fn failed_choice(choices: &Value) -> Option<Value> {
    choices.as_array()?.iter().find_map(|choice| {
        let error = choice.get("error").filter(|error| !error.is_null());
        let failed = error.is_some() || choice.get("finish_reason") == Some(&json!("error"));
        failed.then(|| error.cloned().unwrap_or_default())
    })
}

/// Reads what bears on the cost of a chat.
fn chat(body: &Map<String, Value>, most: &mut Most) -> Result<(), String> {
    let limits = [
        count(body, "max_tokens")?,
        count(body, "max_completion_tokens")?,
    ];
    most.output_tokens = limits.into_iter().flatten().max();
    let messages = given(body, "messages")
        .and_then(Value::as_array)
        .ok_or("the request needs a list of \"messages\"")?;
    for part in messages
        .iter()
        .filter_map(|message| message.get("content")?.as_array())
        .flatten()
    {
        match part.get("type").and_then(Value::as_str) {
            Some("text" | "refusal") => {}
            Some("image_url") => most.holds(RemoteModality::Image),
            Some("input_audio") => most.holds(RemoteModality::Audio),
            Some("video_url" | "input_video") => most.holds(RemoteModality::Video),
            kind => most.cannot_count(format!(
                "Pumas cannot tell what a message part of type {:?} costs",
                kind.unwrap_or("none")
            )),
        }
    }
    // Images an earlier answer made.
    for message in messages {
        let images = message.get("images").and_then(Value::as_array);
        for _ in images.into_iter().flatten() {
            most.holds(RemoteModality::Image);
        }
    }
    if (messages.iter()).any(|message| message.get("audio").is_some_and(|audio| !audio.is_null())) {
        most.cannot_count("Pumas cannot tell how long an earlier spoken answer is".into());
    }
    if ["tools", "functions", "response_format"]
        .iter()
        .any(|name| given(body, name).is_some())
    {
        most.adds_tokens = ADDED_INSTRUCTIONS;
    }
    let tools = given(body, "tools").and_then(Value::as_array);
    for tool in tools.into_iter().flatten() {
        let kind = tool.get("type").and_then(Value::as_str);
        if !matches!(kind, Some("function" | "custom")) {
            most.may_cost_more(format!(
                "Pumas cannot tell what the provider's own tool {:?} costs",
                kind.unwrap_or("none")
            ));
        }
    }
    if given(body, "modalities").is_some_and(|kinds| kinds != &json!(["text"])) {
        most.cannot_count("Pumas cannot tell what an answer that is not text costs".into());
    }
    most.tier = given(body, "service_tier")
        .map(|tier| tier.as_str().ok_or("service_tier must be a text"))
        .transpose()?
        .filter(|tier| !is_standard_tier(tier))
        .map(str::to_owned);
    Ok(())
}

impl Most {
    fn holds(&mut self, kind: RemoteModality) {
        if kind == RemoteModality::Image {
            self.input_images += 1;
        }
        self.media.insert(kind);
        self.adds_input = Some("images, audio or video in a prompt");
    }
}

/// How many prompts a field holds: each has its own length and answers.
fn prompts(body: &Map<String, Value>, name: &str) -> Result<u64, String> {
    match given(body, name) {
        // One prompt as tokens, or a list of prompts.
        Some(Value::Array(items)) if !items.iter().all(Value::is_u64) => Ok(items.len() as u64),
        Some(_) => Ok(1),
        None => Err(format!("the request needs {name:?}")),
    }
}

fn embedding_media(body: &Map<String, Value>, most: &mut Most) {
    let is_text = |item: &Value| item.is_string() || item.is_u64() || item.is_array();
    let only_text = match &body["input"] {
        Value::Array(items) => items.iter().all(is_text),
        input => is_text(input),
    };
    if !only_text {
        most.cannot_count("Pumas cannot tell what an input that is not text costs".into());
    }
}

/// Whether a choice, or a chunk's, holds output that had to be made.
fn wrote(choice: &Value) -> bool {
    let holds = |value: &Value| match value {
        Value::Null | Value::Bool(_) | Value::Number(_) => false,
        Value::String(text) => !text.is_empty(),
        Value::Array(items) => !items.is_empty(),
        Value::Object(fields) => !fields.is_empty(),
    };
    let message = choice.get("message").or_else(|| choice.get("delta"));
    choice.get("text").is_some_and(holds)
        || message.and_then(Value::as_object).is_some_and(|message| {
            message
                .iter()
                .any(|(name, value)| name != "role" && holds(value))
        })
}

/// Whether a choice, or a chunk's, cites web pages: the provider searched.
fn cites_pages(choice: &Value) -> bool {
    let message = choice.get("message").or_else(|| choice.get("delta"));
    message
        .and_then(|message| message.get("annotations")?.as_array())
        .is_some_and(|notes| notes.iter().any(|note| note["type"] == "url_citation"))
}

/// A search has a price of its own, which the tokens leave out.
fn searched(usage: &mut Usage) {
    let why = || "the provider searched the web".to_owned();
    usage.used.uncounted.get_or_insert_with(why);
}

/// How many images a choice, or a chunk's, holds.
fn pictures(choice: &Value) -> u64 {
    let message = choice.get("message").or_else(|| choice.get("delta"));
    message
        .and_then(|message| message.get("images")?.as_array())
        .map_or(0, |images| images.len() as u64)
}

/// Figures that cannot be right are not used.
fn endpoint_agrees(endpoint: GatewayEndpointKey, usage: &Usage, wrote: bool) -> bool {
    match endpoint {
        GatewayEndpointKey::Chat | GatewayEndpointKey::Completion => agrees(usage, wrote),
        _ => usage.used.input_tokens > 0,
    }
}

/// Whether the figures can be those of a text answer.
fn agrees(usage: &Usage, wrote: bool) -> bool {
    usage.used.input_tokens > 0 && (usage.used.output_tokens > 0 || !wrote)
}

/// `None` when there are no figures, or one of them is no count.
fn read_usage(
    manifest: &RemoteProviderManifest,
    usage: &Value,
    tier: Option<&Value>,
) -> Option<Usage> {
    let figure = |pointers: [&str; 2]| -> Result<Option<u64>, ()> {
        let found = pointers.iter().find_map(|pointer| usage.pointer(pointer));
        match found {
            None | Some(Value::Null) => Ok(None),
            Some(value) => value.as_u64().map(Some).ok_or(()),
        }
    };
    let detail = |name: &str| {
        figure([
            &format!("/prompt_tokens_details/{name}"),
            &format!("/input_tokens_details/{name}"),
        ])
    };
    let output_tokens = figure(["/completion_tokens", "/output_tokens"]).ok()?;
    let mut used = Used {
        input_tokens: figure(["/prompt_tokens", "/input_tokens"]).ok()??,
        cached_input_tokens: detail("cached_tokens").ok()?.unwrap_or(0),
        cache_write_tokens: detail("cache_write_tokens").ok()?.unwrap_or(0),
        output_tokens: output_tokens.unwrap_or(0),
        reasoning_tokens: figure([
            "/completion_tokens_details/reasoning_tokens",
            "/output_tokens_details/reasoning_tokens",
        ])
        .ok()?
        .unwrap_or(0),
        tier: served_tier(tier.and_then(Value::as_str)),
        ..Used::default()
    };
    let within = used
        .cached_input_tokens
        .checked_add(used.cache_write_tokens)
        .is_some_and(|cached| cached <= used.input_tokens)
        && used.reasoning_tokens <= used.output_tokens;
    if !within {
        return None;
    }
    // OpenRouter's name for it is the longer one.
    let ran_tools = ["server_tool_use", "server_tool_use_details"]
        .iter()
        .filter_map(|name| usage.get(*name)?.as_object())
        .flat_map(Map::values)
        .any(|uses| !uses.is_null() && uses.as_u64() != Some(0));
    if ran_tools {
        used.uncounted = Some("the provider used tools of its own".into());
    }
    let fields = &manifest.pipeline.usage;
    let amount = |pointer: &str| Nanos::parse(&usage.pointer(pointer)?.as_number()?.to_string());
    let mut cost = fields.cost.as_deref().and_then(amount);
    let own_account = (fields.own_account.as_ref())
        .filter(|own| usage.pointer(&own.flag) == Some(&Value::Bool(true)));
    if let Some(own) = own_account {
        let there = amount(&own.cost).filter(|there| *there != Nanos::ZERO);
        cost = cost
            .zip(there)
            .and_then(|(here, there)| here.checked_add(there));
        if cost.is_none() {
            used.uncounted =
                Some("it ran on the owner's own account, and its cost there is not stated".into());
        }
    }
    Some(Usage {
        used,
        shown: usage.clone(),
        cost,
    })
}

struct Stream {
    manifest: RemoteProviderManifest,
    answers: u64,
    with_usage: bool,
    begun: BTreeSet<u64>,
    /// The choices that have a finish reason.
    finished: BTreeSet<u64>,
    wrote: bool,
    /// An answer cites web pages.
    cites: bool,
    images: u64,
    usage: Option<Usage>,
    tier: Option<Value>,
    done: bool,
}

impl Events for Stream {
    fn read(&mut self, data: &str) -> Result<Vec<Map<String, Value>>, Unusable> {
        if data.trim() == "[DONE]" {
            // Some providers give one answer however many are asked for.
            if self.finished.is_empty() || self.begun != self.finished {
                return Err(Unusable::Invalid("it ended before its answers did"));
            }
            self.done = true;
            return Ok(Vec::new());
        }
        let Ok(Value::Object(mut chunk)) = serde_json::from_str(data) else {
            return Err(Unusable::Invalid("an event is not a JSON object"));
        };
        if let Some(error) = chunk.get("error").filter(|error| !error.is_null()) {
            return Err(Unusable::Error(error.clone()));
        }
        let choices = match chunk.get("choices") {
            None | Some(Value::Null) => &Vec::new(),
            Some(Value::Array(choices)) => choices,
            Some(_) => return Err(Unusable::Invalid("an event's choices are no list")),
        };
        if let Some(error) = chunk.get("choices").and_then(failed_choice) {
            return Err(Unusable::Error(error));
        }
        for (position, choice) in choices.iter().enumerate() {
            self.wrote |= wrote(choice);
            self.cites |= cites_pages(choice);
            self.images = self.images.saturating_add(pictures(choice));
            let index = choice.get("index").and_then(Value::as_u64);
            let index = index.unwrap_or(position as u64);
            self.begun.insert(index);
            if choice
                .get("finish_reason")
                .is_some_and(|reason| !reason.is_null())
            {
                self.finished.insert(index);
            }
        }
        let empty = choices.is_empty();
        if let Some(tier) = chunk.get("service_tier").filter(|tier| !tier.is_null()) {
            self.tier = Some(tier.clone());
        }
        if let Some(usage) = chunk.get("usage").filter(|usage| !usage.is_null()) {
            self.usage = read_usage(&self.manifest, usage, self.tier.as_ref());
            if !self.with_usage && empty {
                return Ok(Vec::new());
            }
        }
        if !self.with_usage {
            chunk.remove("usage");
        }
        Ok(vec![chunk])
    }

    fn ended(&self) -> bool {
        self.done
    }

    fn finished(&self) -> bool {
        self.finished.len() as u64 >= self.answers.max(1)
    }

    fn usage(&self) -> Option<Usage> {
        let mut usage = self.usage.clone()?;
        if self.cites {
            searched(&mut usage);
        }
        agrees(&usage, self.wrote).then_some(usage)
    }

    fn images(&self) -> u64 {
        self.images
    }
}
