//! What a cloud provider's API family needs to answer a request (ADR 0018
//! section 3): one adapter per family, never per provider or model.
//!
//! A request reaches an adapter in the OpenAI form that `/v1` takes. The
//! adapter turns it into the family's own, says what bears on its cost, and
//! turns the answer back. It contacts nobody and knows no key: sending,
//! limits and the record are `handlers::remote_requests`'.

mod openai;

pub(crate) use openai::{chat_fields, likely_tokens};

use pumas_library::plugins::manifest::GatewayEndpointKey;
use pumas_library::plugins::remote_provider::{
    PriceUnit, RemoteFamily, RemoteModality, RemoteProviderManifest,
};
use pumas_library::remote_providers::catalog::RemoteModel;
use pumas_library::remote_providers::cost::{CacheWrites, RequestShape, ServedTier, Used};
use pumas_library::usage::Nanos;
use serde_json::{json, Map, Value};
use std::collections::BTreeSet;
use std::io;

/// A request as the caller made it, for one model.
pub(crate) struct Asked<'a> {
    pub(crate) manifest: &'a RemoteProviderManifest,
    pub(crate) model: &'a RemoteModel,
    pub(crate) endpoint: GatewayEndpointKey,
    pub(crate) body: Map<String, Value>,
    /// The owner may send fields Pumas does not know, at their own cost.
    pub(crate) is_owner: bool,
}

/// The same request in the provider's form.
#[derive(Debug)]
pub(crate) struct Call {
    pub(crate) path: String,
    pub(crate) body: Map<String, Value>,
    pub(crate) most: Most,
}

/// What a provider adds to a prompt for functions or an answer's schema, in
/// tokens. The most that one documents is under a thousand.
pub(super) const ADDED_INSTRUCTIONS: u64 = 4_096;

/// What a request can use at most, as far as the request says.
#[derive(Debug, Clone, Default)]
pub(crate) struct Most {
    /// Output tokens of one answer. `None`: the model's own limit.
    pub(crate) output_tokens: Option<u64>,
    /// How many answers are asked for.
    pub(crate) answers: u64,
    /// How many prompts or inputs it holds, each as long as the model takes.
    pub(crate) prompts: u64,
    /// Answers have no output tokens (embeddings).
    pub(crate) no_output: bool,
    /// Images to make.
    pub(crate) images: u64,
    pub(crate) input_images: u64,
    /// What the input holds besides text.
    pub(crate) media: BTreeSet<RemoteModality>,
    /// The provider counts input that is not in the request's text, and what.
    pub(crate) adds_input: Option<&'static str>,
    /// Tokens the provider adds to the prompt by itself, at most.
    pub(crate) adds_tokens: u64,
    pub(crate) cache_writes: CacheWrites,
    pub(crate) tier: Option<String>,
    /// Why the cost of what is asked for cannot be bounded, if so.
    pub(crate) uncounted: Option<String>,
    /// Why an answer's figures can leave out part of the cost, if so.
    pub(crate) unmetered: Option<String>,
}

