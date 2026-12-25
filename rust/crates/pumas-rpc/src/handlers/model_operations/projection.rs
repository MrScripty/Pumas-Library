use super::types::*;
use pumas_library::models::RuntimeProviderId;
use serde_json::{json, Value};

/// Bound on a requested voice name; runtimes report voices as short labels.
const MAX_VOICE_BYTES: usize = 128;

/// Closed typed admission precedes every provider-facing effect.
pub fn provider_request(request: &OperationRequest) -> Result<Value, Rejection> {
    if request.contract_version != CONTRACT_VERSION {
        return Err(ErrorCode::UnsupportedContract.into());
    }
    if !valid_identifier(&request.request_id, 128) {
        return Err(Rejection::invalid(
            "request_id must be 1-128 ASCII letters, digits or '-', '_', '.', ':'",
        ));
    }
    if !valid_model(&request.model) {
        return Err(Rejection::invalid("model is not a valid served alias"));
    }
    if let Some(profile) = &request.profile {
        valid_profile(profile)?;
    }
    if request.stream && !request.capability.text_generation() {
        return Err(Rejection::invalid(
            "stream is only supported for chat_generation and text_generation",
        ));
    }
    if request.capability == Capability::ImageToText {
        validate_image_to_text_request(request)?;
    }
    let mut body = json!({"model": request.model});
    match (
        &request.capability,
        &request.input,
        &request.options,
        request.output,
    ) {
        (
            Capability::ChatGeneration,
            OperationInput::Messages { messages },
            OperationOptions::TextGeneration { .. },
            OutputFormat::Text,
        ) => {
            if messages.is_empty() {
                return Err(Rejection::invalid("input.messages must not be empty"));
            }
            if let Some(index) = messages.iter().position(|m| m.content.trim().is_empty()) {
                return Err(Rejection::invalid(format!(
                    "input.messages[{index}].content must not be blank"
                )));
            }
            body["messages"] = json!(messages
                .iter()
                .map(|m| json!({"role":m.role,"content":m.content}))
                .collect::<Vec<_>>());
        }
        (
            Capability::ImageToText,
            OperationInput::Image { .. } | OperationInput::ImageMessages { .. },
            OperationOptions::TextGeneration { .. },
            OutputFormat::Text,
        ) => {
            body["messages"] = super::parts::provider_messages(&request.input)?;
        }
        // Chat over messages with non-text parts: every primitive the
        // served model declares, packed by the shared chat encoder.
        (
            Capability::ChatGeneration,
            OperationInput::ImageMessages { .. },
            OperationOptions::TextGeneration { .. },
            OutputFormat::Text,
        ) => {
            body["messages"] = super::parts::provider_messages(&request.input)?;
        }
        (
            Capability::TextGeneration,
            OperationInput::Text { text },
            OperationOptions::TextGeneration { .. },
            OutputFormat::Text,
        ) if !text.trim().is_empty() => body["prompt"] = json!(text),
        (
            Capability::TextEmbedding,
            OperationInput::Text { text },
            OperationOptions::Embeddings { dimensions },
            OutputFormat::EmbeddingsFloat32,
        ) => {
            validate_embedding(&[text.as_str()], *dimensions)?;
            body["input"] = json!(text);
        }
        (
            Capability::TextEmbedding,
            OperationInput::TextBatch { texts },
            OperationOptions::Embeddings { dimensions },
            OutputFormat::EmbeddingsFloat32,
        ) => {
            validate_embedding(
                &texts.iter().map(String::as_str).collect::<Vec<_>>(),
                *dimensions,
            )?;
            body["input"] = json!(texts);
        }
        (
            Capability::Decision,
            OperationInput::Decision {
                state,
                questions,
                images,
                audio,
            },
            OperationOptions::Decision {},
            OutputFormat::Decisions,
        ) => {
            body["state"] = state.clone();
            body["questions"] = json!(questions);
            if !images.is_empty() {
                body["images"] = json!(super::parts::decision_images(images)?);
            }
            if !audio.is_empty() {
                body["files"] = json!(super::parts::decision_files(audio)?);
            }
        }
        (
            Capability::Rerank,
            OperationInput::Rerank { query, documents },
            OperationOptions::Rerank { top_n },
            OutputFormat::RelevanceScores,
        ) => {
            if query.trim().is_empty() {
                return Err(Rejection::invalid("input.query must not be blank"));
            }
            if documents.is_empty() {
                return Err(Rejection::invalid("input.documents must not be empty"));
            }
            if let Some(index) = documents.iter().position(|d| d.trim().is_empty()) {
                return Err(Rejection::invalid(format!(
                    "input.documents[{index}] must not be blank"
                )));
            }
            if *top_n == Some(0) {
                return Err(Rejection::invalid("options.top_n must be at least 1"));
            }
            body["query"] = json!(query);
            body["documents"] = json!(documents);
            // Always ask for every score; `top_n` is applied to the checked result.
            body["top_n"] = json!(documents.len());
        }
        (
            Capability::MultimodalEmbedding,
            OperationInput::Image { .. } | OperationInput::ContentBatch { .. },
            OperationOptions::Embeddings { dimensions },
            OutputFormat::EmbeddingsFloat32,
        ) => {
            if *dimensions == Some(0) {
                return Err(Rejection::invalid("options.dimensions must be at least 1"));
            }
            body["input"] = super::parts::embedding_items(&request.input)?;
        }
        (
            Capability::ImageGeneration,
            OperationInput::Text { .. } | OperationInput::Prompt { .. },
            OperationOptions::ImageGeneration {
                width,
                height,
                seed,
                steps,
                guidance,
                sampling_method,
                scheduler,
                // Travels with the image it applies to (`torch_image::edit`).
                strength: _,
            },
            OutputFormat::PngBase64,
        ) => {
            if steps.is_some()
                || guidance.is_some()
                || sampling_method.is_some()
                || scheduler.is_some()
            {
                return Err(Rejection::invalid(
                    "this image runtime takes only width, height, seed and, with an image to \
                     edit, strength; omit steps, guidance, sampling_method and scheduler",
                ));
            }
            body["prompt"] = json!(super::parts::image_prompt(&request.input)?.text);
            body["width"] = json!(width);
            body["height"] = json!(height);
            body["seed"] = json!(seed);
            super::super::openai_gateway_images::parse(&body).map_err(Rejection::invalid)?;
        }
        (
            Capability::AudioTranscription | Capability::AudioClassification,
            OperationInput::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64,
            },
            OperationOptions::Audio {
                language,
                max_output_tokens,
            },
            output,
        ) => {
            if !matches!(
                (request.capability, output),
                (Capability::AudioTranscription, OutputFormat::Text)
                    | (Capability::AudioClassification, OutputFormat::Labels)
            ) {
                return Err(Rejection::invalid(
                    "audio_transcription produces text and audio_classification produces labels",
                ));
            }
            let bytes_per_sample = match encoding {
                AudioEncoding::PcmS16le => 2,
                AudioEncoding::PcmF32le => 4,
                AudioEncoding::File => {
                    return Err(Rejection::invalid(
                        "audio files are decoded to PCM before they reach a runtime",
                    ))
                }
            };
            let declared_bytes = sample_count
                .checked_mul(u64::from(*channels))
                .and_then(|n| n.checked_mul(bytes_per_sample));
            if !(8000..=192000).contains(sample_rate_hz)
                || !matches!(channels, 1 | 2)
                || *sample_count == 0
                || *sample_count > u64::from(*sample_rate_hz) * 30
                || data_base64.is_empty()
                || declared_bytes.is_none_or(|n| n > MAX_BYTES as u64)
            {
                return Err(Rejection::invalid(
                    "audio input requires 8000-192000 Hz, 1 or 2 channels, 1 to 30 seconds of samples and nonempty data",
                ));
            }
            if max_output_tokens.is_some_and(|tokens| tokens != super::AUDIO_MAX_OUTPUT_TOKENS) {
                return Err(Rejection::invalid(format!(
                    "options.max_output_tokens must be omitted or {}: the transcription adapter generates up to that fixed bound",
                    super::AUDIO_MAX_OUTPUT_TOKENS
                )));
            }
            // The Torch sidecar decodes, downmixes and resamples the PCM.
            return Ok(json!({
                "audio": {
                    "encoding": encoding,
                    "sample_rate_hz": sample_rate_hz,
                    "channels": channels,
                    "sample_count": sample_count,
                    "data_base64": data_base64,
                },
                "language": language.map_or_else(|| json!("en"), |language| json!(language)),
            }));
        }
        (
            Capability::SpeechGeneration,
            OperationInput::Text { text },
            OperationOptions::Speech { voice },
            OutputFormat::PcmS16le | OutputFormat::PcmF32le,
        ) => {
            if text.trim().is_empty() {
                return Err(Rejection::invalid("input.text must not be blank"));
            }
            if let Some(voice) = voice {
                if voice.is_empty()
                    || voice.len() > MAX_VOICE_BYTES
                    || voice.trim() != voice
                    || voice.chars().any(char::is_control)
                {
                    return Err(Rejection::invalid(format!(
                        "options.voice must be a voice name of 1-{MAX_VOICE_BYTES} bytes \
                         without surrounding whitespace or control characters; the \
                         capability descriptor lists the voices"
                    )));
                }
            }
            // The speech adapter owns the provider request; this is its
            // validated input.
            return Ok(json!({"input": text, "voice": voice}));
        }
        (Capability::TextGeneration, OperationInput::Text { .. }, _, OutputFormat::Text) => {
            return Err(Rejection::invalid("input.text must not be blank"));
        }
        (capability, input, options, output) => {
            return Err(Rejection::invalid(format!(
                "{} does not accept input kind {:?}, options kind {:?} and output {:?}",
                serde_json::to_value(capability).unwrap_or_default(),
                input_kind(input),
                options_kind(options),
                serde_json::to_value(output).unwrap_or_default(),
            )));
        }
    }
    match request.options {
        OperationOptions::TextGeneration {
            max_tokens,
            temperature,
            top_p,
            ref sampling,
        } => {
            if max_tokens == Some(0) {
                return Err(Rejection::invalid("options.max_tokens must be at least 1"));
            }
            if temperature.is_some_and(|v| !v.is_finite() || !(0.0..=2.0).contains(&v)) {
                return Err(Rejection::invalid(
                    "options.temperature must be within 0 to 2",
                ));
            }
            if top_p.is_some_and(|v| !v.is_finite() || !(0.0..=1.0).contains(&v)) {
                return Err(Rejection::invalid("options.top_p must be within 0 to 1"));
            }
            body["stream"] = json!(request.stream);
            if let Some(v) = max_tokens
                .or_else(|| (request.capability == Capability::ImageToText).then_some(512))
            {
                body["max_tokens"] = json!(v);
            }
            if let Some(v) = temperature {
                body["temperature"] = json!(v);
            }
            if let Some(v) = top_p {
                body["top_p"] = json!(v);
            }
            if let Some(sampling) = sampling {
                let values = serde_json::to_value(sampling)
                    .map_err(|_| Rejection::invalid("options.sampling is not valid JSON"))?;
                let values = values
                    .as_object()
                    .ok_or_else(|| Rejection::invalid("options.sampling must be an object"))?;
                pumas_library::models::validate_basalt_sampling_options(values)
                    .map_err(|error| Rejection::invalid(error.to_string()))?;
                for (key, value) in values {
                    body[key] = value.clone();
                }
            }
            body["n"] = json!(1);
        }
        OperationOptions::Embeddings { dimensions } => {
            body["encoding_format"] = json!("float");
            if let Some(v) = dimensions {
                body["dimensions"] = json!(v);
            }
        }
        _ => {}
    }
    Ok(body)
}
/// Validate the finite vision contract without decoding image bytes. Resolver
/// selection uses this; the handler performs the bounded image projection once.
/// Light checks for chat over image or audio parts (`image_to_text`, or
/// `chat_generation` with part messages) before any decoding.
pub fn validate_image_to_text_request(request: &OperationRequest) -> Result<(), Rejection> {
    let media_chat = request.capability == Capability::ChatGeneration
        && matches!(request.input, OperationInput::ImageMessages { .. });
    if (request.capability != Capability::ImageToText && !media_chat)
        || request.stream
        || request.output != OutputFormat::Text
        || !matches!(
            request.input,
            OperationInput::Image { .. } | OperationInput::ImageMessages { .. }
        )
    {
        return Err(Rejection::invalid(
            "image_to_text accepts image or image_messages input, text output and no stream",
        ));
    }
    match request.options {
        OperationOptions::TextGeneration {
            max_tokens,
            temperature,
            top_p,
            ..
        } if max_tokens.is_none_or(|v| v >= 1)
            && temperature.is_none_or(|v| v.is_finite() && (0.0..=2.0).contains(&v))
            && top_p.is_none_or(|v| v.is_finite() && (0.0..=1.0).contains(&v)) =>
        {
            Ok(())
        }
        _ => Err(Rejection::invalid(
            "image_to_text options must be text_generation with max_tokens of at least 1, temperature 0-2 and top_p 0-1",
        )),
    }
}
/// Shape checks for artifact generation before any adapter sees it: the
/// options belong to the capability, sizes are positive, and the prompt has
/// the parts the capability needs. Image bytes are decoded by the adapter's
/// projection; the adapter's declared bounds are checked at admission.
pub fn validate_generation_request(request: &OperationRequest) -> Result<(), Rejection> {
    let parts: Vec<&ContentPart> = match &request.input {
        OperationInput::Prompt { parts } => parts.iter().collect(),
        _ => Vec::new(),
    };
    let count = |modality: Modality| parts.iter().filter(|p| p.modality() == modality).count();
    let masks = parts
        .iter()
        .filter(|part| {
            matches!(
                part,
                ContentPart::Image {
                    role: Some(ImageRole::Mask),
                    ..
                }
            )
        })
        .count();
    if masks > 0 && request.capability != Capability::ImageGeneration {
        return Err(Rejection::new(
            ErrorCode::UnsupportedModality,
            "an image with role \"mask\" is only accepted by image_generation",
        ));
    }
    match (request.capability, &request.options) {
        (
            Capability::VideoGeneration,
            OperationOptions::VideoGeneration {
                width,
                height,
                frames,
                fps,
                steps,
                guidance,
                ..
            },
        ) => {
            if *width == 0 || *height == 0 || *frames == 0 || *fps == Some(0) || *steps == Some(0) {
                return Err(Rejection::invalid(
                    "video_generation width, height, frames, fps and steps must be positive",
                ));
            }
            if guidance.is_some_and(|guidance| !guidance.is_finite() || guidance < 0.) {
                return Err(Rejection::invalid(
                    "video_generation guidance must be a finite number of at least 0",
                ));
            }
            match &request.input {
                OperationInput::Text { .. } => Ok(()),
                OperationInput::Prompt { .. }
                    if count(Modality::Text) >= 1
                        && count(Modality::Image) <= 1
                        && count(Modality::Text) + count(Modality::Image) == parts.len() =>
                {
                    Ok(())
                }
                _ => Err(Rejection::invalid(
                    "video_generation takes text, or a prompt of text parts and at most one image part",
                )),
            }
        }
        (Capability::ImageGeneration, OperationOptions::ImageGeneration { width, height, .. }) => {
            if *width == 0 || *height == 0 {
                return Err(Rejection::invalid(
                    "image_generation width and height must be positive",
                ));
            }
            if masks > 1 {
                return Err(Rejection::invalid(format!(
                    "the prompt has {masks} images with role \"mask\"; an image takes one mask"
                )));
            }
            if masks == 1 && count(Modality::Image) == 1 {
                return Err(Rejection::invalid(
                    "the prompt has a mask but no image to edit; add the source image as an \
                     image part without a role",
                ));
            }
            match &request.input {
                OperationInput::Text { .. } => Ok(()),
                OperationInput::Prompt { .. }
                    if count(Modality::Text) >= 1
                        && count(Modality::Image) - masks <= 1
                        && count(Modality::Text) + count(Modality::Image) == parts.len() =>
                {
                    Ok(())
                }
                _ => Err(Rejection::invalid(
                    "image_generation takes text, or a prompt of text parts, at most one image to edit and its mask",
                )),
            }
        }
        (Capability::MeshGeneration, OperationOptions::MeshGeneration { .. }) => {
            match &request.input {
                OperationInput::Image { .. } | OperationInput::Text { .. } => Ok(()),
                OperationInput::Prompt { .. }
                    if count(Modality::Image) <= 1
                        && count(Modality::Text) + count(Modality::Image) == parts.len() =>
                {
                    Ok(())
                }
                _ => Err(Rejection::invalid(
                    "mesh_generation takes an image, text, or a prompt of text parts and at most one image part",
                )),
            }
        }
        (capability, _) => Err(Rejection::invalid(format!(
            "{} options must be of kind \"{}\"",
            serde_json::to_value(capability)
                .ok()
                .and_then(|value| value.as_str().map(str::to_owned))
                .unwrap_or_default(),
            match capability {
                Capability::VideoGeneration => "video_generation",
                Capability::ImageGeneration => "image_generation",
                _ => "mesh_generation",
            }
        ))),
    }
}
pub fn valid_identifier(value: &str, max: usize) -> bool {
    !value.is_empty()
        && value.len() <= max
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b':'))
}
pub fn valid_profile(profile: &str) -> Result<(), Rejection> {
    if profile.len() > 128
        || profile.trim() != profile
        || pumas_library::models::RuntimeProfileId::parse(profile).is_err()
    {
        return Err(Rejection::invalid(
            "profile must be an exact runtime profile id of at most 128 bytes",
        ));
    }
    Ok(())
}
fn input_kind(input: &OperationInput) -> &'static str {
    match input {
        OperationInput::Text { .. } => "text",
        OperationInput::Messages { .. } => "messages",
        OperationInput::TextBatch { .. } => "text_batch",
        OperationInput::Image { .. } => "image",
        OperationInput::ImageMessages { .. } => "image_messages",
        OperationInput::Audio { .. } => "audio",
        OperationInput::ContentBatch { .. } => "content_batch",
        OperationInput::Decision { .. } => "decision",
        OperationInput::Rerank { .. } => "rerank",
        OperationInput::Prompt { .. } => "prompt",
    }
}
fn options_kind(options: &OperationOptions) -> &'static str {
    match options {
        OperationOptions::TextGeneration { .. } => "text_generation",
        OperationOptions::Embeddings { .. } => "embeddings",
        OperationOptions::ImageGeneration { .. } => "image_generation",
        OperationOptions::Audio { .. } => "audio",
        OperationOptions::Decision { .. } => "decision",
        OperationOptions::Rerank { .. } => "rerank",
        OperationOptions::VideoGeneration { .. } => "video_generation",
        OperationOptions::MeshGeneration { .. } => "mesh_generation",
        OperationOptions::Speech { .. } => "speech",
    }
}
pub fn valid_model(value: &str) -> bool {
    !value.trim().is_empty()
        && value.len() <= pumas_library::serving::MAX_GATEWAY_ALIAS_BYTES
        && value.trim() == value
        && !value.chars().any(char::is_control)
}
/// Provider-independent embedding checks. Batch, length and dimension limits
/// belong to the serving provider (the ONNX adapter checks its own).
fn validate_embedding(input: &[&str], dimensions: Option<usize>) -> Result<(), Rejection> {
    if input.is_empty() {
        return Err(Rejection::invalid("input.texts must not be empty"));
    }
    if let Some(index) = input.iter().position(|text| text.trim().is_empty()) {
        return Err(Rejection::invalid(if input.len() == 1 {
            "input.text must not be blank".to_owned()
        } else {
            format!("input.texts[{index}] must not be blank")
        }));
    }
    if dimensions == Some(0) {
        return Err(Rejection::invalid("options.dimensions must be at least 1"));
    }
    Ok(())
}

