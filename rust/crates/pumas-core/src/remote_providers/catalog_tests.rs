//! The shipped catalog mappings over invented entries with each provider's
//! layout. No name, fact or price here is a real one.

use serde_json::json;

use super::*;
use crate::plugins::manifest::PluginManifest;
use crate::plugins::remote_provider::{PriceUnit, PricingSource, RemoteProviderManifest};

fn manifest(json: &str) -> RemoteProviderManifest {
    PluginManifest::decode("shipped.json", json)
        .unwrap()
        .as_remote_provider()
        .unwrap()
        .clone()
}

macro_rules! shipped {
    ($name:literal) => {
        manifest(include_str!(concat!(
            "../../../../../launcher-data/plugins/",
            $name,
            ".json"
        )))
    };
}

fn entry(manifest: &RemoteProviderManifest, value: Value) -> RemoteModel {
    read_entry(&manifest.id, &manifest.remote.catalog.fields, &value).unwrap()
}

#[test]
fn an_openrouter_entry_gives_every_mapped_fact() {
    let provider = shipped!("openrouter");
    let model = entry(
        &provider,
        json!({
            "id": "example/one:free", "name": "Example: One", "created": 1_790_000_000,
            "context_length": 64_000, "hugging_face_id": "example/one-weights",
            "architecture": {"input_modalities": ["text", "image", "file"],
                             "output_modalities": ["text"]},
            "top_provider": {"max_completion_tokens": 8000},
            "expiration_date": "2027-02-01",
        }),
    );
    assert_eq!(model.id, "openrouter:example/one:free");
    assert_eq!(model.provider_model_id, "example/one:free");
    assert_eq!(model.context_length, Some(64_000));
    assert_eq!(model.max_output_tokens, Some(8000));
    assert_eq!(
        model.input_modalities,
        Some(vec![RemoteModality::Text, RemoteModality::Image])
    );
    assert_eq!(model.unread, ["file"], "an unknown modality is named");
    assert_eq!(model.expires_at.as_deref(), Some("2027-02-01"));
    assert_eq!(model.weights_repo.as_deref(), Some("example/one-weights"));
    assert_eq!(model.absent, ["lifecycle"]);

    let rerank = entry(
        &provider,
        json!({"id": "example/rank", "context_length": 0,
               "architecture": {"output_modalities": ["rerank"]}}),
    );
    assert_eq!(rerank.category.as_deref(), Some("reranker"));
    assert_eq!(rerank.output_modalities, Some(vec![RemoteModality::Json]));
    assert_eq!(rerank.context_length, None, "zero is no context window");
}

#[test]
fn only_the_list_says_that_a_model_can_do_without_thinking() {
    let provider = shipped!("openrouter");
    let optional = |facts: Value| {
        let mut listed = json!({"id": "example/one"});
        let listed_fields = listed.as_object_mut().unwrap();
        listed_fields.extend(facts.as_object().unwrap().clone());
        entry(&provider, listed).thinking_optional
    };
    let takes = json!(["max_tokens", "reasoning"]);
    for (facts, expected) in [
        (
            json!({"supported_parameters": takes, "reasoning": {"mandatory": false}}),
            Some(true),
        ),
        (
            json!({"supported_parameters": takes, "reasoning": {"mandatory": true}}),
            Some(false),
        ),
        // It takes the setting, but may refuse to be turned off.
        (json!({"supported_parameters": takes}), None),
        (
            json!({"supported_parameters": takes, "reasoning": {"default_enabled": true}}),
            None,
        ),
        (
            json!({"supported_parameters": ["max_tokens"], "reasoning": {"mandatory": false}}),
            None,
        ),
        (json!({}), None),
    ] {
        assert_eq!(optional(facts.clone()), expected, "{facts}");
    }
    // Another provider's list says nothing about it.
    let other =
        json!({"id": "a", "supported_parameters": takes, "reasoning": {"mandatory": false}});
    assert_eq!(entry(&shipped!("openai"), other).thinking_optional, None);
}