impl Most {
    /// The bounds for `model`, of a request whose body has `bytes`.
    pub(crate) fn shape(&self, model: &RemoteModel, bytes: u64) -> RequestShape {
        let prices = model.pricing.iter().flat_map(|pricing| &pricing.prices);
        let per_image = (prices.clone()).any(|price| price.unit == PriceUnit::OutputImage);
        let window = model.context_length;
        let windows = window.map(|window| window.saturating_mul(self.prompts.max(1)));
        // Every token of a text stands for at least one of its bytes.
        let bytes = bytes.saturating_add(self.adds_tokens);
        let input = match self.adds_input {
            None => Ok(windows.map_or(bytes, |windows| windows.min(bytes))),
            Some(what) => windows.ok_or_else(|| {
                format!("the provider does not state how many tokens {what} can take")
            }),
        };
        let output = if self.no_output || (self.images > 0 && per_image) {
            Ok(0)
        } else {
            self.output_tokens
                .or(model.max_output_tokens)
                .or(window)
                .ok_or_else(|| {
                    if self.images > 0 {
                        "the provider does not state how many tokens an image can take".to_owned()
                    } else {
                        "the provider does not state how long an answer can be. Set max_tokens in \
                         the request"
                            .to_owned()
                    }
                })
                .and_then(|tokens| {
                    tokens
                        .checked_mul(self.answers.max(1))
                        .ok_or_else(|| "it asks for too many answers to count".to_owned())
                })
        };
        let kinds: BTreeSet<RemoteModality> = if self.images > 0 {
            [RemoteModality::Image].into()
        } else {
            // It can make what it says, or else what it has a price for.
            // Images can come unasked. Speech comes only when it is asked for,
            // which has no bound, and at a price of its own.
            let priced = prices
                .filter(|price| price.unit == PriceUnit::OutputToken)
                .filter_map(|price| price.condition.as_ref())
                .flat_map(|condition| condition.modalities.iter().copied());
            let made: Vec<_> = match &model.output_modalities {
                Some(stated) => stated.clone(),
                None => priced
                    .chain([RemoteModality::Text])
                    .chain(per_image.then_some(RemoteModality::Image))
                    .collect(),
            };
            let silent = self.uncounted.is_none() && made.contains(&RemoteModality::Text);
            made.into_iter()
                .filter(|kind| !silent || *kind != RemoteModality::Audio)
                .collect()
        };
        let makes_images = kinds.contains(&RemoteModality::Image);
        // What the model does by itself no request can turn off.
        let unasked = model.charges_unasked.as_ref();
        let mut uncounted = self.uncounted.as_ref().or(unasked).cloned();
        if per_image && makes_images && self.images == 0 && !self.no_output {
            uncounted.get_or_insert_with(|| {
                "each image has a price, and an answer can hold any number of them".to_owned()
            });
        }
        RequestShape {
            input_tokens: input,
            output_tokens: output,
            input_images: self.input_images,
            images: self.images,
            media: self.media.clone(),
            output: kinds,
            cache_writes: self.cache_writes,
            tier: self.tier.clone(),
            uncounted,
            unmetered: self.unmetered.as_ref().or(unasked).cloned(),
        }
    }

    fn cannot_count(&mut self, why: String) {
        self.uncounted.get_or_insert(why);
    }

    /// The provider can do work with a price of its own, which the figures of
    /// an answer do not show.
    fn may_cost_more(&mut self, why: String) {
        self.unmetered.get_or_insert_with(|| why.clone());
        self.cannot_count(why);
    }
}

/// The most a text chat can use whose one answer may be as long as the model
/// allows.
pub(crate) fn longest_chat() -> Most {
    Most {
        answers: 1,
        // Some providers keep a prompt by themselves and charge for it.
        cache_writes: CacheWrites::Short,
        ..Most::default()
    }
}

/// What an answer says was used.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Usage {
    pub(crate) used: Used,
    /// The same as an OpenAI `usage` object.
    pub(crate) shown: Value,
    /// What the provider says the request cost.
    pub(crate) cost: Option<Nanos>,
}

/// A whole answer in OpenAI's form. Its `model` is the caller's to set.
#[derive(Debug)]
pub(crate) struct Answer {
    pub(crate) body: Map<String, Value>,
    /// Absent when the answer has none that can be right.
    pub(crate) usage: Option<Usage>,
    /// Images it holds.
    pub(crate) images: u64,
}