/// Validate a `/v1/systemone` response: one answer of the asked type for every
/// question, with finite probabilities. Provider extras are not forwarded.
fn decision_result(request: &OperationRequest, value: &Value) -> Option<OperationResult> {
    let OperationInput::Decision { questions, .. } = &request.input else {
        return None;
    };
    let answers = value.get("answers")?.as_object()?;
    if answers.len() != questions.len() {
        return None;
    }
    let probability = |value: &Value| {
        value
            .as_f64()
            .filter(|p| p.is_finite() && (0.0..=1.0).contains(p))
    };
    let probabilities = |value: &Value| -> Option<std::collections::BTreeMap<String, f64>> {
        value
            .as_object()?
            .iter()
            .map(|(key, p)| probability(p).map(|p| (key.clone(), p)))
            .collect()
    };
    let mut typed = std::collections::BTreeMap::new();
    for (id, question) in questions {
        let answer = answers.get(id)?;
        let answer = match question.kind {
            DecisionType::Choice => {
                if answer.get("type").and_then(Value::as_str) != Some("choice") {
                    return None;
                }
                DecisionAnswer::Choice {
                    choice: answer.get("choice")?.as_str()?.to_owned(),
                    probabilities: probabilities(answer.get("probabilities")?)?,
                    confidence: probability(answer.get("confidence")?)?,
                }
            }
            DecisionType::Score => {
                if answer.get("type").and_then(Value::as_str) != Some("score") {
                    return None;
                }
                DecisionAnswer::Score {
                    score: answer.get("score")?.as_f64().filter(|s| s.is_finite())?,
                    legend: answer
                        .get("legend")?
                        .as_object()?
                        .iter()
                        .map(|(level, text)| text.as_str().map(|t| (level.clone(), t.to_owned())))
                        .collect::<Option<_>>()?,
                    probabilities: probabilities(answer.get("probabilities")?)?,
                    confidence: probability(answer.get("confidence")?)?,
                }
            }
            DecisionType::Noul => {
                if answer.get("type").and_then(Value::as_str) != Some("noul") {
                    return None;
                }
                DecisionAnswer::Noul {
                    noul: probability(answer.get("noul")?)?,
                }
            }
        };
        typed.insert(id.clone(), answer);
    }
    Some(OperationResult::Decisions {
        answers: typed,
        input_tokens: value.pointer("/usage/input_tokens").and_then(Value::as_u64),
    })
}

