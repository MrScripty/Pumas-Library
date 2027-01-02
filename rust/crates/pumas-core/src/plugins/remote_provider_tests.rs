//! The remote provider manifest kind's rules, over the shipped manifests.

use serde_json::{json, Value};

use super::*;
use crate::plugins::manifest::PluginManifest;
use crate::plugins::registry::{ManifestSource, PluginRegistry};

const SHIPPED: &[(&str, &str)] = &[
    (
        "openai.json",
        include_str!("../../../../../launcher-data/plugins/openai.json"),
    ),
    (
        "anthropic.json",
        include_str!("../../../../../launcher-data/plugins/anthropic.json"),
    ),
    (
        "gemini.json",
        include_str!("../../../../../launcher-data/plugins/gemini.json"),
    ),
    (
        "openrouter.json",
        include_str!("../../../../../launcher-data/plugins/openrouter.json"),
    ),
    (
        "ollama-cloud.json",
        include_str!("../../../../../launcher-data/plugins/ollama-cloud.json"),
    ),
    (
        "community-tokens-gateway.json",
        include_str!("../../../../../launcher-data/plugins/community-tokens-gateway.json"),
    ),
];

fn shipped(name: &str) -> Value {
    let (_, text) = SHIPPED.iter().find(|(file, _)| *file == name).unwrap();
    serde_json::from_str(text).unwrap()
}

fn decoded(name: &str) -> RemoteProviderManifest {
    PluginManifest::decode(name, &shipped(name).to_string())
        .unwrap()
        .as_remote_provider()
        .unwrap()
        .clone()
}

/// Asserts that changing the shipped manifest `name` with `edit` is refused
/// with a reason containing `expected`.
fn refused(name: &str, edit: impl FnOnce(&mut Value), expected: &str) {
    let mut value = shipped(name);
    edit(&mut value);
    let reason = PluginManifest::decode(name, &value.to_string())
        .unwrap_err()
        .reason();
    assert!(
        reason.contains(expected),
        "expected {expected:?} in: {reason}"
    );
}

#[test]
fn every_shipped_provider_decodes_and_is_neither_engine_nor_connector() {
    let registry = PluginRegistry::from_sources(
        SHIPPED
            .iter()
            .map(|(name, json)| ManifestSource { name, json }),
    );
    assert!(
        registry.unavailable().is_empty(),
        "{:?}",
        registry.unavailable()
    );
    let ids: Vec<_> = registry
        .remote_providers()
        .map(|provider| provider.id.as_str())
        .collect();
    assert_eq!(
        ids,
        [
            "openai",
            "anthropic",
            "gemini",
            "openrouter",
            "ollama-cloud",
            "community-tokens-gateway"
        ]
    );
    assert_eq!(registry.inference_backends().count(), 0);
    assert_eq!(registry.connectors().count(), 0);
    assert!(registry.enabled_plugin_configs().is_empty());
    for plugin in registry.plugins() {
        assert_eq!(plugin.kind(), PluginKind::RemoteProvider);
        assert!(plugin.plugin_config().is_none());
        assert!(plugin.mode_ids().is_empty());
        assert!(plugin.variants().is_empty());
        assert!(plugin.release().sources.is_empty());
        assert!(!plugin.presentation().enabled_by_default);
    }
    assert!(registry.remote_provider("openrouter").is_some());
    assert!(registry.remote_provider("ollama").is_none());
}

#[test]
fn no_shipped_manifest_states_a_price() {
    // The schema has no field for an amount; this also covers free text.
    for (name, text) in SHIPPED {
        assert!(!text.contains('$'), "{name} holds an amount of money");
    }
}

#[test]
fn a_provider_whose_list_is_public_declares_how_a_key_is_checked() {
    for name in ["openrouter.json", "ollama-cloud.json"] {
        assert_eq!(
            decoded(name).remote.catalog.credential,
            CredentialUse::None,
            "{name}"
        );
        refused(
            name,
            |value| {
                value["remote"]
                    .as_object_mut()
                    .unwrap()
                    .remove("availabilityProbe");
            },
            "remote.availabilityProbe is needed",
        );
    }
}

#[test]
fn a_section_of_another_kind_is_refused_by_name() {
    for section in [
        "license",
        "release",
        "variants",
        "storage",
        "worker",
        "access",
        "models",
        "placement",
        "connector",
    ] {
        refused(
            "openai.json",
            |value| value[section] = json!({}),
            &format!("a remote_provider manifest takes no `{section}` section"),
        );
    }
    refused(
        "openai.json",
        |value| {
            value.as_object_mut().unwrap().remove("remote");
        },
        "needs a `remote` section",
    );
    refused(
        "openai.json",
        |value| value["kind"] = json!("inference_backend"),
        "an inference_backend manifest takes no `remote` section",
    );
}

