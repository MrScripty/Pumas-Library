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
            crate::access::Caller::owner(),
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
        json!({"state":"unavailable","reason":"model_task_mismatch",
            "detail":"the model's recorded task does not support this capability"})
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
        .as_chunks::<2>()
        .0
        .iter()
        .map(|s| i16::from_le_bytes(*s))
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
        crate::access::Caller::owner(),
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

    // Raw PCM carries its rate and channels as headers; no FFmpeg needed.
    let speak = |format: &str| {
        let state = state.clone();
        let body = json!({"model":"speech","input":"hi","response_format":format});
        async move {
            super::super::openai_gateway_audio::handle_audio_speech(
                State(state),
                crate::access::Caller::owner(),
                None,
                Ok(Json(body.as_object().unwrap().clone())),
            )
            .await
        }
    };
    let response = speak("pcm").await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(response.headers()[header::CONTENT_TYPE], "audio/pcm");
    assert_eq!(response.headers()["x-pumas-sample-rate"], "24000");
    assert_eq!(response.headers()["x-pumas-channels"], "1");
    let raw = to_bytes(response.into_body(), MAX_BYTES).await.unwrap();
    assert_eq!(&raw[..], [0x00, 0x40, 0x00, 0xC0]);
    if ffmpeg::available() {
        // Encoded formats go through the host's FFmpeg and decode back.
        for (format, content_type) in [
            ("mp3", "audio/mpeg"),
            ("opus", "audio/ogg"),
            ("flac", "audio/flac"),
        ] {
            let response = speak(format).await;
            assert_eq!(response.status(), StatusCode::OK, "{format}");
            assert_eq!(response.headers()[header::CONTENT_TYPE], content_type);
            let file = to_bytes(response.into_body(), MAX_BYTES).await.unwrap();
            assert!(ffmpeg::decode(&file).await.is_ok(), "{format}");
        }
    }

    for (body, reason) in [
        (
            r#"{"model":"speech","input":"hi","response_format":"wma"}"#,
            "use wav, pcm, mp3, opus, flac or aac",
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
            crate::access::Caller::owner(),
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

async fn post_form(state: Arc<AppState>, form: Vec<u8>) -> Response {
    use tower::ServiceExt;
    axum::Router::new()
        .route(
            "/v1/audio/transcriptions",
            axum::routing::post(super::super::openai_gateway_audio::handle_audio_transcriptions),
        )
        .route_layer(axum::middleware::from_fn_with_state(
            state.clone(),
            crate::access::authenticate,
        ))
        .with_state(state)
        .oneshot(
            axum::http::Request::post("/v1/audio/transcriptions")
                .header(header::CONTENT_TYPE, "multipart/form-data; boundary=b")
                .body(axum::body::Body::from(form))
                .unwrap(),
        )
        .await
        .unwrap()
}

fn form(fields: &[(&str, &[u8])]) -> Vec<u8> {
    let mut form = Vec::new();
    for (name, value) in fields {
        let disposition = if *name == "file" {
            "name=\"file\"; filename=\"clip\"\r\nContent-Type: application/octet-stream".to_owned()
        } else {
            format!("name=\"{name}\"")
        };
        form.extend_from_slice(
            format!("--b\r\nContent-Disposition: form-data; {disposition}\r\n\r\n").as_bytes(),
        );
        form.extend_from_slice(value);
        form.extend_from_slice(b"\r\n");
    }
    form.extend_from_slice(b"--b--\r\n");
    form
}

#[tokio::test]
async fn openai_transcription_route_reads_uploads_in_any_ffmpeg_format() {
    let (endpoint, seen) = spawn_torch_audio_stub(vec![
        (200, r#"{"text":"guten tag","finish_reason":"stop"}"#),
        (200, r#"{"text":"from mp3","finish_reason":"stop"}"#),
    ])
    .await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let pcm = audio::Pcm {
        encoding: audio::SampleFormat::S16le,
        sample_rate_hz: 16_000,
        channels: 1,
        data: vec![1, 0, 2, 0],
    };
    let wav = audio::write_wav(&pcm);
    let response = post_form(
        state.clone(),
        form(&[("model", b"speech"), ("language", b"de"), ("file", &wav)]),
    )
    .await;
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(json_body(response).await, json!({"text":"guten tag"}));
    let sent = seen.lock().unwrap()[0].clone();
    assert_eq!(sent["language"], "de");
    // WAV is read without FFmpeg; the runtime receives PCM.
    assert_eq!(
        sent["audio"],
        json!({"encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,"sample_count":2,"data_base64":STANDARD.encode([1, 0, 2, 0])})
    );

    // Closed form: unknown and repeated fields are refused before any runtime.
    for (fields, reason) in [
        (
            form(&[("model", b"speech"), ("prompt", b"x"), ("file", &wav)]),
            "not supported",
        ),
        (
            form(&[("model", b"speech"), ("model", b"speech"), ("file", &wav)]),
            "more than once",
        ),
        (form(&[("model", b"speech")]), "file field"),
    ] {
        let response = post_form(state.clone(), fields).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = json_body(response).await;
        assert!(
            body["error"]["message"].as_str().unwrap().contains(reason),
            "{body}"
        );
    }

    let garbage = form(&[("model", b"speech"), ("file", b"ID3\x04 not really audio")]);
    if ffmpeg::available() {
        // Any FFmpeg format: an MP3 of the same samples is decoded to PCM.
        let tone = audio::Pcm {
            data: (0..8_000_i16)
                .flat_map(|n| (n % 200 * 40).to_le_bytes())
                .collect(),
            ..pcm
        };
        let mp3 = ffmpeg::encode(&tone, ffmpeg::SpeechContainer::Mp3)
            .await
            .unwrap();
        let response =
            post_form(state.clone(), form(&[("model", b"speech"), ("file", &mp3)])).await;
        assert_eq!(response.status(), StatusCode::OK);
        let sent = seen.lock().unwrap()[1].clone();
        assert_eq!(sent["audio"]["encoding"], "pcm_s16le");
        assert_eq!(sent["audio"]["channels"], 1);
        // Data FFmpeg cannot read is refused with its reason, not admitted.
        let response = post_form(state.clone(), garbage).await;
        assert_eq!(response.status(), StatusCode::BAD_REQUEST);
        let body = json_body(response).await;
        assert_eq!(body["error"]["outcome"], "not_admitted");
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("FFmpeg could not convert"));
    } else {
        let response = post_form(state.clone(), garbage).await;
        assert_eq!(response.status(), StatusCode::SERVICE_UNAVAILABLE);
        let body = json_body(response).await;
        assert!(body["error"]["message"]
            .as_str()
            .unwrap()
            .contains("install FFmpeg"));
    }
    assert_eq!(
        seen.lock().unwrap().len(),
        if ffmpeg::available() { 2 } else { 1 }
    );
}

#[tokio::test]
async fn typed_audio_files_decode_to_pcm_before_admission() {
    let (endpoint, seen) =
        spawn_torch_audio_stub(vec![(200, r#"{"text":"hi","finish_reason":"stop"}"#)]).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let wav = audio::write_wav(&audio::Pcm {
        encoding: audio::SampleFormat::F32le,
        sample_rate_hz: 22_050,
        channels: 2,
        data: [0.5_f32, -0.5, 0.25, -0.25]
            .iter()
            .flat_map(|s| s.to_le_bytes())
            .collect(),
    });
    let mut value = audio_request();
    value["input"] = json!({"kind":"audio","encoding":"file","data_base64":STANDARD.encode(&wav)});
    let body = json_body(operation(state.clone(), value.clone()).await).await;
    assert_eq!(body["result"]["text"], "hi", "{body}");
    assert_eq!(
        seen.lock().unwrap()[0]["audio"],
        json!({"encoding":"pcm_f32le","sample_rate_hz":22050,"channels":2,"sample_count":2,
            "data_base64":STANDARD.encode([0.5_f32, -0.5, 0.25, -0.25].iter().flat_map(|s| s.to_le_bytes()).collect::<Vec<u8>>())})
    );

    // A file field that is not base64, and more files than a request may
    // carry, are refused before any decoding or runtime.
    value["input"]["data_base64"] = json!("not base64!");
    let response = operation(state.clone(), value).await;
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
    let clip = json!({"encoding":"file","data_base64":STANDARD.encode(&wav)});
    let decision = json!({"contract_version":1,"request_id":"files:1","model":"speech",
        "input":{"kind":"decision","state":"s","questions":{"q":{"type":"noul","instructions":"q"}},
            "audio":[clip, clip, clip, clip, clip]},
        "output":"decisions"});
    let response = operation(state, decision).await;
    assert_eq!(response.status(), StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(seen.lock().unwrap().len(), 1);
}

/// Makes FFmpeg open the address in it, when FFmpeg may guess the format.
fn manifest(address: &str) -> Vec<u8> {
    format!(
        r#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static" mediaPresentationDuration="PT1S" minBufferTime="PT1S" profiles="urn:mpeg:dash:profile:isoff-on-demand:2011"><Period><AdaptationSet mimeType="audio/mp4"><Representation id="1" bandwidth="1"><BaseURL>http://{address}/clip.m4a</BaseURL></Representation></AdaptationSet></Period></MPD>"#
    )
    .into_bytes()
}

#[tokio::test]
async fn a_recording_cannot_make_ffmpeg_open_an_address_or_another_file() {
    let (endpoint, seen) = spawn_torch_audio_stub(vec![]).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let canary = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = canary.local_addr().unwrap().to_string();
    let opened = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let count = opened.clone();
    tokio::spawn(async move {
        while canary.accept().await.is_ok() {
            count.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
    });
    let manifest = manifest(&address);
    let tagged = |rest: &[u8]| [&b"ID3\x04\0\0\0\0\0\0"[..], rest].concat();
    for file in [
        manifest.clone(),
        tagged(&manifest),
        tagged(&tagged(&manifest)),
        format!("#EXTM3U\n#EXTINF:1,\nhttp://{address}/a.ts\n").into_bytes(),
        format!("ffconcat version 1.0\nfile http://{address}/a.wav\n").into_bytes(),
        format!("v=0\nc=IN IP4 127.0.0.1\nm=audio 9 RTP/AVP 0\na=http://{address}\n").into_bytes(),
    ] {
        let mut value = audio_request();
        value["input"] =
            json!({"kind":"audio","encoding":"file","data_base64":STANDARD.encode(&file)});
        for response in [
            operation(state.clone(), value).await,
            post_form(
                state.clone(),
                form(&[("model", b"speech"), ("file", &file)]),
            )
            .await,
        ] {
            assert!(!response.status().is_success());
        }
    }
    let opened = opened.load(std::sync::atomic::Ordering::SeqCst);
    assert_eq!(opened, 0, "FFmpeg opened the address in a recording");
    assert!(seen.lock().unwrap().is_empty());
}

/// Whether the file is readable is said only of a request that could run.
#[tokio::test]
async fn no_recording_is_opened_for_a_model_that_would_refuse_it() {
    let file = b"not audio of any kind";
    let (endpoint, _) = spawn_torch_audio_stub(vec![]).await;
    let (_root, state) = torch_audio_state(&endpoint, "audio").await;
    let upload = |model: &'static [u8]| form(&[("model", model), ("file", file)]);
    let code = |body: &Value| body["error"]["code"].as_str().unwrap().to_owned();
    let mut value = audio_request();
    value["input"] = json!({"kind":"audio","encoding":"file","data_base64":STANDARD.encode(file)});

    let body = json_body(post_form(state.clone(), upload(b"speech")).await).await;
    assert_eq!(code(&body), "invalid_request", "{body}");
    let body = json_body(operation(state.clone(), value.clone()).await).await;
    assert_eq!(code(&body), "invalid_request", "{body}");

    let body = json_body(post_form(state.clone(), upload(b"absent")).await).await;
    assert_eq!(code(&body), "model_not_found", "{body}");
    value["model"] = json!("absent");
    let body = json_body(operation(state.clone(), value.clone()).await).await;
    assert_eq!(code(&body), "model_not_found", "{body}");

    // A model that speaks takes no recording.
    let (endpoint, _) = spawn_torch_speech_stub(float_speech(&[0.0], 24_000)).await;
    let (_root, state) = torch_audio_state(&endpoint, "text-to-speech").await;
    value["model"] = json!("speech");
    for response in [
        post_form(state.clone(), upload(b"speech")).await,
        operation(state.clone(), value).await,
    ] {
        let body = json_body(response).await;
        assert!(
            !matches!(code(&body).as_str(), "invalid_request" | "model_not_found"),
            "{body}"
        );
        let reason = body["error"]["message"].as_str().unwrap();
        assert!(!reason.contains("audio must be"), "{body}");
    }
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
        None,
        RpcOperation::Run,
        &json!({"request": speech_request("pcm_f32le")}),
    )
    .await;
    assert_eq!(result["request_id"], "speak:1");
    assert_eq!(result["result"]["kind"], "audio");
    let refused = rpc(state.clone(), None, RpcOperation::Run, &json!({})).await;
    assert_eq!(refused["error"]["code"], "invalid_request");
    // A JSON-RPC reply cannot carry streamed events, so streaming is refused
    // before any provider sees the request.
    let mut streamed = speech_request("pcm_f32le");
    streamed["stream"] = json!(true);
    let refused = rpc(
        state.clone(),
        None,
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
    let served = rpc(state.clone(), None, RpcOperation::ServedModels, &json!({})).await;
    assert_eq!(served["models"][0]["model"], "speech");
    let caps = rpc(
        state,
        None,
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
            unavailable: vec![],
            input: input.to_vec(),
            output: output.to_vec(),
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
    // ONNX has no speech adapter.
    let mut onnx = facts(false, None, &audio_model);
    onnx.provider = RuntimeProviderId::OnnxRuntime;
    assert_eq!(
        speech_reason(onnx),
        Some(AvailabilityReason::UnsupportedAdapter)
    );
}

#[test]
fn video_and_speech_follow_the_runtime_manifest() {
    use super::video_reason;
    // A runtime whose manifest lacks video generation has no adapter for it.
    assert_eq!(
        video_reason(false, true, true, true),
        Some(AvailabilityReason::UnsupportedAdapter)
    );
    assert_eq!(
        video_reason(true, false, true, true),
        Some(AvailabilityReason::ModelTaskMismatch)
    );
    assert_eq!(
        video_reason(true, true, true, false),
        Some(AvailabilityReason::RuntimeUnavailable)
    );
    assert_eq!(video_reason(true, true, true, true), None);
    // The built-in manifests: only runtimes with a speech path declare it.
    let registry = pumas_library::ProviderRegistry::builtin();
    for (provider, speaks) in [
        (RuntimeProviderId::Torch, true),
        (RuntimeProviderId::LlamaCpp, true),
        (RuntimeProviderId::OnnxRuntime, false),
        (RuntimeProviderId::Strata, false),
    ] {
        let behavior = registry.get(provider).unwrap();
        for task in [
            pumas_library::ServingTask::SpeechGeneration,
            pumas_library::ServingTask::SpeechRecognition,
        ] {
            assert_eq!(behavior.supports_serving_task(task), speaks, "{provider:?}");
        }
    }
}