/// Validate a `/v1/rerank` response: one finite score for every document,
/// each document exactly once. Results are ordered most relevant first and
/// cut to `top_n`; provider extras such as document text are not forwarded.
fn rerank_result(request: &OperationRequest, value: &Value) -> Option<OperationResult> {
    let (OperationInput::Rerank { documents, .. }, OperationOptions::Rerank { top_n }) =
        (&request.input, &request.options)
    else {
        return None;
    };
    let rows = value.get("results")?.as_array()?;
    if rows.len() != documents.len() {
        return None;
    }
    let mut seen = vec![false; documents.len()];
    let mut results = Vec::with_capacity(rows.len());
    for row in rows {
        let index = usize::try_from(row.get("index")?.as_u64()?).ok()?;
        if std::mem::replace(seen.get_mut(index)?, true) {
            return None;
        }
        let relevance_score = row
            .get("relevance_score")?
            .as_f64()
            .filter(|score| score.is_finite())?;
        results.push(RelevanceScore {
            index,
            relevance_score,
        });
    }
    // Stable: equal scores keep document order.
    results.sort_by(|a, b| {
        b.relevance_score
            .total_cmp(&a.relevance_score)
            .then(a.index.cmp(&b.index))
    });
    if let Some(top_n) = top_n {
        results.truncate(*top_n);
    }
    Some(OperationResult::RelevanceScores {
        results,
        input_tokens: value
            .pointer("/usage/prompt_tokens")
            .and_then(Value::as_u64),
    })
}

