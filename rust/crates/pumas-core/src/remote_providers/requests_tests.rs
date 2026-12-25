use super::*;
use crate::plugins::manifest::PluginManifest;
use serde_json::json;

const KEY: &str = "fixture-key-4711";

fn manifest(text: &str) -> RemoteProviderManifest {
    let manifest = PluginManifest::decode("fixture", text).unwrap();
    manifest.as_remote_provider().unwrap().clone()
}

fn openai() -> RemoteProviderManifest {
    manifest(include_str!(
        "../../../../../launcher-data/plugins/openai.json"
    ))
}

fn refusal(status: u16, body: Value) -> ProviderRefusal {
    refusal_of(&openai(), status, None, &body.to_string(), KEY)
}

#[test]
fn a_status_means_what_the_manifest_says_and_else_what_http_says() {
    use RequestErrorCode as Code;
    for (status, body, code, not_run) in [
        (400, json!({}), Code::InvalidRequest, true),
        (401, json!({}), Code::MissingCredential, true),
        // A refused prompt is not a provider that is down.
        (403, json!({}), Code::ProviderFailure, true),
        (404, json!({}), Code::UnknownModel, true),
        (408, json!({}), Code::ProviderError, false),
        (410, json!({}), Code::Retired, true),
        (413, json!({}), Code::InvalidRequest, true),
        (429, json!({}), Code::RateLimited, true),
        (
            429,
            json!({"error": {"code": "insufficient_quota"}}),
            Code::ProviderError,
            true,
        ),
        (500, json!({}), Code::ProviderError, false),
        (502, json!({}), Code::ProviderError, false),
        (503, json!({}), Code::ProviderError, true),
    ] {
        let refusal = refusal(status, body);
        assert_eq!((refusal.code, refusal.not_run), (code, not_run), "{status}");
        assert!(refusal.reason.contains(&status.to_string()));
    }
}

#[test]
fn the_providers_words_are_kept_only_without_a_part_of_the_key() {
    let words = |message: &str| {
        let error = json!({"error": {"message": message}});
        refusal(400, error).detail
    };
    assert_eq!(words("too\n long").as_deref(), Some("too long"));
    // Whole, masked at either end, and in a longer word.
    for message in [
        "bad fixture-key-4711",
        "bad fixt********",
        "bad ****4711",
        "x4711x",
    ] {
        assert_eq!(words(message), None, "{message}");
    }
    assert_eq!(words(&"a".repeat(600)).unwrap().len(), 500);
    assert_eq!(
        refusal(400, json!({"error": "short"})).detail.as_deref(),
        Some("short")
    );
    assert_eq!(
        refusal(400, json!("short")).detail.as_deref(),
        Some("short")
    );
    // What it says of a rejected key is not shown at all.
    assert_eq!(refusal(401, json!({"error": "no"})).detail, None);
}
