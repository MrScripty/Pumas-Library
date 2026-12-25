//! Saved inference settings reach each runtime's outgoing request: fake
//! engines record the exact body the gateway sends.

use super::*;

/// A GGUF holding only the given string metadata keys.
fn gguf_with_template(template: &str) -> Vec<u8> {
    let key = "tokenizer.chat_template";
    let mut bytes = b"GGUF".to_vec();
    bytes.extend_from_slice(&3_u32.to_le_bytes());
    bytes.extend_from_slice(&0_u64.to_le_bytes());
    bytes.extend_from_slice(&1_u64.to_le_bytes());
    bytes.extend_from_slice(&(key.len() as u64).to_le_bytes());
    bytes.extend_from_slice(key.as_bytes());
    bytes.extend_from_slice(&8_u32.to_le_bytes());
    bytes.extend_from_slice(&(template.len() as u64).to_le_bytes());
    bytes.extend_from_slice(template.as_bytes());
    bytes
}

/// Put a model in the test library with the given primary file and metadata.
fn save_library_model(state: &AppState, model_id: &str, file: (&str, Vec<u8>), metadata: Value) {
    let directory = state.api.model_library().library_root().join(model_id);
    std::fs::create_dir_all(&directory).unwrap();
    std::fs::write(directory.join(file.0), file.1).unwrap();
    std::fs::write(
        directory.join("metadata.json"),
        serde_json::to_vec_pretty(&metadata).unwrap(),
    )
    .unwrap();
}

/// Save settings through the public API, as the editor does.
async fn save_settings(state: &AppState, model_id: &str, values: &[(&str, Value)]) {
    let mut settings = state.api.get_inference_settings(model_id).await.unwrap();
    for setting in &mut settings {
        if let Some((_, value)) = values.iter().find(|(key, _)| *key == setting.key) {
            setting.default = value.clone();
        }
    }
    state
        .api
        .update_inference_settings(model_id, settings)
        .await
        .unwrap();
}

/// A provider that records the JSON body of the one generation request it
/// gets and answers it. As Ollama, it reports `capabilities` from
/// `/api/show`.
async fn spawn_recording_engine_reporting(
    capabilities: Value,
) -> (String, tokio::sync::oneshot::Receiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sent, received) = tokio::sync::oneshot::channel();
    tokio::spawn(async move {
        let mut sent = Some(sent);
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("POST /api/show") {
                let show = json!({"capabilities": capabilities}).to_string();
                write_test_backend_response(&mut socket, StatusCode::OK, &show).await;
                continue;
            }
            let body = request.split_once("\r\n\r\n").unwrap().1;
            if let Some(sent) = sent.take() {
                let _ = sent.send(serde_json::from_str::<Value>(body).unwrap());
            }
            write_test_backend_response(
                &mut socket,
                StatusCode::OK,
                r#"{"id":"gen","choices":[]}"#,
            )
            .await;
        }
    });
    (endpoint, received)
}

async fn spawn_recording_engine() -> (String, tokio::sync::oneshot::Receiver<Value>) {
    spawn_recording_engine_reporting(json!(["completion", "thinking"])).await
}

async fn record_text_model(state: &AppState, endpoint: &str, provider: RuntimeProviderId) {
    let mut profile = pumas_library::models::RuntimeProfileConfig::default_ollama();
    profile.profile_id = RuntimeProfileId::parse("text-profile").unwrap();
    profile.provider = provider;
    profile.provider_mode = match provider {
        RuntimeProviderId::Ollama => pumas_library::models::RuntimeProviderMode::OllamaServe,
        _ => pumas_library::models::RuntimeProviderMode::LlamaCppDedicated,
    };
    profile.management_mode = pumas_library::models::RuntimeManagementMode::External;
    profile.endpoint_url = Some(RuntimeEndpointUrl::parse(endpoint).unwrap());
    profile.port = None;
    state.api.upsert_runtime_profile(profile).await.unwrap();
    let mut model = loaded_status("llm/test/thinker", "text-profile", Some("thinker"));
    model.provider = provider;
    model.endpoint_url = Some(RuntimeEndpointUrl::parse(endpoint).unwrap());
    state.api.record_served_model(model).await.unwrap();
}