/// Matryoshka truncation for providers that ignore a requested dimension
/// (llama.cpp, Ollama): keep the leading `dimensions` values and renormalize.
/// A provider that already returned `dimensions` values is passed through; a
/// shorter vector than requested cannot be extended.
fn truncate_embedding(mut vector: Vec<f32>, dimensions: usize) -> Option<Vec<f32>> {
    if vector.len() == dimensions {
        return Some(vector);
    }
    if vector.len() < dimensions {
        return None;
    }
    vector.truncate(dimensions);
    let norm = vector
        .iter()
        .map(|value| f64::from(*value) * f64::from(*value))
        .sum::<f64>()
        .sqrt();
    if !norm.is_finite() || norm == 0.0 {
        return None;
    }
    for value in &mut vector {
        *value = (f64::from(*value) / norm) as f32;
    }
    Some(vector)
}

/// Extract only the public typed fields, validating coherence instead of forwarding provider JSON.
pub fn result(
    request: &OperationRequest,
    value: Value,
    provider: impl Into<Option<RuntimeProviderId>>,
) -> Result<OperationResult, ErrorCode> {
    let provider = provider.into();
    let invalid = ErrorCode::InvalidProviderResult;
    if value.get("error").is_some() {
        return Err(ErrorCode::ProviderFailure);
    }
    match request.capability {
        Capability::ChatGeneration | Capability::TextGeneration | Capability::ImageToText => {
            let choices = value
                .get("choices")
                .and_then(Value::as_array)
                .ok_or(invalid)?;
            if choices.len() != 1 || choices[0].get("index").and_then(Value::as_u64) != Some(0) {
                return Err(invalid);
            }
            let choice = &choices[0];
            let finish_reason: FinishReason =
                serde_json::from_value(choice.get("finish_reason").cloned().ok_or(invalid)?)
                    .map_err(|_| invalid)?;
            let text = if matches!(
                request.capability,
                Capability::ChatGeneration | Capability::ImageToText
            ) {
                let message = choice.get("message").ok_or(invalid)?;
                if message.get("role").and_then(Value::as_str) != Some("assistant")
                    || message
                        .get("tool_calls")
                        .is_some_and(|v| !v.is_null() && v.as_array().is_none_or(|a| !a.is_empty()))
                    || message.get("function_call").is_some_and(|v| !v.is_null())
                    || message.get("refusal").is_some_and(|v| !v.is_null())
                {
                    return Err(invalid);
                }
                match message.get("content") {
                    Some(Value::String(text)) => text.as_str(),
                    // Basalt uses null when generation ends without answer text.
                    Some(Value::Null)
                        if provider == Some(RuntimeProviderId::Basalt)
                            && matches!(
                                finish_reason,
                                FinishReason::Stop | FinishReason::Length
                            ) =>
                    {
                        ""
                    }
                    _ => return Err(invalid),
                }
            } else {
                choice.get("text").and_then(Value::as_str).ok_or(invalid)?
            };
            Ok(OperationResult::Text {
                text: text.to_owned(),
                finish_reason,
            })
        }
        Capability::TextEmbedding | Capability::MultimodalEmbedding => {
            let data = value.get("data").and_then(Value::as_array).ok_or(invalid)?;
            let count = match &request.input {
                OperationInput::TextBatch { texts } => texts.len(),
                OperationInput::ContentBatch { items } => items.len(),
                _ => 1,
            };
            if data.len() != count {
                return Err(invalid);
            }
            let mut vectors = Vec::new();
            let mut width = None;
            for (i, item) in data.iter().enumerate() {
                if item.get("index").and_then(Value::as_u64) != Some(i as u64) {
                    return Err(invalid);
                }
                let vector = item
                    .get("embedding")
                    .and_then(Value::as_array)
                    .ok_or(invalid)?
                    .iter()
                    .map(|v| {
                        v.as_f64()
                            .filter(|v| v.is_finite() && (*v as f32).is_finite())
                            .map(|v| v as f32)
                            .ok_or(invalid)
                    })
                    .collect::<Result<Vec<_>, _>>()?;
                // Coherence compares the provider's own widths, before any
                // requested truncation changes them.
                if vector.is_empty() || width.is_some_and(|w| w != vector.len()) {
                    return Err(invalid);
                }
                width = Some(vector.len());
                let vector = match request.options {
                    OperationOptions::Embeddings {
                        dimensions: Some(d),
                    } => truncate_embedding(vector, d).ok_or(invalid)?,
                    _ => vector,
                };
                vectors.push(vector);
            }
            Ok(OperationResult::Embeddings { vectors })
        }
        Capability::Decision => decision_result(request, &value).ok_or(invalid),
        Capability::Rerank => rerank_result(request, &value).ok_or(invalid),
        Capability::ImageGeneration => {
            let data = value.get("data").and_then(Value::as_array).ok_or(invalid)?;
            if data.len() != 1 {
                return Err(invalid);
            }
            // This envelope is produced solely by the existing Torch adapter, which validates PNG bytes and dimensions.
            let png_base64 = data[0]
                .get("b64_json")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .ok_or(invalid)?
                .to_owned();
            let seed = value
                .get("metadata")
                .and_then(|v| v.get("seed"))
                .and_then(Value::as_u64)
                .and_then(|v| u32::try_from(v).ok())
                .ok_or(invalid)?;
            Ok(OperationResult::Image {
                png_base64,
                seed: Some(seed),
            })
        }
        _ => Err(invalid),
    }
}