#[test]
fn anthropic_and_gemini_and_openai_entries_state_what_their_lists_do() {
    let model = entry(
        &shipped!("anthropic"),
        json!({
            "id": "example-large-1", "display_name": "Example Large 1", "type": "model",
            "created_at": "2026-01-02T00:00:00Z", "max_input_tokens": 300_000,
            "max_tokens": 9000, "lifecycle": "deprecated",
            "retires_at": "2027-03-01T00:00:00Z", "line": "large",
            "capabilities": {"image_input": {"supported": true}},
        }),
    );
    assert_eq!(model.created, Some(1_767_312_000));
    assert_eq!(model.lifecycle.as_deref(), Some("deprecated"));
    assert_eq!(model.model_family.as_deref(), Some("large"));
    assert_eq!(
        model.input_modalities,
        Some(vec![RemoteModality::Text, RemoteModality::Image])
    );

    let model = entry(
        &shipped!("gemini"),
        json!({"name": "models/example-flash", "displayName": "Example Flash",
               "inputTokenLimit": 500_000, "outputTokenLimit": 4000}),
    );
    assert_eq!(model.id, "gemini:example-flash");
    assert_eq!(model.context_length, Some(500_000));

    let model = entry(
        &shipped!("openai"),
        json!({"id": "example-base", "object": "model", "created": 1_790_000_000}),
    );
    assert_eq!(
        model.absent,
        [
            "name",
            "context_length",
            "max_output_tokens",
            "input_modalities",
            "output_modalities",
            "lifecycle"
        ]
    );
}

#[test]
fn ollama_and_community_tokens_state_modalities_as_capabilities() {
    let model = entry(
        &shipped!("ollama-cloud"),
        json!({"name": "example-a:70b", "model": "example-a:70b",
               "capabilities": ["completion", "vision", "tools"]}),
    );
    assert_eq!(model.id, "ollama-cloud:example-a:70b");
    assert_eq!(
        model.input_modalities,
        Some(vec![RemoteModality::Text, RemoteModality::Image])
    );
    assert_eq!(model.output_modalities, Some(vec![RemoteModality::Text]));
    assert!(model.unread.is_empty());

    let model = entry(
        &shipped!("community-tokens-gateway"),
        json!({"id": "example-shared", "owned_by": "communitytokens", "replicas": 2,
               "capabilities": ["chat", "images"]}),
    );
    assert_eq!(
        model.output_modalities,
        Some(vec![RemoteModality::Text, RemoteModality::Image])
    );
}

#[test]
fn an_entry_without_a_usable_id_is_refused() {
    let provider = shipped!("openai");
    for value in [
        json!({}),
        json!({"id": ""}),
        json!({"id": "a b"}),
        json!({"id": 3}),
    ] {
        assert!(read_entry("openai", &provider.remote.catalog.fields, &value).is_err());
    }
}

fn prices(pricing: Value) -> PriceReading {
    let provider = shipped!("openrouter");
    let PricingSource::Catalog(map) = &provider.remote.pricing else {
        panic!("OpenRouter's prices are in its catalog");
    };
    read_prices(&json!({ "pricing": pricing }), map)
}

#[test]
fn catalog_prices_keep_conditions_and_are_exact_per_million() {
    let PriceReading::Prices { prices, unread } = prices(json!({
        "prompt": "0.0000015", "completion": "0.000007", "web_search": "0.02",
        "input_cache_write_1h": "0.000003", "audio": "0.000004",
        "overrides": [
            {"min_prompt_tokens": 1000, "prompt": "0.000003"},
            {"utc_start": 1200, "utc_end": 1800, "utc_days": [1, 2], "completion": "0.00001"},
        ],
    })) else {
        panic!("prices are read");
    };
    assert!(unread.is_empty(), "{unread:?}");
    let input = |at: usize| (prices[at].unit, prices[at].per, prices[at].amount.as_str());
    assert_eq!(input(0), (PriceUnit::InputToken, 1_000_000, "1.5"));
    let find = |unit: PriceUnit, check: fn(&PriceCondition) -> bool| {
        prices
            .iter()
            .find(|price| price.unit == unit && price.condition.as_ref().is_some_and(check))
            .map(|price| price.amount.as_str())
    };
    assert_eq!(
        find(PriceUnit::InputToken, |c| c.prompt_tokens_over
            == Some(1000)),
        Some("3")
    );
    assert_eq!(
        find(PriceUnit::InputToken, |c| c.modalities
            == [RemoteModality::Audio]),
        Some("4")
    );
    assert_eq!(
        find(PriceUnit::CacheWriteToken, |c| c.cache_ttl_seconds
            == Some(3600)),
        Some("3")
    );
    assert_eq!(
        find(PriceUnit::OutputToken, |c| c.utc_window
            == Some(UtcWindow {
                start: "12:00".into(),
                end: "18:00".into(),
                days: vec!["1".into(), "2".into()],
            })),
        Some("10")
    );
    assert_eq!(
        prices
            .iter()
            .find(|price| price.unit == PriceUnit::WebSearch)
            .map(|price| (price.per, price.amount.as_str())),
        Some((1, "0.02"))
    );
}