async fn saved_text_model(state: &AppState) {
    save_library_model(
        state,
        "llm/test/thinker",
        (
            "thinker.gguf",
            gguf_with_template("{{ reasoning_effort }}{% if enable_thinking %}{% endif %}"),
        ),
        json!({"model_id": "llm/test/thinker", "model_type": "llm"}),
    );
    save_settings(
        state,
        "llm/test/thinker",
        &[
            ("reasoning_effort", json!("high")),
            ("temperature", json!(0.3)),
            ("top_k", json!(20)),
            ("min_p", json!(0.05)),
            ("repeat_penalty", json!(1.15)),
            ("presence_penalty", json!(0.5)),
            ("seed", json!(11)),
            ("max_tokens", json!(256)),
        ],
    )
    .await;
}

async fn sent_body(provider: RuntimeProviderId, path: &str, request: Value) -> Value {
    sent_body_reporting(provider, path, request, json!(["completion", "thinking"])).await
}

async fn sent_body_reporting(
    provider: RuntimeProviderId,
    path: &str,
    request: Value,
    capabilities: Value,
) -> Value {
    let (endpoint, received) = spawn_recording_engine_reporting(capabilities).await;
    let (_temp_dir, state) = gateway_test_state().await;
    saved_text_model(&state).await;
    record_text_model(&state, &endpoint, provider).await;
    let (status, _) = openai_proxy_json(state, path, request).await;
    assert_eq!(status, StatusCode::OK);
    tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .unwrap()
        .unwrap()
}

#[tokio::test]
async fn llama_cpp_chat_receives_saved_sampling_and_template_thinking() {
    let body = sent_body(
        RuntimeProviderId::LlamaCpp,
        "/v1/chat/completions",
        json!({"model": "thinker", "messages": [], "temperature": 0.9}),
    )
    .await;
    assert_eq!(
        body,
        json!({
            "model": "llm/test/thinker",
            "messages": [],
            // Stated by the request: it wins over the saved 0.3.
            "temperature": 0.9,
            "chat_template_kwargs": {"enable_thinking": true, "reasoning_effort": "high"},
            "top_k": 20,
            "min_p": 0.05,
            "repeat_penalty": 1.15,
            "presence_penalty": 0.5,
            "seed": 11,
            "max_tokens": 256
        })
    );
}

#[tokio::test]
async fn llama_cpp_completions_receive_sampling_without_thinking() {
    let body = sent_body(
        RuntimeProviderId::LlamaCpp,
        "/v1/completions",
        json!({"model": "thinker", "prompt": "hi", "n_predict": 4}),
    )
    .await;
    assert!(body.get("chat_template_kwargs").is_none());
    assert!(body.get("max_tokens").is_none(), "n_predict was stated");
    assert_eq!(body["temperature"], 0.3);
    assert_eq!(body["n_predict"], 4);
}

/// The body the gateway sends to Strata for `request`, after merging the
/// model's saved settings. Strata runs only as a Pumas-owned process, which
/// the proxy checks before it forwards, so this drives the gateway's merge
/// step for the served Strata model directly; the forward that follows is
/// the same for every runtime (see the llama.cpp tests above).
async fn strata_body(state: &AppState, request: Value) -> Value {
    let mut served = loaded_status("llm/test/thinker", "strata-profile", Some("thinker"));
    served.provider = RuntimeProviderId::Strata;
    served.endpoint_url = Some(RuntimeEndpointUrl::parse("http://127.0.0.1:9").unwrap());
    let mut body = request;
    apply_saved_settings(
        state,
        &served,
        OpenAiGatewayEndpoint::ChatCompletions,
        &mut body,
    )
    .await
    .unwrap();
    body
}

#[tokio::test]
async fn strata_chat_receives_saved_sampling_and_template_thinking() {
    let (_temp_dir, state) = gateway_test_state().await;
    saved_text_model(&state).await;
    let body = strata_body(
        &state,
        json!({"model": "llm/test/thinker", "messages": [], "max_completion_tokens": 32}),
    )
    .await;
    assert_eq!(
        body,
        json!({
            "model": "llm/test/thinker",
            "messages": [],
            // Stated by the request under the name Strata reads first: it
            // wins over the saved 256.
            "max_completion_tokens": 32,
            "chat_template_kwargs": {"enable_thinking": true, "reasoning_effort": "high"},
            "temperature": 0.3,
            "top_k": 20,
            "min_p": 0.05,
            "repeat_penalty": 1.15,
            "presence_penalty": 0.5,
            "seed": 11
        })
    );
}

