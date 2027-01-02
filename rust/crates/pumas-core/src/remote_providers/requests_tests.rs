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

/// The forms are those of OpenRouter's documents on limits and errors.
#[test]
fn a_rate_limit_is_a_models_own_only_when_the_answer_says_so() {
    let openrouter = manifest(include_str!(
        "../../../../../launcher-data/plugins/openrouter.json"
    ));
    let of_model = |manifest: &RemoteProviderManifest, status, body: &Value| {
        refusal_of(manifest, status, None, &body.to_string(), KEY).of_model
    };
    let error =
        |metadata: Value| json!({"error": {"code": 429, "message": "m", "metadata": metadata}});
    for (body, expected) in [
        (
            error(json!({"limit_source": "openrouter_guardrail_rate_limit"})),
            true,
        ),
        (
            error(json!({"limit_source": "openrouter_new_account"})),
            true,
        ),
        // The companies that run the model refused, and not OpenRouter.
        (
            error(json!({"error_type": "rate_limit_exceeded", "provider_code": "rate_limited"})),
            true,
        ),
        // The limits for free models are the account's, and say nothing.
        (error(json!({"error_type": "rate_limit_exceeded"})), false),
        (json!({"error": {"code": 429, "message": "m"}}), false),
        (error(json!({"provider_code": null})), false),
        // A limit that Pumas does not know may be anyone's.
        (
            error(json!({"limit_source": "a_new_one", "provider_code": "rate_limited"})),
            false,
        ),
        (
            error(json!({"limit_source": 7, "provider_code": "x"})),
            false,
        ),
        (json!("rate_limited"), false),
    ] {
        assert_eq!(of_model(&openrouter, 429, &body), expected, "{body}");
        assert!(!of_model(&openrouter, 503, &body), "{body}");
        // Nothing says what these words would mean elsewhere.
        assert!(!of_model(&openai(), 429, &body), "{body}");
    }
    let cut_off = refusal_of(&openrouter, 429, None, "{\"error\": {\"met", KEY);
    assert!(!cut_off.of_model);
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

#[test]
fn a_key_is_taken_out_of_an_answer_however_it_is_written() {
    let key = "fx-0123456789abcdefghijklmnopqrstuvwxyz";
    let clean = |answer: &str| {
        let mut answer = serde_json::from_str(answer).unwrap();
        KeyGuard::new(key).clean(&mut answer);
        answer
    };
    assert_eq!(
        clean(&format!(r#"{{"a": ["é {key}, {key}x"], "{key}": 1}}"#)),
        json!({"a": ["é [API key], [API key]x"], "[API key]": 1})
    );
    let escaped = key.replace('0', "\\u0030");
    assert_eq!(clean(&format!(r#""is {escaped}""#)), json!("is [API key]"));
    // Most of it is as good as all of it, and a few characters are a chance.
    assert_eq!(clean(&format!(r#""{}""#, &key[1..])), json!("[API key]"));
    assert_eq!(clean(r#""fx-0123 mnopq""#), json!("fx-0123 mnopq"));
}

#[test]
fn a_key_split_over_a_stream_is_not_given_on() {
    let key = "fx-0123456789abcdefghijklmnopqrstuvwxyz";
    for size in 1..key.len() {
        let mut guard = KeyGuard::new(key);
        let mut given = [String::new(), String::new()];
        let text = format!("It is {key}. That was it.");
        for part in text.as_bytes().chunks(size) {
            let part = std::str::from_utf8(part).unwrap();
            // Two answers at once do not mix.
            let mut chunk = json!({"choices": [
                {"index": 1, "delta": {"content": "other"}},
                {"index": 0, "delta": {"content": part}}]});
            guard.clean(&mut chunk);
            for choice in chunk["choices"].as_array().unwrap() {
                given[choice["index"].as_u64().unwrap() as usize] +=
                    choice["delta"]["content"].as_str().unwrap();
            }
        }
        assert!(!shares_run(key, &given[0]), "{size}: {}", given[0]);
        assert!(given[0].ends_with("That was it."), "{size}: {}", given[0]);
        assert!(!given[1].contains('['), "{size}");
    }
}

fn shares_run(key: &str, text: &str) -> bool {
    let mut runs = key.as_bytes().windows(KEY_RUN);
    runs.any(|run| text.as_bytes().windows(KEY_RUN).any(|text| text == run))
}

#[test]
fn a_short_key_does_not_spoil_an_answer() {
    for (key, text) in [
        ("sk-1234", r#"{"port": 1234}"#),
        ("ollama", "llama.cpp"),
        (KEY, "fixture-kit"),
    ] {
        let clean = |text: &str| {
            let mut answer = json!(text);
            KeyGuard::new(key).clean(&mut answer);
            answer
        };
        assert_eq!(clean(text), json!(text));
        assert_eq!(clean(&format!("a {key} b")), json!("a [API key] b"));
    }
}
