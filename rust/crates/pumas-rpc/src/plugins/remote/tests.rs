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
    let shape = |call: &Call| call.most.shape(&model(), 30).output_tokens;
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
    // Each prompt can fill the model's window.
    assert_eq!(call.most.shape(&model(), 9_000).input_tokens, Ok(2000));
    let endpoint = GatewayEndpointKey::Embedding;
    for (input, most) in [
        (json!("a"), 1000),
        (json!([1, 2, 3]), 1000),
        (json!(["a", "b", "c"]), 3000),
        (json!([[1, 2], [3]]), 2000),
    ] {
        let call = sent("openai", endpoint, json!({"input": input}), false).unwrap();
        assert_eq!(
            call.most.shape(&model(), 9_000).input_tokens,
            Ok(most),
            "{input}"
        );
    }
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
        let shape = call.most.shape(&model(), 30);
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
    let output = |most: &Most, model: &RemoteModel| most.shape(model, 30).output;
    assert_eq!(
        output(&Most::default(), &model),
        [RemoteModality::Text].into()
    );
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

#[test]
fn a_search_that_the_owners_account_adds_is_turned_off() {
    let manifest = manifest("openrouter");
    for endpoint in [GatewayEndpointKey::Chat, GatewayEndpointKey::Completion] {
        for is_owner in [true, false] {
            let body = json!({"messages": [{"role": "user", "content": "hi"}], "prompt": "hi"});
            let Value::Object(mut body) = body else {
                unreachable!()
            };
            body.remove(match endpoint {
                GatewayEndpointKey::Chat => "prompt",
                _ => "messages",
            });
            let call = adapter(&manifest).unwrap().call(Asked {
                manifest: &manifest,
                model: &model(),
                endpoint,
                body,
                is_owner,
            });
            let sent = call.unwrap().body.get("plugins").cloned();
            let off = json!([{"id": "web", "enabled": false}]);
            assert_eq!(sent, Some(off));
        }
    }
    // The owner may ask for one, at a cost with no bound, and nobody else.
    let endpoint = GatewayEndpointKey::Chat;
    let web = json!([{"id": "web", "max_results": 1}]);
    let ask = |plugins: &Value, is_owner| {
        let messages = json!([{"role": "user", "content": "hi"}]);
        let body = json!({"messages": messages, "plugins": plugins});
        sent("openrouter", endpoint, body, is_owner)
    };
    let call = ask(&web, true).unwrap();
    let shape = call.most.shape(&model(), 30);
    assert!(shape.uncounted.is_some() && shape.unmetered.is_some());
    assert_eq!(body(call)["plugins"], web);
    assert!(ask(&web, false).is_err());
    // No list at all is no wish for a search.
    let call = ask(&Value::Null, false).unwrap();
    assert!(call.most.uncounted.is_none());
    assert_eq!(body(call)["plugins"][0]["enabled"], false);
}

#[test]
fn a_model_that_searches_by_itself_has_no_bound_whatever_is_asked() {
    let mut model = model();
    let most = chat("openrouter", json!({"max_tokens": 7})).unwrap().most;
    assert_eq!(most.shape(&model, 30).uncounted, None);
    model.charges_unasked = Some("it searches".into());
    let shape = most.shape(&model, 30);
    assert_eq!(shape.uncounted.as_deref(), Some("it searches"));
    assert_eq!(shape.unmetered, shape.uncounted);
    assert!(longest_chat().shape(&model, 30).uncounted.is_some());
}

#[test]
fn a_request_without_a_limit_gets_the_one_that_is_reserved() {
    let ask = |model: &RemoteModel, fields: Value| {
        let manifest = manifest("openrouter");
        let mut body = json!({"messages": [{"role": "user", "content": "hi"}]});
        let fields = fields.as_object().unwrap().clone();
        body.as_object_mut().unwrap().extend(fields);
        let Value::Object(body) = body else {
            unreachable!()
        };
        let call = adapter(&manifest).unwrap().call(Asked {
            manifest: &manifest,
            model,
            endpoint: GatewayEndpointKey::Chat,
            body,
            is_owner: false,
        });
        let call = call.unwrap();
        let most = call.most.shape(model, 100).output_tokens;
        (call.body.get("max_tokens").cloned(), most)
    };
    assert_eq!(ask(&model(), json!({})), (Some(json!(50)), Ok(50)));
    let own = json!({"max_tokens": 9});
    assert_eq!(ask(&model(), own), (Some(json!(9)), Ok(9)));
    // Where the prompt leaves no room for it, another host could write more,
    // up to what fits the model.
    let mut wide = model();
    wide.max_output_tokens = Some(1000);
    assert_eq!(ask(&wide, json!({})), (None, Ok(1000)));
    // An image is not as long as its data, and text has fewer tokens than
    // bytes.
    wide.context_length = Some(100_000);
    let data = "A".repeat(500_000);
    let photo = json!({"messages": [{"role": "user", "content": [{"type": "image_url",
        "image_url": {"url": format!("data:image/png;base64,{data}")}}]}]});
    assert_eq!(ask(&wide, photo).0, Some(json!(1000)));
    let text = |length| json!({"messages": [{"role": "user", "content": "a ".repeat(length)}]});
    assert_eq!(ask(&wide, text(75_000)).0, Some(json!(1000)));
    assert_eq!(ask(&wide, text(100_000)), (None, Ok(100_000)));
    wide.context_length = Some(1000);
    wide.max_output_tokens = None;
    assert_eq!(ask(&wide, json!({})), (None, Ok(1000)));
    wide.context_length = None;
    assert!(ask(&wide, json!({})).1.is_err());
}

