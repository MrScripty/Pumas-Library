//! Speech output on a Torch sidecar stub, speech availability, and the
//! OpenAI-compatible speech routes projected from the typed operations.
use super::tests::{
    audio_request, json_body, operation, spawn_torch_audio_stub, torch_audio_state, SPEECH_MODEL,
};
use super::*;
use axum::{
    http::header,
    routing::{get, post},
    Router,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use serde_json::{json, Value};
use tokio::net::TcpListener;

/// A Torch sidecar stub whose one ready slot speaks. Each speech request body
/// is recorded and answered with `reply`.
async fn spawn_torch_speech_stub(reply: Value) -> (String, Arc<std::sync::Mutex<Vec<Value>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", listener.local_addr().unwrap());
    let seen = Arc::new(std::sync::Mutex::new(Vec::new()));
    let recorded = seen.clone();
    let app = Router::new()
        .route(
            "/health",
            get(|| async {
                Json(json!({"status":"ok","protocol":3,"capabilities":["image_generation","audio_transcription","speech_generation"]}))
            }),
        )
        .route(
            "/api/slots",
            get(|| async {
                Json(json!({"slots":[{"slot_id":"tts","model_name":SPEECH_MODEL,"model_path":"/fixture","device":"cpu","state":"ready","model_type":"speech-synthesis"}]}))
            }),
        )
        .route(
            "/api/audio/speech",
            post(move |Json(body): Json<Value>| {
                let recorded = recorded.clone();
                let reply = reply.clone();
                async move {
                    recorded.lock().unwrap().push(body);
                    Json(reply)
                }
            }),
        );
    tokio::spawn(async move {
        axum::serve(listener, app).await.unwrap();
    });
    (endpoint, seen)
}

fn float_speech(samples: &[f32], rate: u32) -> Value {
    let data: Vec<u8> = samples.iter().flat_map(|s| s.to_le_bytes()).collect();
    json!({"encoding":"pcm_f32le","sample_rate_hz":rate,"channels":1,"sample_count":samples.len(),"data_base64":STANDARD.encode(data)})
}

fn speech_request(output: &str) -> Value {
    json!({"contract_version":1,"request_id":"speak:1","model":"speech","input":{"kind":"text","text":"hello there"},"output":output})
}

async fn capabilities(state: Arc<AppState>) -> Value {
    json_body(
        handle_capabilities(
            State(state),
            Ok(Query(CapabilityQuery {
                model: "speech".into(),
                profile: None,
            })),
        )
        .await,
    )
    .await
}

fn descriptor<'a>(caps: &'a Value, capability: &str) -> &'a Value {
    caps["capabilities"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["capability"] == capability)
        .unwrap()
}