#[tokio::test]
async fn strata_chat_receives_saved_thinking_off_and_a_stated_level_wins() {
    let (_temp_dir, state) = gateway_test_state().await;
    saved_text_model(&state).await;
    save_settings(
        &state,
        "llm/test/thinker",
        &[("reasoning_effort", json!("none"))],
    )
    .await;
    let body = strata_body(&state, json!({"messages": []})).await;
    assert_eq!(
        body["chat_template_kwargs"],
        json!({"enable_thinking": false})
    );
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    let body = strata_body(&state, json!({"messages": [], "reasoning_effort": "low"})).await;
    assert!(body.get("chat_template_kwargs").is_none(), "{body}");
    assert_eq!(body["reasoning_effort"], "low");
}

#[tokio::test]
async fn ollama_chat_receives_only_the_fields_its_openai_endpoint_takes() {
    let body = sent_body(
        RuntimeProviderId::Ollama,
        "/v1/chat/completions",
        json!({"model": "thinker", "messages": []}),
    )
    .await;
    let mut fields: Vec<&str> = body
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    fields.sort_unstable();
    assert_eq!(
        fields,
        vec![
            "max_tokens",
            "messages",
            "model",
            "presence_penalty",
            "reasoning_effort",
            "seed",
            "temperature"
        ]
    );
    assert_eq!(body["reasoning_effort"], "high");
}

#[tokio::test]
async fn ollama_gets_no_thinking_level_for_a_model_it_does_not_report_as_thinking() {
    let body = sent_body_reporting(
        RuntimeProviderId::Ollama,
        "/v1/chat/completions",
        json!({"model": "thinker", "messages": []}),
        json!(["completion"]),
    )
    .await;
    assert!(body.get("reasoning_effort").is_none(), "{body}");
    assert_eq!(body["temperature"], 0.3);
}

#[tokio::test]
async fn ollama_completions_receive_sampling_without_thinking() {
    let body = sent_body(
        RuntimeProviderId::Ollama,
        "/v1/completions",
        json!({"model": "thinker", "prompt": "hi"}),
    )
    .await;
    assert_eq!(
        body,
        json!({
            "model": "thinker",
            "prompt": "hi",
            "temperature": 0.3,
            "presence_penalty": 0.5,
            "seed": 11,
            "max_tokens": 256
        })
    );
}

/// A Transformers model folder whose own `tokenizer_config.json` template
/// switches thinking (`enable_thinking`), as Qwen3's does, with saved
/// settings.
async fn saved_transformers_model(state: &AppState) {
    save_library_model(
        state,
        "llm/test/thinker",
        ("model.safetensors", b"fixture".to_vec()),
        json!({"model_id": "llm/test/thinker", "model_type": "llm"}),
    );
    let directory = state
        .api
        .model_library()
        .library_root()
        .join("llm/test/thinker");
    std::fs::write(
        directory.join("config.json"),
        json!({"model_type": "qwen3"}).to_string(),
    )
    .unwrap();
    std::fs::write(
        directory.join("tokenizer_config.json"),
        json!({
            "chat_template": "{%- if enable_thinking is defined and enable_thinking is false %}<think>\n\n</think>{%- endif %}"
        })
        .to_string(),
    )
    .unwrap();
    // The template switches thinking on and off; it takes no effort level.
    let settings = state
        .api
        .get_inference_settings("llm/test/thinker")
        .await
        .unwrap();
    let thinking = settings
        .iter()
        .find(|setting| setting.key == "reasoning_effort")
        .unwrap();
    let levels: Vec<_> = thinking
        .constraints
        .as_ref()
        .and_then(|constraints| constraints.allowed_values.clone())
        .unwrap()
        .into_iter()
        .map(|level| level["value"].clone())
        .collect();
    assert_eq!(levels, [json!("none"), json!("on")]);
    save_settings(
        state,
        "llm/test/thinker",
        &[
            ("reasoning_effort", json!("none")),
            ("temperature", json!(0.6)),
            ("top_k", json!(0)),
            ("repetition_penalty", json!(1.05)),
            ("max_tokens", json!(256)),
        ],
    )
    .await;
}