#[test]
fn what_a_provider_adds_to_a_prompt_is_counted() {
    let tools = json!([{"type": "function", "function": {"name": "f"}}]);
    let format = json!({"type": "json_schema", "json_schema": {"schema": {"type": "object"}}});
    for provider in ["openrouter", "anthropic", "gemini"] {
        for fields in [json!({"tools": tools}), json!({"response_format": format})] {
            let most = chat(provider, fields).unwrap().most;
            assert_eq!(most.adds_tokens, ADDED_INSTRUCTIONS, "{provider}");
            assert!(most.adds_input.is_none() && most.uncounted.is_none());
        }
        let most = chat(provider, json!({})).unwrap().most;
        assert_eq!(most.adds_tokens, 0, "{provider}");
    }
    let spoken = json!({"messages": [{"role": "user", "content": "hi"},
        {"role": "assistant", "audio": {"id": "a1"}}]});
    assert!(chat("openai", spoken.clone())
        .unwrap()
        .most
        .uncounted
        .is_some());
    for provider in ["anthropic", "gemini"] {
        assert!(chat(provider, spoken.clone()).is_err());
    }
}

#[test]
fn a_model_that_may_make_images_is_reserved_at_their_price() {
    let priced = |unit: &str| {
        let mut model = model();
        model.pricing = serde_json::from_value(json!({
            "source": "price_list", "currency": "USD", "observed_at": "2026-12-25T00:00:00Z",
            "prices": [
                {"unit": "output_token", "per": 1_000_000, "amount": "3",
                    "condition": {"description": "text", "modalities": ["text"]}},
                {"unit": unit, "per": 1, "amount": "0.05",
                    "condition": {"description": "images", "modalities": ["image"]}}],
            "unread": [],
        }))
        .unwrap();
        model
    };
    let most = chat("gemini", json!({})).unwrap().most;
    let shape = most.shape(&priced("output_token"), 30);
    let both = [RemoteModality::Text, RemoteModality::Image];
    assert_eq!((shape.output, shape.uncounted), (both.into(), None));
    // A price for each image bounds nothing when nobody says how many.
    let mut model = priced("output_image");
    // It makes images also when only that price says so: "$0.039 per image*".
    model.pricing.as_mut().unwrap().prices[1].condition = None;
    let shape = most.shape(&model, 30);
    assert!(shape.output.contains(&RemoteModality::Image) && shape.uncounted.is_some());
    model.output_modalities = Some(both.to_vec());
    assert!(most.shape(&model, 30).uncounted.is_some());
}

#[test]
fn speech_is_priced_only_when_it_is_asked_for() {
    let mut model = model();
    model.pricing = serde_json::from_value(json!({
        "source": "price_list", "currency": "USD", "observed_at": "2026-12-25T00:00:00Z",
        "prices": [{"unit": "output_token", "per": 1_000_000, "amount": "64",
            "condition": {"description": "speech", "modalities": ["audio"]}}],
        "unread": [],
    }))
    .unwrap();
    let kinds = |fields: Value| {
        let shape = chat("openai", fields).unwrap().most.shape(&model, 30);
        (shape.output.len(), shape.uncounted.is_some())
    };
    assert_eq!(kinds(json!({})), (1, false));
    // Then the text's price is not taken for the whole answer.
    assert_eq!(kinds(json!({"modalities": ["text", "audio"]})), (2, true));
}

#[test]
fn images_of_an_earlier_answer_are_counted_or_refused() {
    let image = json!({"type": "image_url",
        "image_url": {"url": "data:image/png;base64,AAAA"}});
    let earlier = json!({"messages": [{"role": "user", "content": "draw"},
        {"role": "assistant", "content": "Here.", "images": [image]},
        {"role": "user", "content": "blue"}]});
    for provider in ["openrouter", "gemini"] {
        let most = chat(provider, earlier.clone()).unwrap().most;
        assert_eq!(most.input_images, 1, "{provider}");
        assert!(most.media.contains(&RemoteModality::Image));
    }
    let refused = chat("anthropic", earlier).unwrap_err();
    assert!(refused.contains("images"), "{refused}");
}