#[cfg(test)]
mod image_to_text_projection_tests {
    use super::*;

    fn request() -> OperationRequest {
        OperationRequest {
            contract_version: 1,
            request_id: "vision-1".into(),
            model: "selected-vision".into(),
            profile: None,
            capability: Capability::ImageToText,
            input: OperationInput::Image {
                encoding: ImageEncoding::Png,
                data_base64: "AA==".into(),
            },
            output: OutputFormat::Text,
            options: OperationOptions::TextGeneration {
                max_tokens: None,
                temperature: None,
                top_p: None,
                sampling: None,
            },
            stream: false,
        }
    }

    #[test]
    fn lightweight_vision_validation_enforces_finite_options_before_decoding() {
        let mut r = request();
        validate_image_to_text_request(&r).unwrap();
        // Only a zero length is invalid; the provider enforces its context window.
        r.options = OperationOptions::TextGeneration {
            max_tokens: Some(0),
            temperature: None,
            top_p: None,
            sampling: None,
        };
        assert_eq!(
            provider_request(&r).map_err(|rejection| rejection.code),
            Err(ErrorCode::InvalidRequest)
        );
        r.options = OperationOptions::TextGeneration {
            max_tokens: Some(u32::MAX),
            temperature: None,
            top_p: None,
            sampling: None,
        };
        validate_image_to_text_request(&r).unwrap();
        r = request();
        r.stream = true;
        assert_eq!(
            provider_request(&r).map_err(|rejection| rejection.code),
            Err(ErrorCode::InvalidRequest)
        );
        r = request();
        r.input = OperationInput::Text {
            text: "pretend image".into(),
        };
        assert_eq!(
            provider_request(&r).map_err(|rejection| rejection.code),
            Err(ErrorCode::InvalidRequest)
        );
        // The new vision token cap does not narrow existing completion options.
        r.capability = Capability::TextGeneration;
        r.options = OperationOptions::TextGeneration {
            max_tokens: Some(2049),
            temperature: None,
            top_p: None,
            sampling: None,
        };
        assert_eq!(provider_request(&r).unwrap()["max_tokens"], 2049);
    }