/// The gateway merges a Tier 1 server's saved settings into the request it
/// forwards. A managed server needs a live owned session to proxy, so the
/// merge is checked where the proxy calls it.
#[tokio::test]
async fn vllm_and_sglang_chat_receive_the_saved_thinking_and_sampling() {
    for (provider, top_k) in [
        (RuntimeProviderId::Vllm, json!(0)),
        // SGLang refuses 0 and takes -1 for every token.
        (RuntimeProviderId::Sglang, json!(-1)),
    ] {
        let (_temp_dir, state) = gateway_test_state().await;
        saved_transformers_model(&state).await;
        let mut served = loaded_status("llm/test/thinker", "text-profile", Some("thinker"));
        served.provider = provider;
        let mut body = json!({"model": "thinker", "messages": [], "max_completion_tokens": 64});
        apply_saved_settings(
            &state,
            &served,
            OpenAiGatewayEndpoint::ChatCompletions,
            &mut body,
        )
        .await
        .unwrap();
        assert_eq!(
            body,
            json!({
                "model": "thinker",
                "messages": [],
                // The caller stated its own length.
                "max_completion_tokens": 64,
                "chat_template_kwargs": {"enable_thinking": false},
                "temperature": 0.6,
                "top_k": top_k,
                "repetition_penalty": 1.05
            }),
            "{provider:?}"
        );
        // Completions take no chat template, so no thinking level.
        let mut body = json!({"model": "thinker", "prompt": "hi"});
        apply_saved_settings(
            &state,
            &served,
            OpenAiGatewayEndpoint::Completions,
            &mut body,
        )
        .await
        .unwrap();
        assert!(body.get("chat_template_kwargs").is_none(), "{body}");
        assert_eq!(body["max_tokens"], 256);
    }
}

#[tokio::test]
async fn a_template_that_became_unreadable_still_gets_sampling_but_no_thinking() {
    let (_temp_dir, state) = gateway_test_state().await;
    saved_transformers_model(&state).await;
    let directory = state
        .api
        .model_library()
        .library_root()
        .join("llm/test/thinker");
    std::fs::write(directory.join("tokenizer_config.json"), "{not json").unwrap();
    let mut served = loaded_status("llm/test/thinker", "text-profile", Some("thinker"));
    served.provider = RuntimeProviderId::Vllm;
    let mut body = json!({"model": "thinker", "messages": []});
    apply_saved_settings(
        &state,
        &served,
        OpenAiGatewayEndpoint::ChatCompletions,
        &mut body,
    )
    .await
    .unwrap();
    assert!(body.get("chat_template_kwargs").is_none(), "{body}");
    assert_eq!(body["temperature"], 0.6);
    assert_eq!(body["max_tokens"], 256);
}

#[tokio::test]
async fn an_unreadable_transformers_template_is_refused_by_the_editor_with_its_reason() {
    let (_temp_dir, state) = gateway_test_state().await;
    save_library_model(
        &state,
        "llm/test/thinker",
        ("model.safetensors", b"fixture".to_vec()),
        json!({"model_id": "llm/test/thinker", "model_type": "llm"}),
    );
    let directory = state
        .api
        .model_library()
        .library_root()
        .join("llm/test/thinker");
    std::fs::write(directory.join("tokenizer_config.json"), "{not json").unwrap();
    let error = state
        .api
        .get_inference_settings("llm/test/thinker")
        .await
        .unwrap_err()
        .to_string();
    assert!(
        error.contains("could not be read (tokenizer_config.json: not valid JSON ("),
        "{error}"
    );
}