/// Why an answer is not one.
#[derive(Debug, PartialEq)]
pub(crate) enum Unusable {
    /// The provider's `error` object.
    Error(Value),
    /// Not in the family's form, and what is wrong with it.
    Invalid(&'static str),
}

/// Reads the events of one streamed answer.
pub(crate) trait Events: Send {
    /// The chunks one event's data becomes, in OpenAI's form.
    fn read(&mut self, data: &str) -> Result<Vec<Map<String, Value>>, Unusable>;
    /// The answer has ended: the provider said so.
    fn ended(&self) -> bool;
    /// Every answer has its finish reason, so a stream that ends here is
    /// whole.
    fn finished(&self) -> bool;
    /// The last figures reported.
    fn usage(&self) -> Option<Usage>;
    /// How many images the answers hold so far.
    fn images(&self) -> u64;
}

/// An API family.
pub(crate) trait Adapter: Send + Sync {
    /// Whether the provider takes requests for this endpoint.
    fn serves(&self, manifest: &RemoteProviderManifest, endpoint: GatewayEndpointKey) -> bool;
    /// Whether a tool call goes back only with what the provider added to it.
    /// Callers who do not see that cannot use tools.
    fn signs_tool_calls(&self) -> bool {
        false
    }
    /// Whether the provider can keep a prompt that nobody asked it to keep, and
    /// charge for that.
    fn unasked_cache_writes(&self) -> CacheWrites {
        CacheWrites::None
    }
    /// `Err` is why the request cannot be sent, for its caller.
    fn call(&self, asked: Asked<'_>) -> Result<Call, String>;
    fn answer(
        &self,
        manifest: &RemoteProviderManifest,
        endpoint: GatewayEndpointKey,
        answer: Map<String, Value>,
    ) -> Result<Answer, Unusable>;
    /// `answers` is how many were asked for; `with_usage` whether the caller
    /// wants the figures as a chunk of their own.
    fn events(
        &self,
        manifest: &RemoteProviderManifest,
        endpoint: GatewayEndpointKey,
        answers: u64,
        with_usage: bool,
    ) -> Box<dyn Events>;
}

/// The adapter of a provider's family. `None`: this build has none.
pub(crate) fn adapter(manifest: &RemoteProviderManifest) -> Option<&'static dyn Adapter> {
    Some(match manifest.adapter.family {
        RemoteFamily::OpenaiCompatible => &openai::OpenAiCompatible,
        RemoteFamily::AnthropicMessages => &super::anthropic_messages::AnthropicMessages,
        RemoteFamily::Gemini => &super::gemini::Gemini,
        _ => return None,
    })
}

/// The length of a request as sent, which no prompt in it can exceed.
pub(crate) fn text_bytes(body: &Map<String, Value>) -> u64 {
    struct Count(u64);
    impl io::Write for Count {
        fn write(&mut self, bytes: &[u8]) -> io::Result<usize> {
            self.0 += bytes.len() as u64;
            Ok(bytes.len())
        }
        fn flush(&mut self) -> io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    // Writing to a counter cannot fail.
    let _ = serde_json::to_writer(&mut count, body);
    count.0
}

/// What an earlier answer holds besides text and tool calls, for a family
/// that has no place for it: the words of a refusal are text, and a model's
/// reasoning is left out, which every client sends back as it got it.
pub(super) fn refusal_words(message: &Value) -> Result<Option<&str>, String> {
    for name in ["function_call", "audio"] {
        if !message[name].is_null() {
            return Err(format!("this provider does not take a message's {name:?}"));
        }
    }
    Ok(message["refusal"]
        .as_str()
        .filter(|words| !words.is_empty()))
}

/// The names of the standard tier. Any other has prices of its own.
pub(super) fn is_standard_tier(tier: &str) -> bool {
    tier.eq_ignore_ascii_case("default") || tier.eq_ignore_ascii_case("standard")
}

/// The tier an answer states.
pub(super) fn served_tier(stated: Option<&str>) -> ServedTier {
    match stated {
        None => ServedTier::Unstated,
        Some(tier) if is_standard_tier(tier) => ServedTier::Standard,
        Some(tier) => ServedTier::Named(tier.to_ascii_lowercase()),
    }
}

/// A field that is absent or null.
pub(super) fn given<'a>(body: &'a Map<String, Value>, name: &str) -> Option<&'a Value> {
    body.get(name).filter(|value| !value.is_null())
}