    #[test]
    fn vision_result_projects_finite_assistant_text_and_discards_private_fields() {
        let payload = json!({"choices":[{"index":0,"message":{"role":"assistant","content":"a small red square","private":"hidden"},"finish_reason":"stop"}],"model":"private-provider-id","usage":{"private":true}});
        assert_eq!(
            result(&request(), payload, RuntimeProviderId::LlamaCpp).unwrap(),
            OperationResult::Text {
                text: "a small red square".into(),
                finish_reason: FinishReason::Stop
            }
        );
    }

    #[test]
    fn basalt_reasoning_only_at_the_token_limit_projects_an_empty_truncation() {
        let payload = json!({"choices":[{"index":0,"message":{"role":"assistant","content":null,"reasoning_content":"thinking"},"finish_reason":"length"}]});
        assert_eq!(
            result(&request(), payload.clone(), RuntimeProviderId::Basalt).unwrap(),
            OperationResult::Text {
                text: String::new(),
                finish_reason: FinishReason::Length,
            }
        );
        assert_eq!(
            result(&request(), payload, RuntimeProviderId::LlamaCpp),
            Err(ErrorCode::InvalidProviderResult)
        );
    }

    #[test]
    fn basalt_reasoning_only_at_a_normal_stop_projects_an_empty_answer() {
        let mut request = request();
        request.capability = Capability::ChatGeneration;
        request.input = OperationInput::Text {
            text: "Think silently".into(),
        };
        let payload = json!({"choices":[{"index":0,"message":{"role":"assistant","content":null,"reasoning_content":"thinking"},"finish_reason":"stop"}]});
        assert_eq!(
            result(&request, payload.clone(), RuntimeProviderId::Basalt),
            Ok(OperationResult::Text {
                text: String::new(),
                finish_reason: FinishReason::Stop,
            })
        );
        assert_eq!(
            result(&request, payload, RuntimeProviderId::LlamaCpp),
            Err(ErrorCode::InvalidProviderResult)
        );
    }