/// The Thinking Level choices the editor offers for a model.
async fn thinking_levels(state: &AppState, model_id: &str) -> Result<Vec<Value>, String> {
    let settings = state
        .api
        .get_inference_settings(model_id)
        .await
        .map_err(|error| error.to_string())?;
    Ok(settings
        .iter()
        .find(|setting| setting.key == "reasoning_effort")
        .and_then(|setting| setting.constraints.as_ref())
        .and_then(|constraints| constraints.allowed_values.clone())
        .unwrap_or_default()
        .into_iter()
        .map(|level| level["value"].clone())
        .collect())
}

#[tokio::test]
async fn a_changed_or_repaired_transformers_template_is_read_again() {
    let (_temp_dir, state) = gateway_test_state().await;
    saved_transformers_model(&state).await;
    let template = state
        .api
        .model_library()
        .library_root()
        .join("llm/test/thinker/tokenizer_config.json");
    // A new template is read, not the kept one.
    std::fs::write(
        &template,
        json!({"chat_template": "{{ reasoning_effort }}"}).to_string(),
    )
    .unwrap();
    assert_eq!(
        thinking_levels(&state, "llm/test/thinker").await.unwrap(),
        [json!("low"), json!("medium"), json!("high")]
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = |bits| std::fs::Permissions::from_mode(bits);
        std::fs::set_permissions(&template, mode(0o000)).unwrap();
        // A privileged user reads the file whatever its mode.
        if std::fs::read(&template).is_err() {
            let error = thinking_levels(&state, "llm/test/thinker")
                .await
                .unwrap_err();
            assert!(error.contains("tokenizer_config.json: "), "{error}");
        }
        std::fs::set_permissions(&template, mode(0o644)).unwrap();
        assert_eq!(
            thinking_levels(&state, "llm/test/thinker").await.unwrap(),
            [json!("low"), json!("medium"), json!("high")]
        );
    }
}

#[tokio::test]
async fn embeddings_and_unowned_models_receive_no_saved_settings() {
    let (endpoint, received) = spawn_recording_engine().await;
    let (_temp_dir, state) = gateway_test_state().await;
    saved_text_model(&state).await;
    record_text_model(&state, &endpoint, RuntimeProviderId::LlamaCpp).await;
    let (status, _) = openai_proxy_json(
        state,
        "/v1/embeddings",
        json!({"model": "thinker", "input": "hi"}),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        received.await.unwrap(),
        json!({"model": "llm/test/thinker", "input": "hi"})
    );

    // Settings stored for other apps (no Pumas surface) are never sent.
    let (endpoint, received) = spawn_recording_engine().await;
    let (_temp_dir, state) = gateway_test_state().await;
    save_library_model(
        &state,
        "llm/test/thinker",
        // A pickle checkpoint: no runtime Pumas serves it with applies
        // saved settings.
        ("thinker.bin", b"fixture".to_vec()),
        json!({
            "model_id": "llm/test/thinker",
            "model_type": "llm",
            "inference_settings": [
                {"key": "temperature", "label": "Temperature", "param_type": "Number", "default": 0.2}
            ]
        }),
    );
    record_text_model(&state, &endpoint, RuntimeProviderId::LlamaCpp).await;
    openai_proxy_json(
        state,
        "/v1/chat/completions",
        json!({"model": "thinker", "messages": []}),
    )
    .await;
    assert_eq!(
        received.await.unwrap(),
        json!({"model": "llm/test/thinker", "messages": []})
    );
}

/// A Torch sidecar that records the image generation body and answers with
/// a typed result.
async fn spawn_recording_image_sidecar(
    response: (StatusCode, String),
) -> (String, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    spawn_image_sidecar_with_handshake(SAMPLING_HANDSHAKE, response).await
}

/// A protocol 3 sidecar whose image requests take steps and guidance.
const SAMPLING_HANDSHAKE: &str =
    r#"{"status":"ok","protocol":3,"capabilities":["image_generation","image_sampling"]}"#;