/// A field that is a count of at least one.
pub(super) fn count(body: &Map<String, Value>, name: &str) -> Result<Option<u64>, String> {
    given(body, name)
        .map(|value| {
            value
                .as_u64()
                .filter(|count| *count > 0)
                .ok_or_else(|| format!("{name} must be a whole number above zero"))
        })
        .transpose()
}

/// Whether the caller asks for the figures as a chunk of their own.
pub(crate) fn wants_usage(body: &Map<String, Value>) -> bool {
    given(body, "stream_options")
        .and_then(|options| options.get("include_usage")?.as_bool())
        .unwrap_or(false)
}

/// Fields that ask for another model than the one the request names. Access
/// and prices are the named model's, so nobody may send them.
pub(crate) const OTHER_MODELS: &[&str] = &["models", "route", "preset", "fallbacks"];

pub(super) fn chooses_other_model(body: &Map<String, Value>) -> Result<(), String> {
    match OTHER_MODELS.iter().find(|name| given(body, name).is_some()) {
        Some(name) => Err(format!(
            "{name:?} can choose another model than the one the request names. Name the model to \
             use in \"model\""
        )),
        None => Ok(()),
    }
}

/// An empty chunk or answer.
pub(super) fn envelope(id: &str, object: &str, created: i64) -> Map<String, Value> {
    let Value::Object(envelope) = json!({
        "id": id,
        "object": object,
        "created": created,
        "model": "",
        "choices": [],
    }) else {
        return Map::new();
    };
    envelope
}

/// The figures in OpenAI's names.
pub(super) fn shown_usage(used: &Used) -> Value {
    json!({
        "prompt_tokens": used.input_tokens,
        "completion_tokens": used.output_tokens,
        "total_tokens": used.input_tokens.saturating_add(used.output_tokens),
        "prompt_tokens_details": {
            "cached_tokens": used.cached_input_tokens,
            "cache_write_tokens": used.cache_write_tokens,
        },
        "completion_tokens_details": {"reasoning_tokens": used.reasoning_tokens},
    })
}

/// Whether a field asks for nothing: clients often send a parameter at its
/// neutral value. Otherwise one that cannot be honoured is refused.
pub(crate) fn is_neutral(name: &str, value: &Value) -> bool {
    match name {
        "n" | "best_of" => value.as_u64() == Some(1),
        "store" | "logprobs" | "echo" => value.as_bool() == Some(false),
        "frequency_penalty" | "presence_penalty" | "top_logprobs" => value.as_f64() == Some(0.0),
        "logit_bias" | "metadata" => value.as_object().is_some_and(Map::is_empty),
        "modalities" => value.as_array().is_some_and(|kinds| kinds == &["text"]),
        "service_tier" => matches!(value.as_str(), Some("auto" | "default" | "standard")),
        _ => false,
    }
}

/// The base64 data of a `data:` URL with its media type.
pub(super) fn data_url(url: &str) -> Option<(&str, &str)> {
    let (kind, data) = url.strip_prefix("data:")?.split_once(',')?;
    Some((kind.strip_suffix(";base64")?, data))
}

/// Whether `value` holds a `cache_control` anywhere.
pub(super) fn asks_for_cache(value: &Value) -> bool {
    match value {
        Value::Object(fields) => fields.iter().any(|(name, value)| {
            matches!(name.as_str(), "cache_control" | "prompt_cache_retention") && !value.is_null()
                || asks_for_cache(value)
        }),
        Value::Array(items) => items.iter().any(asks_for_cache),
        _ => false,
    }
}

/// `stop` as the list both other families take.
pub(super) fn stop_list(value: &Value) -> Result<Vec<&str>, String> {
    let invalid = || "stop must be a string or a list of strings".to_owned();
    match value {
        Value::String(stop) => Ok(vec![stop]),
        Value::Array(stops) => stops
            .iter()
            .map(|stop| stop.as_str().ok_or_else(invalid))
            .collect(),
        _ => Err(invalid()),
    }
}

#[cfg(test)]
pub(super) mod tests;