    #[test]
    fn vision_result_rejects_tools_refusal_wrong_roles_and_open_finish_reasons() {
        for message in [
            json!({"role":"user","content":"caption"}),
            json!({"role":"assistant","content":"caption","tool_calls":[{"id":"tool"}]}),
            json!({"role":"assistant","content":"caption","function_call":{}}),
            json!({"role":"assistant","content":"caption","refusal":"refused"}),
            json!({"role":"assistant","content":[{"type":"text","text":"caption"}]}),
        ] {
            assert_eq!(
                result(
                    &request(),
                    json!({"choices":[{"index":0,"message":message,"finish_reason":"stop"}]}),
                    RuntimeProviderId::LlamaCpp
                ),
                Err(ErrorCode::InvalidProviderResult)
            );
        }
        assert_eq!(
            result(
                &request(),
                json!({"choices":[{"index":0,"message":{"role":"assistant","content":"caption"},"finish_reason":"tool_calls"}]}),
                RuntimeProviderId::LlamaCpp
            ),
            Err(ErrorCode::InvalidProviderResult)
        );
        assert_eq!(
            result(
                &request(),
                json!({"error":{},"choices":[]}),
                RuntimeProviderId::LlamaCpp
            ),
            Err(ErrorCode::ProviderFailure)
        );
    }
}