#[test]
fn unknown_fields_are_refused_at_every_level() {
    for pointer in [
        "",
        "/remote",
        "/remote/credential",
        "/remote/catalog",
        "/remote/catalog/fields",
        "/remote/catalog/fields/id",
        "/remote/pricing/rows",
        "/remote/pricing/rows/tables/0",
        "/adapter",
        "/pipeline/errors/0",
    ] {
        refused(
            "openai.json",
            |value| value.pointer_mut(pointer).unwrap()["surprise"] = json!(1),
            "unknown field `surprise`",
        );
    }
}

#[test]
fn the_origin_must_be_bare_https() {
    for url in [
        "http://api.openai.com",
        "https://api.openai.com/",
        "https://api.openai.com/v1",
        "https://user@api.openai.com",
        "https://api.openai.com?x=1",
        "api.openai.com",
    ] {
        refused(
            "openai.json",
            |value| value["remote"]["baseUrl"] = json!(url),
            "must be an https origin without a path",
        );
    }
}

#[test]
fn headers_that_carry_credentials_or_name_the_app_are_refused() {
    for name in ["x-api-key", "X-Goog-Api-Key", "OpenAI-Organization"] {
        refused(
            "openrouter.json",
            |value| value["remote"]["headers"][name] = json!("x"),
            "carries a credential",
        );
    }
    for header in [
        "Authorization",
        "Cookie",
        "HTTP-Referer",
        "Referer",
        "User-Agent",
        "X-Title",
        "X-OpenRouter-Title",
        // Anthropic's own credential header.
        "X-Api-Key",
    ] {
        refused(
            "anthropic.json",
            |value| value["remote"]["headers"][header] = json!("x"),
            "remote.headers may not set",
        );
    }
    refused(
        "anthropic.json",
        |value| value["remote"]["headers"]["x-bad"] = json!("a\r\nb: c"),
        "is not a valid header",
    );
}

#[test]
fn a_path_that_names_another_host_is_refused() {
    for path in [
        "//elsewhere.example/v1/models",
        "/\\elsewhere.example/v1",
        "//api.openai.com/v1/models",
    ] {
        refused(
            "openai.json",
            |value| value["remote"]["catalog"]["path"] = json!(path),
            "must be a path of remote.baseUrl",
        );
        refused(
            "openrouter.json",
            |value| value["remote"]["availabilityProbe"]["path"] = json!(path),
            "must be a path of remote.baseUrl",
        );
        refused(
            "openai.json",
            |value| value["adapter"]["endpoints"]["chat"] = json!(path),
            "must be a path of remote.baseUrl",
        );
    }
}

#[test]
fn a_key_variable_holds_only_that_providers_key() {
    for env in ["HF_TOKEN", "PUMAS_GITHUB_TOKEN", "AWS_SECRET_ACCESS_KEY"] {
        refused(
            "openai.json",
            |value| value["remote"]["credential"]["env"] = json!(env),
            "holds another secret",
        );
    }
    let first = shipped("openai.json");
    let mut second = shipped("anthropic.json");
    second["remote"]["credential"]["env"] = first["remote"]["credential"]["env"].clone();
    let texts = [first.to_string(), second.to_string()];
    let registry = PluginRegistry::from_sources(
        texts
            .iter()
            .map(|json| ManifestSource { name: "test", json }),
    );
    assert_eq!(registry.remote_providers().count(), 1);
    assert!(registry.unavailable()[0]
        .reason
        .contains("holds openai's API key"));
}

#[test]
fn a_price_list_must_really_state_its_scale() {
    for (field, value, expected) in [
        ("scaleText", json!(" "), "must not be blank"),
        ("scaleText", json!(null), "needs scaleText"),
    ] {
        refused(
            "openai.json",
            |manifest| manifest["remote"]["pricing"]["rows"][field] = value,
            expected,
        );
    }
    for (suffixes, expected) in [
        (json!([""]), "must not be blank"),
        (json!(["USD"]), "needs scaleText"),
        (json!(["/ MTok", "USD"]), "needs scaleText"),
    ] {
        refused(
            "anthropic.json",
            |manifest| manifest["remote"]["pricing"]["rows"]["cells"]["suffixes"] = suffixes,
            expected,
        );
    }
}

#[test]
fn a_price_exception_needs_known_fields_and_a_reason() {
    for (field, value) in [
        ("fields", json!(["nope"])),
        ("reason", json!("")),
        ("list", json!("no-pointer")),
    ] {
        refused(
            "openrouter.json",
            |manifest| manifest["remote"]["pricing"]["exceptions"][0][field] = value,
            "remote.pricing.exceptions",
        );
    }
}

#[test]
fn an_id_that_is_a_library_folder_is_refused() {
    refused(
        "openai.json",
        |value| value["id"] = json!("llm"),
        "is a library folder name",
    );
}

#[test]
fn tier_and_family_must_agree() {
    refused(
        "openai.json",
        |value| value["adapter"]["tier"] = json!("pumas_protocol"),
        "needs a worker Pumas launches",
    );
    refused(
        "openai.json",
        |value| value["adapter"]["family"] = json!("gemini"),
        "disagree",
    );
    refused(
        "anthropic.json",
        |value| {
            value["adapter"].as_object_mut().unwrap().remove("custom");
        },
        "must name its custom adapter",
    );
}