#[tokio::test]
async fn a_torch_speech_slot_speaks_and_does_not_transcribe() {
    let (endpoint, seen) = spawn_torch_speech_stub(float_speech(&[0.5, -1.0, 0.25], 22_050)).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let caps = capabilities(state.clone()).await;
    assert_eq!(
        caps["modalities"],
        json!({"input":["text"],"output":["audio"]})
    );
    let speech = descriptor(&caps, "speech_generation");
    assert_eq!(speech["availability"]["state"], "available", "{caps}");
    assert_eq!(speech["semantic_task"], "text_to_speech");
    assert_eq!(speech["output_formats"], json!(["pcm_s16le", "pcm_f32le"]));
    assert_eq!(speech["output_modalities"], json!(["audio"]));
    assert!(speech.get("voices").is_none(), "Torch reports no voices");
    let transcription = descriptor(&caps, "audio_transcription");
    assert_eq!(
        transcription["availability"],
        json!({"state":"unavailable","reason":"model_task_mismatch"})
    );

    // The text resolves to speech by the output it asks for; 16-bit output is
    // converted from the sidecar's float samples.
    let body = json_body(operation(state.clone(), speech_request("pcm_s16le")).await).await;
    let result = &body["result"];
    assert_eq!(result["kind"], "audio", "{body}");
    assert_eq!(result["encoding"], "pcm_s16le");
    assert_eq!(result["sample_rate_hz"], 22_050);
    assert_eq!(result["channels"], 1);
    assert_eq!(result["sample_count"], 3);
    let data = STANDARD
        .decode(result["data_base64"].as_str().unwrap())
        .unwrap();
    let samples: Vec<i16> = data
        .chunks_exact(2)
        .map(|s| i16::from_le_bytes([s[0], s[1]]))
        .collect();
    assert_eq!(samples, [16384, -32768, 8192]);
    let body = json_body(operation(state.clone(), speech_request("pcm_f32le")).await).await;
    assert_eq!(body["result"]["encoding"], "pcm_f32le");
    assert_eq!(
        body["result"]["data_base64"],
        float_speech(&[0.5, -1.0, 0.25], 22_050)["data_base64"]
    );
    assert_eq!(
        seen.lock().unwrap()[0],
        json!({"model_id": SPEECH_MODEL, "text": "hello there"})
    );

    // A voice the model does not offer is refused before the sidecar.
    let mut voiced = speech_request("pcm_s16le");
    voiced["options"] = json!({"kind":"speech","voice":"alloy"});
    let response = operation(state.clone(), voiced).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let error = json_body(response).await;
    assert!(
        error["error"]["message"]
            .as_str()
            .unwrap()
            .contains("no named voices"),
        "{error}"
    );
    assert_eq!(seen.lock().unwrap().len(), 2);

    // Blank text never reaches a provider.
    let mut blank = speech_request("pcm_s16le");
    blank["input"]["text"] = json!("   ");
    assert_eq!(
        operation(state.clone(), blank).await.status(),
        StatusCode::BAD_REQUEST
    );

    // Transcribing on a speaking slot reports why it cannot.
    let response = operation(state, audio_request()).await;
    assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
    assert!(json_body(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .contains("model_task_mismatch"));
}

#[tokio::test]
async fn out_of_range_speech_is_an_invalid_provider_result() {
    let (endpoint, _) = spawn_torch_speech_stub(float_speech(&[1.5], 16_000)).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let response = operation(state, speech_request("pcm_s16le")).await;
    assert_eq!(response.status(), StatusCode::BAD_GATEWAY);
    let error = json_body(response).await;
    assert_eq!(error["error"]["code"], "invalid_provider_result");
    assert_eq!(error["error"]["outcome"], "unknown");
}

#[tokio::test]
async fn openai_speech_route_answers_wav_from_the_typed_operation() {
    let (endpoint, _) = spawn_torch_speech_stub(float_speech(&[0.5, -0.5], 24_000)).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let response = super::super::openai_gateway_audio::handle_audio_speech(
        State(state.clone()),
        None,
        Ok(Json(
            serde_json::from_str(r#"{"model":"speech","input":"hi","response_format":"wav"}"#)
                .unwrap(),
        )),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/wav");
    let wav = to_bytes(response.into_body(), MAX_BYTES).await.unwrap();
    let pcm = audio::read_wav(&wav).unwrap();
    assert_eq!(pcm.sample_rate_hz, 24_000);
    assert_eq!(pcm.data, [0x00, 0x40, 0x00, 0xC0]);

    for (body, reason) in [
        (
            r#"{"model":"speech","input":"hi","response_format":"mp3"}"#,
            "use wav",
        ),
        (r#"{"model":"speech","input":"hi","speed":1.5}"#, "speed"),
        (
            r#"{"model":"speech","input":"hi","instructions":"x"}"#,
            "not supported",
        ),
        (
            r#"{"model":"speech","input":"hi","voice":"alloy"}"#,
            "no named voices",
        ),
    ] {
        let response = super::super::openai_gateway_audio::handle_audio_speech(
            State(state.clone()),
            None,
            Ok(Json(serde_json::from_str(body).unwrap())),
        )
        .await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST, "{body}");
        let error = json_body(response).await;
        assert!(
            error["error"]["message"].as_str().unwrap().contains(reason),
            "{error} lacks {reason}"
        );
    }
}

#[tokio::test]
async fn openai_transcription_route_reads_a_wav_upload() {
    let (endpoint, seen) = spawn_torch_audio_stub(vec![(
        200,
        r#"{"text":"guten tag","finish_reason":"stop"}"#,
    )])
    .await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let wav = audio::write_wav(&audio::Pcm {
        encoding: AudioEncoding::PcmS16le,
        sample_rate_hz: 16_000,
        channels: 1,
        data: vec![1, 0, 2, 0],
    });
    let mut form = b"--b\r\nContent-Disposition: form-data; name=\"model\"\r\n\r\nspeech\r\n--b\r\nContent-Disposition: form-data; name=\"language\"\r\n\r\nde\r\n--b\r\nContent-Disposition: form-data; name=\"file\"; filename=\"a.wav\"\r\nContent-Type: audio/wav\r\n\r\n".to_vec();
    form.extend_from_slice(&wav);
    form.extend_from_slice(b"\r\n--b--\r\n");
    let mut headers = axum::http::HeaderMap::new();
    headers.insert(
        header::CONTENT_TYPE,
        "multipart/form-data; boundary=b".parse().unwrap(),
    );
    let response = super::super::openai_gateway_audio::handle_audio_transcriptions(
        State(state.clone()),
        None,
        headers.clone(),
        Ok(Bytes::from(form.clone())),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await, json!({"text":"guten tag"}));
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!(sent["language"], "de");
    assert_eq!(
        sent["audio"],
        json!({"encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,"sample_count":2,"data_base64":STANDARD.encode([1, 0, 2, 0])})
    );

    // A compressed upload is refused with the supported format named.
    let mp3 = form
        .windows(4)
        .position(|window| window == b"RIFF")
        .unwrap();
    let mut compressed = form.clone();
    compressed[mp3..mp3 + 4].copy_from_slice(b"ID3\x04");
    let response = super::super::openai_gateway_audio::handle_audio_transcriptions(
        State(state),
        None,
        headers,
        Ok(Bytes::from(compressed)),
    )
    .await;
    assert_eq!(response.status(), StatusCode::UNSUPPORTED_MEDIA_TYPE);
    assert!(json_body(response).await["error"]["message"]
        .as_str()
        .unwrap()
        .contains("send a WAV file"));
}

#[tokio::test]
async fn model_operations_over_json_rpc_return_the_http_envelopes() {
    let (endpoint, _) = spawn_torch_speech_stub(float_speech(&[0.25], 16_000)).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    assert_eq!(
        rpc_operation("run_model_operation"),
        Some(RpcOperation::Run)
    );
    assert_eq!(rpc_operation("serve_model"), None);
    let result = rpc(
        state.clone(),
        RpcOperation::Run,
        &json!({"request": speech_request("pcm_f32le")}),
    )
    .await;
    assert_eq!(result["request_id"], "speak:1");
    assert_eq!(result["result"]["kind"], "audio");
    let refused = rpc(state.clone(), RpcOperation::Run, &json!({})).await;
    assert_eq!(refused["error"]["code"], "invalid_request");
    // A JSON-RPC reply cannot carry streamed events, so streaming is refused
    // before any provider sees the request.
    let mut streamed = speech_request("pcm_f32le");
    streamed["stream"] = json!(true);
    let refused = rpc(
        state.clone(),
        RpcOperation::Run,
        &json!({"request": streamed}),
    )
    .await;
    assert_eq!(refused["request_id"], "speak:1");
    assert_eq!(refused["error"]["outcome"], "not_admitted");
    assert!(refused["error"]["message"]
        .as_str()
        .unwrap()
        .contains("not available over JSON-RPC"));
    let served = rpc(state.clone(), RpcOperation::ServedModels, &json!({})).await;
    assert_eq!(served["models"][0]["model"], "speech");
    let caps = rpc(
        state,
        RpcOperation::Capabilities,
        &json!({"model":"speech"}),
    )
    .await;
    assert_eq!(
        descriptor(&caps, "speech_generation")["availability"]["state"],
        "available"
    );
}

fn observation(
    input: &[Modality],
    output: &[Modality],
    live: &[Modality],
) -> runtime_modalities::Observation {
    runtime_modalities::Observation {
        declared: ModalitySet {
            input: input.to_vec(),
            output: output.to_vec(),
            ..Default::default()
        },
        live: live.iter().copied().collect(),
        observed: true,
        runtime_declared: true,
        ..Default::default()
    }
}

#[test]
fn llama_cpp_speech_availability_follows_the_runtime_declaration() {
    use Modality::*;
    let facts = |speaks, task, observation| SpeechFacts {
        speaks,
        provider: RuntimeProviderId::LlamaCpp,
        audio_model: false,
        task,
        recognition_task: false,
        speech_task: false,
        torch_work: None,
        runtime_ready: true,
        observation,
    };
    let audio_model = observation(&[Text, Audio], &[Text, Audio], &[Audio]);
    let mut speaking = audio_model.clone();
    speaking.speech_live = true;
    // LFM3-Audio: no recorded task, audio in and out.
    assert_eq!(speech_reason(facts(false, None, &audio_model)), None);
    assert_eq!(
        speech_reason(facts(true, None, &audio_model)),
        Some(AvailabilityReason::RuntimeUnavailable),
        "no voices listed yet"
    );
    assert_eq!(speech_reason(facts(true, None, &speaking)), None);
    // A vision model neither takes nor produces audio.
    let vision = observation(&[Text, Image], &[Text], &[Image]);
    for speaks in [false, true] {
        assert_eq!(
            speech_reason(facts(speaks, Some("image-text-to-text"), &vision)),
            Some(AvailabilityReason::ModelTaskMismatch)
        );
    }
    // A decision model answers only decisions.
    let mut decisions = audio_model.clone();
    decisions.decisions = true;
    assert_eq!(
        speech_reason(facts(false, Some("audio-text-to-text"), &decisions)),
        Some(AvailabilityReason::ModelTaskMismatch)
    );
    // A model whose audio projector is not loaded cannot transcribe yet.
    let unloaded = observation(&[Text, Audio], &[Text], &[]);
    assert_eq!(
        speech_reason(facts(false, Some("any-to-any"), &unloaded)),
        Some(AvailabilityReason::RuntimeUnavailable)
    );
    // Ollama and ONNX have no speech adapter.
    let mut ollama = facts(false, None, &audio_model);
    ollama.provider = RuntimeProviderId::Ollama;
    assert_eq!(
        speech_reason(ollama),
        Some(AvailabilityReason::UnsupportedAdapter)
    );
}