async fn spawn_image_sidecar_with_handshake(
    handshake: &'static str,
    response: (StatusCode, String),
) -> (String, tokio::sync::mpsc::UnboundedReceiver<Value>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let (sent, received) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let request = read_test_backend_request(&mut socket).await;
            if request.starts_with("GET /health") {
                write_test_backend_response(&mut socket, StatusCode::OK, handshake).await;
            } else if request.starts_with("GET /api/slots") {
                write_test_backend_response(&mut socket, StatusCode::OK, TORCH_READY_IMAGE_SLOTS)
                    .await;
            } else if request.starts_with("POST /api/images/generate") {
                let body = request.split_once("\r\n\r\n").unwrap().1;
                let _ = sent.send(serde_json::from_str::<Value>(body).unwrap());
                write_test_backend_response(&mut socket, response.0, &response.1).await;
            }
        }
    });
    (endpoint, received)
}

#[tokio::test]
async fn torch_image_receives_saved_steps_guidance_and_seed() {
    let png = test_base64(&test_png_bytes(64, 64));
    let result = json!({
        "png_base64": png,
        "seed": 5,
        "steps": 12,
        "guidance": 3.5,
        "memory_policy": "cpu",
        "duration_seconds": 0.5,
    })
    .to_string();
    let (endpoint, mut received) = spawn_recording_image_sidecar((StatusCode::OK, result)).await;
    let (_temp_dir, state) = gateway_test_state().await;
    save_library_model(
        &state,
        "image",
        ("model_index.json", b"{}".to_vec()),
        json!({"model_id": "image", "model_type": "diffusion", "task_type_primary": "text-to-image"}),
    );
    save_settings(
        &state,
        "image",
        &[
            ("num_inference_steps", json!(12)),
            ("guidance_scale", json!(3.5)),
            ("seed", json!(5)),
        ],
    )
    .await;
    record_torch_image_model(&state, &endpoint).await;

    let (status, body) = openai_proxy_json(
        state.clone(),
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 64, "height": 64}),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    assert_eq!(
        received.recv().await.unwrap(),
        json!({
            "model_id": "image",
            "prompt": "a bird",
            "width": 64,
            "height": 64,
            "seed": 5,
            "steps": 12,
            "guidance": 3.5
        })
    );

    // A seed the request states wins over the saved one.
    openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 64, "height": 64, "seed": 9}),
    )
    .await;
    assert_eq!(received.recv().await.unwrap()["seed"], 9);
}

#[tokio::test]
async fn a_torch_runtime_without_saved_sampling_refuses_with_the_reason() {
    let (endpoint, mut received) = spawn_image_sidecar_with_handshake(
        TORCH_PROTOCOL_3_HANDSHAKE,
        (StatusCode::OK, String::new()),
    )
    .await;
    let (_temp_dir, state) = gateway_test_state().await;
    save_library_model(
        &state,
        "image",
        ("model_index.json", b"{}".to_vec()),
        json!({"model_id": "image", "model_type": "diffusion", "task_type_primary": "text-to-image"}),
    );
    save_settings(&state, "image", &[("num_inference_steps", json!(8))]).await;
    record_torch_image_model(&state, &endpoint).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 64, "height": 64}),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(body["error"]["code"], "runtime_outdated");
    assert!(received.try_recv().is_err(), "nothing reached the sidecar");
}

#[tokio::test]
async fn torch_image_refusal_of_saved_guidance_names_the_setting() {
    let refusal = json!({"detail": {
        "code": "unsupported_option",
        "message": "This model's pipeline takes no guidance_scale",
        "option": "guidance"
    }})
    .to_string();
    let (endpoint, mut received) =
        spawn_recording_image_sidecar((StatusCode::BAD_REQUEST, refusal)).await;
    let (_temp_dir, state) = gateway_test_state().await;
    save_library_model(
        &state,
        "image",
        ("model_index.json", b"{}".to_vec()),
        json!({"model_id": "image", "model_type": "diffusion", "task_type_primary": "text-to-image"}),
    );
    save_settings(&state, "image", &[("guidance_scale", json!(2.0))]).await;
    record_torch_image_model(&state, &endpoint).await;
    let (status, body) = openai_proxy_json(
        state,
        "/v1/images/generations",
        json!({"model": "image", "prompt": "a bird", "width": 64, "height": 64}),
    )
    .await;
    assert_eq!(received.recv().await.unwrap()["guidance"], 2.0);
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(body["error"]["code"], "unsupported_option");
    assert!(body["error"]["message"]
        .as_str()
        .unwrap()
        .contains("Guidance Scale"));
}
