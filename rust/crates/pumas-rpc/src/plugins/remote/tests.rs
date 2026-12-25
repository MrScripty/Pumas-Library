//! What an adapter makes of a request and of an answer. Names and figures
//! are invented.

use super::*;

pub(in crate::plugins) fn manifest(id: &str) -> RemoteProviderManifest {
    let registry = crate::plugins::registry();
    let mut manifests = registry.remote_providers();
    manifests
        .find(|manifest| manifest.id == id)
        .unwrap()
        .clone()
}

pub(in crate::plugins) fn model() -> RemoteModel {
    serde_json::from_value(json!({
        "id": "example:model-1", "provider_model_id": "model-1",
        "context_length": 1000, "max_output_tokens": 50,
    }))
    .unwrap()
}

/// What `provider` is sent for a request, or why it is not sent.
pub(in crate::plugins) fn sent(
    provider: &str,
    endpoint: GatewayEndpointKey,
    body: Value,
    is_owner: bool,
) -> Result<Call, String> {
    let manifest = manifest(provider);
    let Value::Object(body) = body else {
        panic!("a request is an object")
    };
    adapter(&manifest).unwrap().call(Asked {
        manifest: &manifest,
        model: &model(),
        endpoint,
        body,
        is_owner,
    })
}

pub(in crate::plugins) fn chat(provider: &str, mut fields: Value) -> Result<Call, String> {
    fields["model"] = json!("example:model-1");
    if fields.get("messages").is_none() {
        fields["messages"] = json!([{"role": "user", "content": "hi"}]);
    }
    sent(provider, GatewayEndpointKey::Chat, fields, false)
}

pub(in crate::plugins) fn body(call: Call) -> Value {
    Value::Object(call.body)
}

#[test]
fn a_manifest_says_how_a_provider_differs_from_its_family() {
    // OpenAI's newer models take the limit only by its newer name, and the
    // account can have a dearer tier as its default.
    let call = chat("openai", json!({"max_tokens": 7})).unwrap();
    assert_eq!(call.path, "/v1/chat/completions");
    assert_eq!(call.most.output_tokens, Some(7));
    let sent = body(call);
    assert_eq!(sent["max_completion_tokens"], 7);
    assert_eq!(sent["service_tier"], "default");
    assert_eq!(sent["model"], "model-1");
    assert!(sent.get("max_tokens").is_none() && sent.get("n").is_none());
    // Another provider of the family is sent what the caller gave.
    let sent = body(chat("ollama-cloud", json!({"max_tokens": 7})).unwrap());
    assert_eq!(sent["max_tokens"], 7);
    assert!(sent.get("service_tier").is_none());
    // A caller's own tier stays, and is what the request is priced at.
    let call = chat("openai", json!({"service_tier": "priority"})).unwrap();
    assert_eq!(call.most.tier.as_deref(), Some("priority"));
}

#[test]
fn every_answer_asked_for_is_counted() {
    let shape = |call: &Call| call.most.shape(&model(), 30, false).output_tokens;
    assert_eq!(
        shape(&chat("openai", json!({"max_tokens": 7, "n": 3})).unwrap()),
        Ok(21)
    );
    // Without a limit it is the model's own.
    assert_eq!(shape(&chat("openai", json!({"n": 3})).unwrap()), Ok(150));
    let completion =
        |fields: Value| sent("openai", GatewayEndpointKey::Completion, fields, true).unwrap();
    let call = completion(json!({"prompt": ["a", "b"], "max_tokens": 7, "n": 2, "best_of": 5}));
    assert_eq!(shape(&call), Ok(70));
    // Token numbers are one prompt.
    let call = completion(json!({"prompt": [1, 2, 3], "max_tokens": 7}));
    assert_eq!(shape(&call), Ok(7));
    for wrong in [json!(0), json!(-1), json!("5"), json!(1.5)] {
        assert!(chat("openai", json!({"n": wrong})).is_err());
        assert!(chat("anthropic", json!({"max_tokens": wrong})).is_err());
        assert!(chat("gemini", json!({"n": wrong})).is_err());
    }
}

#[test]
fn what_pumas_cannot_price_has_no_bound() {
    for fields in [
        json!({"tools": [{"type": "web_search"}]}),
        json!({"modalities": ["text", "audio"]}),
        json!({"messages": [{"role": "user", "content": [{"type": "file", "file": {}}]}]}),
    ] {
        let call = chat("openai", fields.clone()).unwrap();
        assert!(call.most.uncounted.is_some(), "{fields}");
    }
    // An unknown field is the owner's to send, at a cost with no bound.
    let unknown =
        json!({"messages": [{"role": "user", "content": "hi"}], "web_search_options": {}});
    let endpoint = GatewayEndpointKey::Chat;
    assert!(sent("openai", endpoint, unknown.clone(), false).is_err());
    let call = sent("openai", endpoint, unknown, true).unwrap();
    assert!(call.most.uncounted.is_some());
    // A picture's tokens are not in its text, so the whole window counts.
    let picture = json!({"messages": [{"role": "user", "content": [
        {"type": "image_url", "image_url": {"url": "https://example.com/a.png"}}]}]});
    for provider in ["openai", "anthropic"] {
        let call = chat(provider, picture.clone()).unwrap();
        let shape = call.most.shape(&model(), 30, false);
        assert_eq!(
            (shape.input_tokens, shape.input_images),
            (Ok(1000), 1),
            "{provider}"
        );
    }
}

#[test]
fn a_request_says_what_its_price_depends_on() {
    let writes = |fields: Value| chat("openai", fields).unwrap().most.cache_writes;
    assert_eq!(writes(json!({})), CacheWrites::Short);
    assert_eq!(
        writes(json!({"prompt_cache_retention": null})),
        CacheWrites::Short
    );
    assert_eq!(
        writes(json!({"prompt_cache_retention": "24h"})),
        CacheWrites::Asked
    );
    // Output of every kind the model can make has to fit the budget.
    let mut model = model();
    let output = |most: &Most, model: &RemoteModel| most.shape(model, 30, false).output;
    assert!(output(&Most::default(), &model).is_empty());
    model.output_modalities = Some(vec![RemoteModality::Text, RemoteModality::Image]);
    let both = [RemoteModality::Text, RemoteModality::Image];
    assert_eq!(output(&Most::default(), &model), both.into());
    let picture = Most {
        images: 1,
        ..Most::default()
    };
    assert_eq!(output(&picture, &model), [RemoteModality::Image].into());
}

#[test]
fn a_stream_always_asks_for_its_figures() {
    for options in [Value::Null, json!({}), json!({"include_usage": false})] {
        let call = chat("openai", json!({"stream": true, "stream_options": options})).unwrap();
        assert_eq!(body(call)["stream_options"], json!({"include_usage": true}));
    }
    assert!(chat("openai", json!({"stream": true, "stream_options": 1})).is_err());
}