#[test]
fn a_price_list_has_exactly_one_reader() {
    refused(
        "gemini.json",
        |value| {
            value["adapter"]["custom"]
                .as_object_mut()
                .unwrap()
                .remove("parts");
        },
        "a price list is read either by its rows or by",
    );
    refused(
        "openrouter.json",
        |value| {
            value["remote"]["pricing"] =
                json!({"source": "price_list", "url": "http://a.org/p", "format": "html"})
        },
        "must be an https URL",
    );
    refused(
        "openai.json",
        |value| value["remote"]["pricing"]["rows"]["thresholds"] = json!({}),
        "names the threshold \"long_context\", which is not declared",
    );
    refused(
        "anthropic.json",
        |value| value["remote"]["pricing"]["rows"]["qualifiers"][0]["promptOver"] = json!(true),
        "must have one meaning",
    );
}

#[test]
fn a_free_provider_names_the_page_that_says_so() {
    let PricingSource::Free(free) = decoded("community-tokens-gateway.json").remote.pricing else {
        panic!("Community Tokens charges no money");
    };
    assert!(free.terms_url.starts_with("https://"));
    refused(
        "community-tokens-gateway.json",
        |value| value["remote"]["pricing"] = json!({"source": "free"}),
        "termsUrl",
    );
    refused(
        "community-tokens-gateway.json",
        |value| value["remote"]["pricing"]["termsUrl"] = json!("http://a.org"),
        "remote.pricing.termsUrl must be an https URL",
    );
}

#[test]
fn pointers_statuses_and_controls_are_checked() {
    for field in ["flag", "cost"] {
        refused(
            "openrouter.json",
            |value| value["pipeline"]["usage"]["ownAccount"][field] = json!("is_byok"),
            "must be JSON pointers",
        );
    }
    for (field, value) in [
        ("source", json!("limit_source")),
        ("upstream", json!("provider_code")),
        ("ofModel", json!([])),
    ] {
        refused(
            "openrouter.json",
            |manifest| manifest["pipeline"]["modelLimit"][field] = value,
            "pipeline.modelLimit needs JSON pointers",
        );
    }
    refused(
        "openai.json",
        |value| value["remote"]["catalog"]["entries"] = json!("data"),
        "must be a JSON pointer",
    );
    refused(
        "openai.json",
        |value| value["pipeline"]["errors"][0]["status"] = json!(200),
        "is not an error status",
    );
    refused(
        "openrouter.json",
        |value| value["remote"]["dataControls"][0]["options"] = json!([]),
        "needs a label, a request field pointer and options",
    );
    refused(
        "openrouter.json",
        |value| {
            value["remote"]["catalog"]["fields"]["category"]["map"]["rerank"] = json!("nonsense")
        },
        "which is no library category",
    );
    refused(
        "openrouter.json",
        |value| value["remote"]["catalog"]["fields"]["thinking"]["always"] = json!("mandatory"),
        "must be a JSON pointer",
    );
}

#[test]
fn asking_for_no_thinking_needs_a_known_field_and_a_list_that_says_who_takes_it() {
    refused(
        "openrouter.json",
        |value| {
            value["pipeline"]["request"]["chat"]["noThinking"] = json!({"models": ["example/a"]})
        },
        "may have only its own fields in noThinking",
    );
    refused(
        "openrouter.json",
        |value| {
            let fields = value["remote"]["catalog"]["fields"].as_object_mut();
            fields.unwrap().remove("thinking");
        },
        "must say which models take it",
    );
}

#[test]
fn only_community_tokens_lets_the_owner_change_its_origin() {
    for (name, _) in SHIPPED {
        assert_eq!(
            decoded(name).remote.base_url_override,
            *name == "community-tokens-gateway.json",
            "{name}"
        );
    }
}

#[test]
fn a_charge_nobody_asks_for_is_found_by_known_fields_and_has_a_reason() {
    for (field, value) in [
        ("field", json!("nope")),
        ("list", json!("no-pointer")),
        ("value", json!("")),
        ("reason", json!("")),
    ] {
        refused(
            "openrouter.json",
            |manifest| manifest["remote"]["pricing"]["unasked"][0][field] = value,
            "remote.pricing.unasked",
        );
    }
    for (field, value) in [
        ("column", json!("Input")),
        ("value", json!("Web search")),
        ("reason", json!("")),
    ] {
        refused(
            "openai.json",
            |manifest| {
                let tables = manifest["remote"]["pricing"]["rows"]["tables"].as_array_mut();
                let table = tables
                    .unwrap()
                    .iter_mut()
                    .find(|table| !table["unasked"].is_null());
                table.unwrap()["unasked"][0][field] = value;
            },
            "remote.pricing.rows unasked",
        );
    }
}