#[test]
fn a_kind_of_model_with_other_units_has_no_price() {
    let provider = shipped!("openrouter");
    let PricingSource::Catalog(map) = &provider.remote.pricing else {
        panic!("OpenRouter's prices are in its catalog");
    };
    let read = |outputs: Value, pricing: Value| {
        let entry = json!({"architecture": {"output_modalities": outputs}, "pricing": pricing});
        read_prices(&entry, map)
    };
    // Zeros that are not prices must not read as a free model.
    for (outputs, expected) in [
        (json!(["video"]), "what video costs"),
        (json!(["text", "video"]), "what video costs"),
        (json!(["transcription"]), "per second of audio"),
        (json!(["speech"]), "per character"),
    ] {
        let PriceReading::None(reason) = read(outputs, json!({"prompt": "0", "completion": "0"}))
        else {
            panic!("{expected}");
        };
        assert!(reason.contains(expected), "{reason}");
    }
    let PriceReading::Unreadable(reason) = read(
        json!(["rerank"]),
        json!({"prompt": "0", "completion": "0", "request": "0.001"}),
    ) else {
        panic!("a price per search unit is not a price per request");
    };
    assert!(reason.contains("search unit"), "{reason}");
    assert!(matches!(
        read(json!(["rerank"]), json!({"prompt": "0.0000001", "completion": "0"})),
        PriceReading::Prices { prices, .. } if prices[0].amount == "0.1"
    ));
}

#[test]
fn a_dynamic_missing_or_unclear_price_is_absent_with_its_reason() {
    assert_eq!(
        prices(json!({"prompt": "-1", "completion": "-1"})),
        PriceReading::None("the provider decides this model's price for each request".into())
    );
    assert_eq!(
        prices(json!({})),
        PriceReading::None("the model list states no price".into())
    );
    // "0 per token" beside a charge Pumas cannot read is not a free model.
    let PriceReading::Unreadable(reason) =
        prices(json!({"prompt": "0", "completion": "0", "image_output": "0.00003"}))
    else {
        panic!("an unclear price is not read");
    };
    assert!(reason.contains("image_output: 0.00003"), "{reason}");
    // A model that states zero and nothing else is free.
    let PriceReading::Prices { prices: free, .. } =
        prices(json!({"prompt": "0", "completion": "0", "image": "0"}))
    else {
        panic!("zero is a price");
    };
    assert!(free.iter().all(|price| price.amount == "0"));

    let PriceReading::Prices {
        prices: read,
        unread,
    } = prices(
        json!({"prompt": "-0.5", "completion": "0.000001", "surprise": "0.1",
               "overrides": [{"prompt": "0.000009"}, {"min_prompt_tokens": 5, "novel": 1, "prompt": "0.1"}]}),
    )
    else {
        panic!("the readable price is read");
    };
    assert_eq!(read.len(), 1);
    for expected in [
        "prompt: -0.5",
        "surprise: 0.1",
        "does not say when it applies",
        "\"novel\", which Pumas does not know",
    ] {
        assert!(
            unread.notes.iter().any(|note| note.contains(expected)),
            "{expected}: {unread:?}"
        );
    }
}

#[test]
fn only_a_model_with_search_built_in_searches_unasked() {
    let provider = shipped!("openrouter");
    let PricingSource::Catalog(map) = &provider.remote.pricing else {
        panic!("OpenRouter's prices are in its catalog");
    };
    let why = |price: Value, takes: Value| {
        let entry = json!({"supported_parameters": takes,
            "pricing": {"prompt": "0.000002", "completion": "0.000004", "web_search": price}});
        charges_unasked(&entry, map)
    };
    let built_in = json!(["max_tokens", "web_search_options"]);
    assert!(why(json!("0.005"), built_in.clone())
        .unwrap()
        .contains("searches the web by itself"));
    // A price that cannot be read is still one.
    assert!(why(json!("varies"), built_in.clone()).is_some());
    // Most models with the price search only with a tool of the request.
    assert_eq!(why(json!("0.01"), json!(["max_tokens", "tools"])), None);
    assert_eq!(why(json!("0.01"), Value::Null), None);
    // And these take the option, but have no search of their own.
    assert_eq!(why(json!("0"), built_in.clone()), None);
    assert_eq!(why(Value::Null, built_in), None);
    // One that passes requests on says so by its price, also a conditional one.
    for pricing in [
        json!({"prompt": "-1", "completion": "-1"}),
        json!({"prompt": "0.000001", "overrides": [{"min_prompt_tokens": 5, "prompt": "-1"}]}),
    ] {
        let entry = json!({ "pricing": pricing });
        assert!(charges_unasked(&entry, map)
            .unwrap()
            .contains("which models"));
        assert!(matches!(read_prices(&entry, map), PriceReading::None(_)));
    }
}
