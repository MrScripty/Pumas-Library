//! The single public request grammar for `/v1/model-operations`.
//!
//! A request names a served model, its input and the output it wants. Pumas
//! resolves the operation from the selected model's current capability
//! descriptors. `capability` and `semantic_task` are optional selectors that
//! narrow resolution; they never grant runtime or model authority.
use super::{audio::Pcm, projection, types::*};
pub use crate::contract::model_operations::{Content, Input, ModalityRequest, Output, Part};

impl Output {
    fn adapter_format(self) -> Option<OutputFormat> {
        Some(match self {
            Self::Text => OutputFormat::Text,
            Self::EmbeddingsFloat32 => OutputFormat::EmbeddingsFloat32,
            Self::PngBase64 => OutputFormat::PngBase64,
            Self::Labels => OutputFormat::Labels,
            Self::Decisions => OutputFormat::Decisions,
            Self::RelevanceScores => OutputFormat::RelevanceScores,
            Self::PcmS16le => OutputFormat::PcmS16le,
            Self::PcmF32le => OutputFormat::PcmF32le,
            Self::VideoArtifact => OutputFormat::VideoArtifact,
            Self::MeshArtifact => OutputFormat::MeshArtifact,
        })
    }
    fn name(self) -> &'static str {
        match self {
            Self::Text => "text",
            Self::EmbeddingsFloat32 => "embeddings_float32",
            Self::PngBase64 => "png_base64",
            Self::Labels => "labels",
            Self::Decisions => "decisions",
            Self::RelevanceScores => "relevance_scores",
            Self::VideoArtifact => "video_artifact",
            Self::MeshArtifact => "mesh_artifact",
            Self::PcmS16le => "pcm_s16le",
            Self::PcmF32le => "pcm_f32le",
        }
    }
}
impl Input {
    fn kind(&self) -> &'static str {
        match self {
            Self::Text { .. } => "text",
            Self::TextBatch { .. } => "text_batch",
            Self::Messages { .. } => "messages",
            Self::ImageMessages { .. } => "image_messages",
            Self::Image { .. } => "image",
            Self::Audio { .. } => "audio",
            Self::ContentBatch { .. } => "content_batch",
            Self::Decision { .. } => "decision",
            Self::Rerank { .. } => "rerank",
            Self::Prompt { .. } => "prompt",
        }
    }
    fn has_image(&self) -> bool {
        match self {
            Self::Image { .. } | Self::ImageMessages { .. } => true,
            Self::ContentBatch { items } => items.iter().any(|item| {
                item.parts
                    .iter()
                    .any(|part| matches!(part, ContentPart::Image { .. }))
            }),
            Self::Messages { messages } => messages.iter().any(|message| {
                matches!(&message.content, Content::Parts(parts)
                    if parts.iter().any(|part| matches!(part, Part::Image { .. })))
            }),
            _ => false,
        }
    }
    /// The input carries an audio or video part, which only chat carries in
    /// messages (not the bare `audio` input kind, which is the transcription
    /// lane).
    fn has_chat_media_part(&self) -> bool {
        let chat_media = |part: &ContentPart| {
            matches!(part, ContentPart::Audio { .. } | ContentPart::Video { .. })
        };
        match self {
            Self::ImageMessages { messages } => messages
                .iter()
                .any(|message| message.content.iter().any(chat_media)),
            Self::ContentBatch { items } => {
                items.iter().any(|item| item.parts.iter().any(chat_media))
            }
            Self::Messages { messages } => messages.iter().any(|message| {
                matches!(&message.content, Content::Parts(parts)
                    if parts.iter().any(|part| matches!(part, Part::Audio { .. } | Part::Video { .. })))
            }),
            _ => false,
        }
    }
}
/// The fields of one audio input, part or clip, for decoding an audio file
/// into PCM in place.
pub(super) struct AudioFields<'a> {
    pub encoding: &'a mut AudioEncoding,
    pub sample_rate_hz: &'a mut u32,
    pub channels: &'a mut u16,
    pub sample_count: &'a mut u64,
    pub data_base64: &'a mut String,
}

impl AudioFields<'_> {
    /// Put decoded audio in the place of what is there.
    pub(super) fn hold(self, pcm: &Pcm) {
        use base64::{engine::general_purpose::STANDARD, Engine};
        *self.encoding = pcm.encoding.encoding();
        *self.sample_rate_hz = pcm.sample_rate_hz;
        *self.channels = pcm.channels;
        *self.sample_count = pcm.frames();
        *self.data_base64 = STANDARD.encode(&pcm.data);
    }
}

macro_rules! audio_fields {
    ($encoding:expr, $rate:expr, $channels:expr, $count:expr, $data:expr) => {
        AudioFields {
            encoding: $encoding,
            sample_rate_hz: $rate,
            channels: $channels,
            sample_count: $count,
            data_base64: $data,
        }
    };
}

fn content_audio(part: &mut ContentPart) -> Option<AudioFields<'_>> {
    match part {
        ContentPart::Audio {
            encoding,
            sample_rate_hz,
            channels,
            sample_count,
            data_base64,
        } => Some(audio_fields!(
            encoding,
            sample_rate_hz,
            channels,
            sample_count,
            data_base64
        )),
        _ => None,
    }
}

impl ModalityRequest {
    /// Every audio input, part or clip given as a file (`encoding: "file"`).
    pub(super) fn audio_files(&mut self) -> Vec<AudioFields<'_>> {
        let mut found = Vec::new();
        match &mut self.input {
            Input::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64,
            } => found.push(audio_fields!(
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64
            )),
            Input::Messages { messages } => {
                for message in messages {
                    if let Content::Parts(parts) = &mut message.content {
                        for part in parts {
                            if let Part::Audio {
                                encoding,
                                sample_rate_hz,
                                channels,
                                sample_count,
                                data_base64,
                            } = part
                            {
                                found.push(audio_fields!(
                                    encoding,
                                    sample_rate_hz,
                                    channels,
                                    sample_count,
                                    data_base64
                                ));
                            }
                        }
                    }
                }
            }
            Input::ImageMessages { messages } => {
                for message in messages {
                    found.extend(message.content.iter_mut().filter_map(content_audio));
                }
            }
            Input::ContentBatch { items } => {
                for item in items {
                    found.extend(item.parts.iter_mut().filter_map(content_audio));
                }
            }
            Input::Prompt { parts } => {
                found.extend(parts.iter_mut().filter_map(content_audio));
            }
            Input::Decision { audio, .. } => {
                for clip in audio {
                    found.push(audio_fields!(
                        &mut clip.encoding,
                        &mut clip.sample_rate_hz,
                        &mut clip.channels,
                        &mut clip.sample_count,
                        &mut clip.data_base64
                    ));
                }
            }
            Input::Text { .. }
            | Input::TextBatch { .. }
            | Input::Image { .. }
            | Input::Rerank { .. } => {}
        }
        found.retain(|fields| *fields.encoding == AudioEncoding::File);
        found
    }

    pub fn validate(&self) -> Result<(), Rejection> {
        if self.contract_version != CONTRACT_VERSION {
            return Err(Rejection::new(
                ErrorCode::UnsupportedContract,
                format!(
                    "contract_version {} is not supported; supported versions: [{}]",
                    self.contract_version, CONTRACT_VERSION
                ),
            ));
        }
        if !projection::valid_identifier(&self.request_id, 128) {
            return Err(Rejection::invalid(
                "request_id must be 1-128 ASCII letters, digits or '-', '_', '.', ':'",
            ));
        }
        if !projection::valid_model(&self.model) {
            return Err(Rejection::invalid(
                "model must be a nonempty served alias of at most 256 bytes without surrounding whitespace or control characters",
            ));
        }
        if let Some(profile) = &self.profile {
            projection::valid_profile(profile)?;
        }
        if self.stream
            && self.capability.is_some_and(|capability| {
                !capability.text_generation() && !capability.artifact_generation()
            })
        {
            return Err(Rejection::invalid(
                "stream is only supported for chat_generation, text_generation, video_generation and mesh_generation",
            ));
        }
        match &self.input {
            Input::Text { text } => valid_text("input.text", text)?,
            Input::TextBatch { texts } => {
                if texts.is_empty() {
                    return Err(Rejection::invalid("input.texts must not be empty"));
                }
                for (index, text) in texts.iter().enumerate() {
                    valid_text(&format!("input.texts[{index}]"), text)?;
                }
            }
            Input::Messages { messages } => {
                if messages.is_empty() {
                    return Err(Rejection::invalid("input.messages must not be empty"));
                }
                for (index, message) in messages.iter().enumerate() {
                    let field = format!("input.messages[{index}].content");
                    match &message.content {
                        Content::Text(text) => valid_text(&field, text)?,
                        Content::Parts(parts) => {
                            if parts.is_empty() {
                                return Err(Rejection::invalid(format!(
                                    "{field} must not be empty"
                                )));
                            }
                            for (part_index, part) in parts.iter().enumerate() {
                                let field = format!("{field}[{part_index}]");
                                match part {
                                    Part::Text { text } => valid_text(&field, text)?,
                                    Part::Image {
                                        encoding,
                                        data_base64,
                                        role,
                                    } => {
                                        no_role(&field, *role)?;
                                        valid_image(&field, encoding, data_base64)?
                                    }
                                    Part::Audio {
                                        encoding,
                                        sample_rate_hz,
                                        channels,
                                        sample_count,
                                        data_base64,
                                    } => self.validate_audio(
                                        *encoding,
                                        *sample_rate_hz,
                                        *channels,
                                        *sample_count,
                                        data_base64,
                                    )?,
                                    Part::Video {
                                        encoding,
                                        data_base64,
                                    } => valid_video(&field, *encoding, data_base64)?,
                                }
                            }
                        }
                    }
                }
            }
            Input::ImageMessages { messages } => {
                if messages.is_empty() {
                    return Err(Rejection::invalid("input.messages must not be empty"));
                }
                for (index, message) in messages.iter().enumerate() {
                    let field = format!("input.messages[{index}].content");
                    if message.content.is_empty() {
                        return Err(Rejection::invalid(format!("{field} must not be empty")));
                    }
                    for (part_index, part) in message.content.iter().enumerate() {
                        let field = format!("{field}[{part_index}]");
                        no_part_role(&field, part)?;
                        self.validate_part(&field, part)?;
                    }
                }
            }
            Input::Image {
                encoding,
                data_base64,
            } => valid_image("input", encoding, data_base64)?,
            Input::Decision {
                questions,
                images,
                audio,
                ..
            } => {
                validate_decision_questions(questions)?;
                for clip in audio {
                    self.validate_audio(
                        clip.encoding,
                        clip.sample_rate_hz,
                        clip.channels,
                        clip.sample_count,
                        &clip.data_base64,
                    )?;
                }
                for (index, image) in images.iter().enumerate() {
                    valid_image(
                        &format!("input.images[{index}]"),
                        &image.encoding,
                        &image.data_base64,
                    )?;
                }
            }
            Input::Rerank { query, documents } => {
                valid_text("input.query", query)?;
                if documents.is_empty() {
                    return Err(Rejection::invalid("input.documents must not be empty"));
                }
                for (index, document) in documents.iter().enumerate() {
                    valid_text(&format!("input.documents[{index}]"), document)?;
                }
            }
            Input::ContentBatch { items } => {
                if items.is_empty() {
                    return Err(Rejection::invalid("input.items must not be empty"));
                }
                for (index, item) in items.iter().enumerate() {
                    let field = format!("input.items[{index}].parts");
                    if item.parts.is_empty() {
                        return Err(Rejection::invalid(format!("{field} must not be empty")));
                    }
                    for (part_index, part) in item.parts.iter().enumerate() {
                        let field = format!("{field}[{part_index}]");
                        no_part_role(&field, part)?;
                        self.validate_part(&field, part)?;
                    }
                }
            }
            Input::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64,
            } => self.validate_audio(
                *encoding,
                *sample_rate_hz,
                *channels,
                *sample_count,
                data_base64,
            )?,
            Input::Prompt { parts } => {
                if parts.is_empty() {
                    return Err(Rejection::invalid("input.parts must not be empty"));
                }
                for (index, part) in parts.iter().enumerate() {
                    self.validate_part(&format!("input.parts[{index}]"), part)?;
                }
            }
        }
        Ok(())
    }
    /// Prepare only image-bearing input for bounded projection before model
    /// lookup. This validation value grants no selection or admission authority;
    /// resolve against the actual selected descriptors must still authorize it.
    pub fn image_preflight(&self) -> Result<Option<OperationRequest>, Rejection> {
        if !self.input.has_image()
            && !self.input.has_chat_media_part()
            && !matches!(self.input, Input::ContentBatch { .. })
        {
            return Ok(None);
        }
        // Generation adapters take image input through their own projection.
        if matches!(self.output, Output::VideoArtifact | Output::MeshArtifact) {
            return Ok(None);
        }
        if matches!(self.output, Output::EmbeddingsFloat32) {
            return self.multimodal_embedding_preflight().map(Some);
        }
        // Messages with audio, or an explicit chat request with any non-text
        // part, are chat over the declared primitives. Image-only messages
        // keep resolving to image_to_text, as contract v1 defines.
        let chat = self.input.has_chat_media_part()
            || self.capability == Some(Capability::ChatGeneration)
            || self.semantic_task == Some(SemanticTask::ChatGeneration);
        if chat
            && matches!(
                self.input,
                Input::Messages { .. } | Input::ImageMessages { .. }
            )
        {
            return self.chat_preflight().map(Some);
        }
        if !matches!(self.output, Output::Text) {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                format!(
                    "image input supports output \"text\", not \"{}\"",
                    self.output.name()
                ),
            ));
        }
        if self
            .semantic_task
            .is_some_and(|task| task != SemanticTask::ImageToText)
            || self
                .capability
                .is_some_and(|capability| capability != Capability::ImageToText)
        {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "image input is only accepted by image_to_text",
            ));
        }
        if self.stream {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "stream is not supported for image_to_text",
            ));
        }
        let input = self.adapter_input()?;
        let options = self
            .options
            .clone()
            .unwrap_or(OperationOptions::TextGeneration {
                max_tokens: Some(512),
                temperature: None,
                top_p: None,
                sampling: None,
            });
        let operation = self.operation(Capability::ImageToText, input, OutputFormat::Text, options);
        projection::validate_image_to_text_request(&operation)?;
        Ok(Some(operation))
    }
    fn chat_preflight(&self) -> Result<OperationRequest, Rejection> {
        if !matches!(self.output, Output::Text) {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                format!(
                    "chat over image or audio parts produces output \"text\", not \"{}\"",
                    self.output.name()
                ),
            ));
        }
        if self
            .capability
            .is_some_and(|capability| capability != Capability::ChatGeneration)
            || self
                .semantic_task
                .is_some_and(|task| task != SemanticTask::ChatGeneration)
        {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "messages with audio parts are accepted by chat_generation",
            ));
        }
        if self.stream {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "stream is not supported for messages with image or audio parts",
            ));
        }
        let input = self.adapter_input()?;
        let options = self
            .options
            .clone()
            .unwrap_or(OperationOptions::TextGeneration {
                max_tokens: None,
                temperature: None,
                top_p: None,
                sampling: None,
            });
        let operation = self.operation(
            Capability::ChatGeneration,
            input,
            OutputFormat::Text,
            options,
        );
        projection::validate_image_to_text_request(&operation)?;
        Ok(operation)
    }
    fn multimodal_embedding_preflight(&self) -> Result<OperationRequest, Rejection> {
        if self
            .semantic_task
            .is_some_and(|task| task != SemanticTask::MultimodalEmbedding)
            || self
                .capability
                .is_some_and(|capability| capability != Capability::MultimodalEmbedding)
        {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                "image embeddings use capability multimodal_embedding",
            ));
        }
        if self.stream {
            return Err(Rejection::invalid("stream is not supported for embeddings"));
        }
        if !matches!(self.input, Input::Image { .. } | Input::ContentBatch { .. }) {
            return Err(Rejection::invalid(
                "multimodal_embedding accepts input kind \"image\" or \"content_batch\"",
            ));
        }
        let options = self
            .options
            .clone()
            .unwrap_or(OperationOptions::Embeddings { dimensions: None });
        let input = self.adapter_input()?;
        Ok(self.operation(
            Capability::MultimodalEmbedding,
            input,
            OutputFormat::EmbeddingsFloat32,
            options,
        ))
    }
    /// The transport grammar of one content part; decoding happens later.
    fn validate_part(&self, field: &str, part: &ContentPart) -> Result<(), Rejection> {
        match part {
            ContentPart::Text { text } => valid_text(field, text),
            ContentPart::Image {
                encoding,
                data_base64,
                role: _,
            } => valid_image(field, encoding, data_base64),
            ContentPart::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64,
            } => self.validate_audio(
                *encoding,
                *sample_rate_hz,
                *channels,
                *sample_count,
                data_base64,
            ),
            ContentPart::Video {
                encoding,
                data_base64,
            } => valid_video(field, *encoding, data_base64),
        }
    }
    fn validate_audio(
        &self,
        encoding: AudioEncoding,
        sample_rate_hz: u32,
        channels: u16,
        sample_count: u64,
        data_base64: &str,
    ) -> Result<(), Rejection> {
        // Reuse the established PCM envelope bounds. Byte decoding remains with
        // the owned bridge; even a valid envelope is not runtime qualification.
        let operation = self.operation(
            Capability::AudioTranscription,
            OperationInput::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64: data_base64.to_owned(),
            },
            OutputFormat::Text,
            OperationOptions::Audio {
                language: None,
                max_output_tokens: None,
            },
        );
        projection::provider_request(&operation).map(|_| ())
    }
    #[cfg(test)]
    pub fn resolve(
        self,
        declarations: &[CapabilityDescriptor],
    ) -> Result<OperationRequest, Rejection> {
        self.resolve_with(declarations, &[])
    }
    /// Resolve against the served model's descriptors. A part in a modality
    /// the model declares but cannot use now is refused with that reason.
    pub fn resolve_with(
        self,
        declarations: &[CapabilityDescriptor],
        unavailable: &[UnavailableModality],
    ) -> Result<OperationRequest, Rejection> {
        let output = self.output.adapter_format().ok_or_else(|| {
            Rejection::new(
                ErrorCode::UnsupportedModality,
                format!(
                    "output \"{}\" is not produced by any capability",
                    self.output.name()
                ),
            )
        })?;
        let input = self.adapter_input()?;
        let selected: Vec<_> = declarations
            .iter()
            .filter(|descriptor| {
                self.capability
                    .is_none_or(|capability| capability == descriptor.capability)
                    && self
                        .semantic_task
                        .is_none_or(|task| task == descriptor.semantic_task)
            })
            .collect();
        let needs = input_modalities(&input);
        if let Some(entry) = unavailable
            .iter()
            .find(|entry| needs.contains(&entry.modality))
        {
            return Err(Rejection::new(
                ErrorCode::CapabilityUnavailable,
                format!(
                    "model \"{}\" cannot take {} input now: {}",
                    self.model,
                    modality_list(&[entry.modality]),
                    entry.reason
                ),
            ));
        }
        let explicit_chat = self.capability == Some(Capability::ChatGeneration)
            || self.semantic_task == Some(SemanticTask::ChatGeneration);
        let shaped: Vec<_> = selected
            .iter()
            .filter(|descriptor| {
                descriptor.output_formats.contains(&output)
                    && accepts(descriptor, &input, explicit_chat)
            })
            .collect();
        let covers = |descriptor: &CapabilityDescriptor| {
            needs
                .iter()
                .all(|m| descriptor.input_modalities.contains(m))
        };
        // A part in a modality the served model does not declare is refused
        // here, naming what it does accept. An unavailable capability keeps
        // its availability reason instead: its runtime may not have answered.
        if !shaped.is_empty()
            && shaped
                .iter()
                .all(|descriptor| descriptor.availability.available() && !covers(descriptor))
        {
            let accepted = shaped
                .iter()
                .map(|descriptor| {
                    format!(
                        "{} accepts {}",
                        capability_name(descriptor.capability),
                        modality_list(&descriptor.input_modalities)
                    )
                })
                .collect::<Vec<_>>()
                .join("; ");
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                format!(
                    "model \"{}\" cannot take this request's {} input ({accepted})",
                    self.model,
                    modality_list(&needs.iter().copied().collect::<Vec<_>>())
                ),
            ));
        }
        let candidates: Vec<_> = selected
            .iter()
            .filter(|descriptor| {
                descriptor.output_formats.contains(&output)
                    && accepts(descriptor, &input, explicit_chat)
                    && (!descriptor.availability.available() || covers(descriptor))
                    // streaming includes readiness, so false alone cannot
                    // erase a declared but unavailable text-stream operation.
                    // Nontext adapters still have no structural stream contract.
                    && (!self.stream
                        || (descriptor.capability != Capability::ImageToText
                            && (descriptor.streaming
                                || (descriptor.capability.text_generation()
                                    && !descriptor.availability.available()))))
            })
            .collect();
        let available: Vec<_> = candidates
            .iter()
            .filter(|descriptor| descriptor.availability.available())
            .collect();
        let capability = match (available.as_slice(), candidates.as_slice()) {
            ([descriptor], _) => descriptor.capability,
            // Only an edit model lists prompts without listing plain text.
            ([], [])
                if matches!(input, OperationInput::Text { .. })
                    && selected.iter().any(|descriptor| {
                        descriptor.output_formats.contains(&output)
                            && descriptor.input_formats.contains(&InputFormat::Prompt)
                    }) =>
            {
                return Err(Rejection::invalid(format!(
                    "model \"{}\" edits an image and makes none from text alone; send a prompt \
                     with a text part and the image part to edit",
                    self.model
                )))
            }
            ([], []) => {
                let what = format!(
                    "input \"{}\" with output \"{}\"{}",
                    self.input.kind(),
                    self.output.name(),
                    if self.stream { " and stream" } else { "" }
                );
                return Err(match self.capability {
                    // An explicit capability with a mismatched shape is a request error.
                    Some(capability) => Rejection::invalid(format!(
                        "{} does not accept {what}",
                        capability_name(capability)
                    )),
                    None => Rejection::new(
                        ErrorCode::UnsupportedModality,
                        format!("model \"{}\" has no capability for {what}", self.model),
                    ),
                });
            }
            ([], unavailable) => {
                let reasons = unavailable
                    .iter()
                    .map(|descriptor| {
                        format!(
                            "{}: {}",
                            capability_name(descriptor.capability),
                            descriptor.availability.reason_text()
                        )
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
                return Err(Rejection::new(
                    ErrorCode::CapabilityUnavailable,
                    format!(
                        "model \"{}\" cannot run this request now ({reasons})",
                        self.model
                    ),
                ));
            }
            (several, _) => {
                let names = several
                    .iter()
                    .map(|descriptor| capability_name(descriptor.capability))
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(Rejection::new(
                    ErrorCode::AmbiguousOperation,
                    format!(
                        "several capabilities accept this request ({names}); supply capability"
                    ),
                ));
            }
        };
        // A role is refused where the served model cannot use it: ignored, a
        // mask would edit the whole image or be taken as a second picture.
        let roles = available
            .first()
            .map_or(&[][..], |descriptor| descriptor.image_roles.as_slice());
        if let Some(role) = image_roles(&input).find(|role| !roles.contains(role)) {
            return Err(Rejection::new(
                ErrorCode::UnsupportedModality,
                format!(
                    "{} of model \"{}\" takes no image with role \"{}\"; its runtime declares {}",
                    capability_name(capability),
                    self.model,
                    role_name(role),
                    if roles.is_empty() {
                        "no image roles".to_owned()
                    } else {
                        roles
                            .iter()
                            .map(|role| role_name(*role))
                            .collect::<Vec<_>>()
                            .join(", ")
                    }
                ),
            ));
        }
        // Option shape never participates in task selection. Image size must be
        // explicit; other named adapters already define their default options.
        let options = match self.options.clone() {
            Some(options) => options,
            None => match capability {
                Capability::ChatGeneration | Capability::TextGeneration => {
                    OperationOptions::TextGeneration {
                        max_tokens: None,
                        temperature: None,
                        top_p: None,
                        sampling: None,
                    }
                }
                Capability::ImageToText => OperationOptions::TextGeneration {
                    max_tokens: Some(512),
                    temperature: None,
                    top_p: None,
                    sampling: None,
                },
                Capability::TextEmbedding | Capability::MultimodalEmbedding => {
                    OperationOptions::Embeddings { dimensions: None }
                }
                Capability::AudioTranscription | Capability::AudioClassification => {
                    OperationOptions::Audio {
                        language: None,
                        max_output_tokens: None,
                    }
                }
                Capability::Decision => OperationOptions::Decision {},
                Capability::Rerank => OperationOptions::Rerank { top_n: None },
                Capability::SpeechGeneration => OperationOptions::Speech { voice: None },
                Capability::ImageGeneration => {
                    return Err(Rejection::invalid(
                        "image_generation requires options {\"kind\":\"image_generation\",\"width\":...,\"height\":...}",
                    ))
                }
                Capability::VideoGeneration => {
                    return Err(Rejection::invalid(
                        "video_generation requires options {\"kind\":\"video_generation\",\"width\":...,\"height\":...,\"frames\":...}",
                    ))
                }
                Capability::MeshGeneration => OperationOptions::MeshGeneration {
                    seed: None,
                    resolution: None,
                    background_removal: None,
                    uv_unwrap: None,
                    texture_format: None,
                },
            },
        };
        let input = match (capability, input) {
            (Capability::ChatGeneration, OperationInput::Text { text }) => {
                OperationInput::Messages {
                    messages: vec![Message {
                        role: Role::User,
                        content: text,
                    }],
                }
            }
            (_, input) => input,
        };
        let operation = self.operation(capability, input, output, options);
        match capability {
            Capability::ImageToText => projection::validate_image_to_text_request(&operation)?,
            // Image bytes were already decoded and projected by the preflight;
            // decision images are decoded once, off the async runtime, by the handler.
            Capability::MultimodalEmbedding | Capability::Decision => {}
            // Only the shape is common to every generation runtime. The
            // selected adapter then checks the options against what its
            // runtime offers: sampling settings are Torch's to refuse, not
            // stable-diffusion.cpp's.
            Capability::VideoGeneration
            | Capability::MeshGeneration
            | Capability::ImageGeneration => projection::validate_generation_request(&operation)?,
            // Media chat was decoded and packed by `chat_preflight` under the
            // decoder permit; the handler reuses that body.
            Capability::ChatGeneration
                if matches!(operation.input, OperationInput::ImageMessages { .. }) => {}
            _ => {
                projection::provider_request(&operation)?;
            }
        }
        Ok(operation)
    }
    fn operation(
        &self,
        capability: Capability,
        input: OperationInput,
        output: OutputFormat,
        options: OperationOptions,
    ) -> OperationRequest {
        OperationRequest {
            contract_version: self.contract_version,
            request_id: self.request_id.clone(),
            model: self.model.clone(),
            profile: self.profile.clone(),
            capability,
            input,
            output,
            options,
            stream: self.stream,
        }
    }
    fn adapter_input(&self) -> Result<OperationInput, Rejection> {
        let audio_in_messages = || {
            Rejection::new(
                ErrorCode::UnsupportedModality,
                "audio parts inside messages are not supported; send audio as input kind \"audio\"",
            )
        };
        Ok(match &self.input {
            Input::Text { text } => OperationInput::Text { text: text.clone() },
            Input::TextBatch { texts } => OperationInput::TextBatch {
                texts: texts.clone(),
            },
            Input::Audio {
                encoding,
                sample_rate_hz,
                channels,
                sample_count,
                data_base64,
            } => OperationInput::Audio {
                encoding: *encoding,
                sample_rate_hz: *sample_rate_hz,
                channels: *channels,
                sample_count: *sample_count,
                data_base64: data_base64.clone(),
            },
            Input::Image {
                encoding,
                data_base64,
            } => OperationInput::Image {
                encoding: *encoding,
                data_base64: data_base64.clone(),
            },
            Input::ImageMessages { messages } => OperationInput::ImageMessages {
                messages: messages.clone(),
            },
            Input::ContentBatch { items } => OperationInput::ContentBatch {
                items: items.clone(),
            },
            Input::Decision {
                state,
                questions,
                images,
                audio,
            } => OperationInput::Decision {
                state: state.clone(),
                questions: questions.clone(),
                images: images.clone(),
                audio: audio.clone(),
            },
            Input::Rerank { query, documents } => OperationInput::Rerank {
                query: query.clone(),
                documents: documents.clone(),
            },
            Input::Prompt { parts } => OperationInput::Prompt {
                parts: parts.clone(),
            },
            Input::Messages { messages }
                if self.input.has_image() || self.input.has_chat_media_part() =>
            {
                OperationInput::ImageMessages {
                    messages: messages
                        .iter()
                        .map(|message| {
                            let content = match &message.content {
                                Content::Text(text) => {
                                    vec![ContentPart::Text { text: text.clone() }]
                                }
                                Content::Parts(parts) => parts
                                    .iter()
                                    .map(|part| match part {
                                        Part::Text { text } => {
                                            Ok(ContentPart::Text { text: text.clone() })
                                        }
                                        Part::Image {
                                            encoding,
                                            data_base64,
                                            role,
                                        } => Ok(ContentPart::Image {
                                            encoding: *encoding,
                                            data_base64: data_base64.clone(),
                                            role: *role,
                                        }),
                                        Part::Audio {
                                            encoding,
                                            sample_rate_hz,
                                            channels,
                                            sample_count,
                                            data_base64,
                                        } => Ok(ContentPart::Audio {
                                            encoding: *encoding,
                                            sample_rate_hz: *sample_rate_hz,
                                            channels: *channels,
                                            sample_count: *sample_count,
                                            data_base64: data_base64.clone(),
                                        }),
                                        Part::Video {
                                            encoding,
                                            data_base64,
                                        } => Ok(ContentPart::Video {
                                            encoding: *encoding,
                                            data_base64: data_base64.clone(),
                                        }),
                                    })
                                    .collect::<Result<Vec<_>, Rejection>>()?,
                            };
                            Ok(ImageMessage {
                                role: message.role,
                                content,
                            })
                        })
                        .collect::<Result<Vec<_>, Rejection>>()?,
                }
            }
            Input::Messages { messages } => OperationInput::Messages {
                messages: messages
                    .iter()
                    .map(|message| {
                        let content = match &message.content {
                            Content::Text(text) => text.clone(),
                            Content::Parts(parts) => {
                                let mut text = String::new();
                                for part in parts {
                                    match part {
                                        Part::Text { text: part } => text.push_str(part),
                                        _ => return Err(audio_in_messages()),
                                    }
                                }
                                text
                            }
                        };
                        Ok(Message {
                            role: message.role,
                            content,
                        })
                    })
                    .collect::<Result<Vec<_>, Rejection>>()?,
            },
        })
    }
}
/// Shape checks for decision questions. Option counts and score levels are
/// model limits enforced and reported by the decision runtime.
fn validate_decision_questions(
    questions: &std::collections::BTreeMap<String, DecisionQuestion>,
) -> Result<(), Rejection> {
    if questions.is_empty() {
        return Err(Rejection::invalid("input.questions must not be empty"));
    }
    for (id, question) in questions {
        let field = format!("input.questions.{id}");
        if id.trim().is_empty() {
            return Err(Rejection::invalid("question ids must not be blank"));
        }
        if question.instructions.is_null()
            || question
                .instructions
                .as_str()
                .is_some_and(|text| text.trim().is_empty())
        {
            return Err(Rejection::invalid(format!(
                "{field}.instructions must not be empty"
            )));
        }
        let criteria = question.criteria.as_ref();
        let valid = match question.kind {
            DecisionType::Choice => {
                criteria
                    .and_then(serde_json::Value::as_object)
                    .is_some_and(|options| {
                        !options.is_empty()
                            && options.values().all(|v| v.is_string() || v.is_null())
                    })
            }
            DecisionType::Score => criteria
                .and_then(serde_json::Value::as_array)
                .is_some_and(|levels| !levels.is_empty() && levels.iter().all(|v| v.is_string())),
            DecisionType::Noul => criteria.is_none_or(|criteria| {
                criteria.as_object().is_some_and(|object| {
                    object.iter().all(|(key, value)| {
                        matches!(key.as_str(), "true" | "false") && value.is_string()
                    })
                })
            }),
        };
        if !valid {
            return Err(Rejection::invalid(format!(
                "{field}.criteria is invalid: choice needs an object of option to description or null, score needs a list of level descriptions, noul accepts an optional object with \"true\"/\"false\" descriptions"
            )));
        }
    }
    Ok(())
}
/// The content modalities a request's input carries.
pub(super) fn input_modalities(input: &OperationInput) -> std::collections::BTreeSet<Modality> {
    let mut needs = std::collections::BTreeSet::new();
    let mut parts = |parts: &[ContentPart]| needs.extend(parts.iter().map(ContentPart::modality));
    match input {
        OperationInput::Text { .. }
        | OperationInput::TextBatch { .. }
        | OperationInput::Messages { .. }
        | OperationInput::Rerank { .. } => {
            needs.insert(Modality::Text);
        }
        OperationInput::Image { .. } => {
            needs.insert(Modality::Image);
        }
        OperationInput::Audio { .. } => {
            needs.insert(Modality::Audio);
        }
        OperationInput::ImageMessages { messages } => {
            for message in messages {
                parts(&message.content);
            }
        }
        OperationInput::ContentBatch { items } => {
            for item in items {
                parts(&item.parts);
            }
        }
        OperationInput::Prompt { parts: prompt } => parts(prompt),
        OperationInput::Decision { images, audio, .. } => {
            needs.insert(Modality::Text);
            if !images.is_empty() {
                needs.insert(Modality::Image);
            }
            if !audio.is_empty() {
                needs.insert(Modality::Audio);
            }
        }
    }
    needs
}
/// The roles of a prompt's image parts; `validate` refuses roles elsewhere.
fn image_roles(input: &OperationInput) -> impl Iterator<Item = ImageRole> + '_ {
    let parts = match input {
        OperationInput::Prompt { parts } => parts.as_slice(),
        _ => &[],
    };
    parts.iter().filter_map(|part| match part {
        ContentPart::Image { role, .. } => *role,
        _ => None,
    })
}
fn role_name(role: ImageRole) -> &'static str {
    match role {
        ImageRole::Mask => "mask",
    }
}
/// Refuse a role on an image that is content only: one in a message or an
/// embedding item.
fn no_role(field: &str, role: Option<ImageRole>) -> Result<(), Rejection> {
    match role {
        None => Ok(()),
        Some(role) => Err(Rejection::new(
            ErrorCode::UnsupportedModality,
            format!(
                "{field} is an image with role \"{}\", which only the parts of a \"prompt\" \
                 input for image_generation can have",
                role_name(role)
            ),
        )),
    }
}
fn no_part_role(field: &str, part: &ContentPart) -> Result<(), Rejection> {
    match part {
        ContentPart::Image { role, .. } => no_role(field, *role),
        _ => Ok(()),
    }
}
fn modality_list(modalities: &[Modality]) -> String {
    modalities
        .iter()
        .filter_map(|m| serde_json::to_value(m).ok()?.as_str().map(str::to_owned))
        .collect::<Vec<_>>()
        .join(", ")
}
fn capability_name(capability: Capability) -> String {
    serde_json::to_value(capability)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}
fn valid_text(field: &str, text: &str) -> Result<(), Rejection> {
    if text.trim().is_empty() {
        Err(Rejection::invalid(format!("{field} must not be blank")))
    } else {
        Ok(())
    }
}
fn valid_image(field: &str, _encoding: &ImageEncoding, data: &str) -> Result<(), Rejection> {
    // Bound the transport grammar here. Decoded image validation belongs to
    // parts before projection; this check alone grants no runtime authority.
    let padding = data.bytes().rev().take_while(|byte| *byte == b'=').count();
    if data.is_empty()
        || data.len() > MAX_BYTES
        || !data.len().is_multiple_of(4)
        || padding > 2
        || !data.as_bytes()[..data.len() - padding]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'+' | b'/'))
    {
        Err(Rejection::invalid(format!(
            "{field}.data_base64 must be nonempty standard padded base64"
        )))
    } else {
        Ok(())
    }
}
/// Transport checks of an encoded clip: canonical base64 and the container
/// signature its encoding names. The request bound limits its size. Pumas
/// never decodes or samples a clip; the serving runtime does.
fn valid_video(field: &str, encoding: VideoEncoding, data: &str) -> Result<(), Rejection> {
    use base64::Engine as _;
    let padding = data.bytes().rev().take_while(|byte| *byte == b'=').count();
    if data.is_empty()
        || !data.len().is_multiple_of(4)
        || padding > 2
        || !data.as_bytes()[..data.len() - padding]
            .iter()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(*byte, b'+' | b'/'))
    {
        return Err(Rejection::invalid(format!(
            "{field}.data_base64 must be nonempty standard padded base64"
        )));
    }
    // The final quantum must decode canonically (no stray padding bits); the
    // rest is the alphabet checked above. The clip is forwarded unchanged.
    if base64::engine::general_purpose::STANDARD
        .decode(&data[data.len() - 4..])
        .is_err()
    {
        return Err(Rejection::invalid(format!(
            "{field}.data_base64 must be canonical standard padded base64"
        )));
    }
    // The first 16 encoded bytes decode to the 12 bytes either signature needs.
    let head = base64::engine::general_purpose::STANDARD
        .decode(&data[..data.len().min(16)])
        .unwrap_or_default();
    let (name, matches) = match encoding {
        // ISO base media: the first box is `ftyp`.
        VideoEncoding::Mp4 => ("mp4", head.get(4..8) == Some(b"ftyp".as_slice())),
        // Matroska/WebM: the EBML header.
        VideoEncoding::Webm => (
            "webm",
            head.get(..4) == Some([0x1a, 0x45, 0xdf, 0xa3].as_slice()),
        ),
    };
    if !matches {
        return Err(Rejection::invalid(format!(
            "{field} is not a {name} clip: its bytes do not start with that container's signature"
        )));
    }
    Ok(())
}
fn accepts(descriptor: &CapabilityDescriptor, input: &OperationInput, explicit_chat: bool) -> bool {
    let format = match input {
        OperationInput::Text { .. } if descriptor.capability == Capability::ChatGeneration => {
            InputFormat::MessagesText
        }
        OperationInput::Text { .. } => InputFormat::Text,
        OperationInput::TextBatch { .. } => InputFormat::TextBatch,
        OperationInput::Messages { .. } => InputFormat::MessagesText,
        OperationInput::Image {
            encoding: ImageEncoding::Png,
            ..
        } => InputFormat::PngBase64,
        OperationInput::Image {
            encoding: ImageEncoding::Jpeg,
            ..
        } => InputFormat::JpegBase64,
        OperationInput::ImageMessages { messages }
            if messages.iter().any(|message| {
                message.content.iter().any(|part| {
                    matches!(part, ContentPart::Audio { .. } | ContentPart::Video { .. })
                })
            }) =>
        {
            InputFormat::MessagesMultimodal
        }
        // Chat over image parts only when the caller asks for chat; v1
        // resolves image-only messages to image_to_text.
        OperationInput::ImageMessages { .. }
            if explicit_chat && descriptor.capability == Capability::ChatGeneration =>
        {
            InputFormat::MessagesMultimodal
        }
        OperationInput::ImageMessages { .. } => InputFormat::MessagesImage,
        OperationInput::ContentBatch { .. } => InputFormat::ContentBatch,
        OperationInput::Decision { .. } => InputFormat::Decision,
        OperationInput::Rerank { .. } => InputFormat::Rerank,
        OperationInput::Prompt { .. } => InputFormat::Prompt,
        OperationInput::Audio {
            encoding: AudioEncoding::PcmS16le,
            ..
        } => InputFormat::PcmS16le,
        OperationInput::Audio {
            encoding: AudioEncoding::PcmF32le,
            ..
        } => InputFormat::PcmF32le,
        OperationInput::Audio {
            encoding: AudioEncoding::File,
            ..
        } => InputFormat::AudioFile,
    };
    descriptor.input_formats.contains(&format)
}

#[cfg(test)]
mod image_to_text_resolver_tests {
    use super::*;
    use serde_json::json;

    fn request(input: serde_json::Value) -> ModalityRequest {
        serde_json::from_value(json!({"contract_version":1,"request_id":"vision-1","model":"selected-vision","input":input,"output":"text"})).unwrap()
    }
    fn image() -> serde_json::Value {
        // Transport grammar fixture only; resolution must not decode pixels.
        json!({"kind":"image","encoding":"png","data_base64":"AA=="})
    }
    fn declaration(available: bool) -> CapabilityDescriptor {
        CapabilityDescriptor {
            capability: Capability::ImageToText,
            semantic_task: SemanticTask::ImageToText,
            input_formats: vec![
                InputFormat::PngBase64,
                InputFormat::JpegBase64,
                InputFormat::MessagesImage,
            ],
            output_formats: vec![OutputFormat::Text],
            input_modalities: vec![Modality::Text, Modality::Image],
            output_modalities: vec![Modality::Text],
            streaming: false,
            availability: if available {
                Availability::Available
            } else {
                Availability::unavailable(AvailabilityReason::RuntimeUnavailable)
            },
            option_bounds: vec![],
            voices: vec![],
            option_choices: vec![],
            image_roles: vec![],
        }
    }

    #[test]
    fn image_preflight_prepares_validation_without_decoding_or_authorizing() {
        // AA== has valid transport grammar but is not an image. The parent
        // blocking projection still must validate decoded bytes before lookup.
        let prepared = request(image()).image_preflight().unwrap().unwrap();
        assert_eq!(prepared.capability, Capability::ImageToText);
        assert!(matches!(
            prepared.options,
            OperationOptions::TextGeneration {
                max_tokens: Some(512),
                ..
            }
        ));
        assert_eq!(
            request(image()).resolve(&[]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
        for input in [
            json!({"kind":"text","text":"hello"}),
            json!({"kind":"messages","messages":[{"role":"user","content":"hello"}]}),
            json!({"kind":"audio","encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,"sample_count":1,"data_base64":"AAA="}),
        ] {
            assert!(request(input).image_preflight().unwrap().is_none());
        }
        let mixed = request(
            json!({"kind":"messages","messages":[{"role":"user","content":[{"kind":"text","text":"caption"},{"kind":"image","encoding":"jpeg","data_base64":"AA=="}]}]}),
        );
        assert!(matches!(
            mixed.image_preflight().unwrap().unwrap().input,
            OperationInput::ImageMessages { .. }
        ));
    }

    #[test]
    fn image_preflight_rejects_wrong_semantics_and_options_and_routes_audio_to_chat() {
        for (output, semantic_task, stream) in [
            (Output::PngBase64, None, false),
            (Output::Text, Some(SemanticTask::ChatGeneration), false),
            (Output::Text, Some(SemanticTask::ImageToText), true),
        ] {
            let mut r = request(image());
            r.output = output;
            r.semantic_task = semantic_task;
            r.stream = stream;
            assert_eq!(
                r.image_preflight().unwrap_err().code,
                ErrorCode::UnsupportedModality
            );
        }
        for options in [
            OperationOptions::Embeddings { dimensions: None },
            OperationOptions::TextGeneration {
                max_tokens: Some(0),
                temperature: None,
                top_p: None,
                sampling: None,
            },
        ] {
            let mut r = request(image());
            r.options = Some(options);
            assert_eq!(
                r.image_preflight().unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
        let mixed = request(
            json!({"kind":"messages","messages":[{"role":"user","content":[{"kind":"image","encoding":"png","data_base64":"AA=="},{"kind":"audio","encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,"sample_count":1,"data_base64":"AAA="}]}]}),
        );
        // Audio-bearing messages are chat (ADR 0005), never image_to_text.
        assert_eq!(
            mixed.image_preflight().unwrap().unwrap().capability,
            Capability::ChatGeneration
        );
    }

    #[test]
    fn image_resolution_requires_an_available_declared_adapter_and_defaults_tokens() {
        let r = request(image());
        r.validate().unwrap();
        let resolved = r.resolve(&[declaration(true)]).unwrap();
        assert_eq!(resolved.capability, Capability::ImageToText);
        assert!(matches!(
            resolved.options,
            OperationOptions::TextGeneration {
                max_tokens: Some(512),
                ..
            }
        ));
        assert_eq!(
            request(image()).resolve(&[]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
        assert_eq!(
            request(image())
                .resolve(&[declaration(false)])
                .unwrap_err()
                .code,
            ErrorCode::CapabilityUnavailable
        );
        let mut descriptor = declaration(true);
        descriptor.input_formats = vec![InputFormat::JpegBase64];
        assert_eq!(
            request(image()).resolve(&[descriptor]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
    }

    #[test]
    fn image_messages_preserve_roles_and_order_while_all_text_keeps_legacy_conversion() {
        let input = json!({"kind":"messages","messages":[{"role":"system","content":"Be concise"},{"role":"user","content":[{"kind":"text","text":"before"},{"kind":"image","encoding":"jpeg","data_base64":"AA=="},{"kind":"text","text":"after"}]}]});
        let resolved = request(input).resolve(&[declaration(true)]).unwrap();
        assert_eq!(
            serde_json::to_value(resolved.input).unwrap(),
            json!({"kind":"image_messages","messages":[{"role":"system","content":[{"kind":"text","text":"Be concise"}]},{"role":"user","content":[{"kind":"text","text":"before"},{"kind":"image","encoding":"jpeg","data_base64":"AA=="},{"kind":"text","text":"after"}]}]})
        );
        let text = request(
            json!({"kind":"messages","messages":[{"role":"user","content":[{"kind":"text","text":"one"},{"kind":"text","text":"two"}]}]}),
        );
        assert_eq!(
            serde_json::to_value(text.adapter_input().unwrap()).unwrap(),
            json!({"kind":"messages","messages":[{"role":"user","content":"onetwo"}]})
        );
    }

    #[test]
    fn mixed_audio_does_not_acquire_a_vision_adapter() {
        for include_image in [false, true] {
            let mut parts = vec![
                json!({"kind":"audio","encoding":"pcm_s16le","sample_rate_hz":16000,"channels":1,"sample_count":1,"data_base64":"AAA="}),
            ];
            if include_image {
                parts.push(image());
            }
            let r =
                request(json!({"kind":"messages","messages":[{"role":"user","content":parts}]}));
            r.validate().unwrap();
            assert_eq!(
                r.resolve(&[declaration(true)]).unwrap_err().code,
                ErrorCode::UnsupportedModality
            );
        }
    }

    #[test]
    fn vision_stream_wrong_hint_output_and_options_are_not_admitted_by_resolution() {
        let mut descriptor = declaration(true);
        descriptor.streaming = true; // Even an incorrect declaration cannot expand the finite contract.
        let mut streaming = request(image());
        streaming.stream = true;
        assert_eq!(
            streaming.resolve(&[descriptor]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
        let mut hint = request(image());
        hint.semantic_task = Some(SemanticTask::ChatGeneration);
        assert_eq!(
            hint.resolve(&[declaration(true)]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
        let mut output = request(image());
        output.output = Output::PngBase64;
        assert_eq!(
            output.resolve(&[declaration(true)]).unwrap_err().code,
            ErrorCode::UnsupportedModality
        );
        for options in [
            OperationOptions::Embeddings {
                dimensions: Some(4),
            },
            OperationOptions::TextGeneration {
                max_tokens: Some(0),
                temperature: None,
                top_p: None,
                sampling: None,
            },
            OperationOptions::TextGeneration {
                max_tokens: None,
                temperature: Some(f64::NAN),
                top_p: None,
                sampling: None,
            },
        ] {
            let mut r = request(image());
            r.options = Some(options);
            assert_eq!(
                r.resolve(&[declaration(true)]).unwrap_err().code,
                ErrorCode::InvalidRequest
            );
        }
    }
}

#[cfg(test)]
mod image_role_tests {
    use super::*;
    use serde_json::{json, Value};

    fn source() -> Value {
        json!({"kind":"image","encoding":"png","data_base64":"AA=="})
    }
    fn mask() -> Value {
        json!({"kind":"image","encoding":"png","data_base64":"AA==","role":"mask"})
    }
    fn text() -> Value {
        json!({"kind":"text","text":"a red door"})
    }
    fn prompt(parts: &[Value], output: &str, options: Value) -> ModalityRequest {
        serde_json::from_value(json!({
            "contract_version": 1, "request_id": "mask-1", "model": "klein",
            "input": {"kind": "prompt", "parts": parts}, "output": output, "options": options
        }))
        .unwrap()
    }
    fn image_edit(parts: &[Value]) -> ModalityRequest {
        prompt(
            parts,
            "png_base64",
            json!({"kind":"image_generation","width":64,"height":64}),
        )
    }
    fn declared(capability: Capability, image_roles: Vec<ImageRole>) -> CapabilityDescriptor {
        CapabilityDescriptor {
            capability,
            semantic_task: SemanticTask::TextToImage,
            input_formats: vec![InputFormat::Text, InputFormat::Prompt],
            output_formats: vec![match capability {
                Capability::VideoGeneration => OutputFormat::VideoArtifact,
                Capability::MeshGeneration => OutputFormat::MeshArtifact,
                _ => OutputFormat::PngBase64,
            }],
            input_modalities: vec![Modality::Text, Modality::Image],
            output_modalities: vec![],
            streaming: true,
            availability: Availability::Available,
            option_bounds: vec![],
            voices: vec![],
            option_choices: vec![],
            image_roles,
        }
    }
    fn editor() -> CapabilityDescriptor {
        declared(Capability::ImageGeneration, vec![ImageRole::Mask])
    }

    #[test]
    fn a_part_without_a_role_keeps_its_serialized_form() {
        let part: ContentPart = serde_json::from_value(source()).unwrap();
        assert_eq!(serde_json::to_value(part).unwrap(), source());
        let part: ContentPart = serde_json::from_value(mask()).unwrap();
        assert_eq!(serde_json::to_value(part).unwrap(), mask());
        assert!(serde_json::from_value::<ContentPart>(
            json!({"kind":"image","encoding":"png","data_base64":"AA==","role":"depth"})
        )
        .is_err());
        // The new fields stay out of descriptors that have nothing to say.
        let plain = serde_json::to_value(declared(Capability::ImageGeneration, vec![])).unwrap();
        assert!(plain.get("image_roles").is_none());
        assert_eq!(
            serde_json::to_value(editor()).unwrap()["image_roles"],
            json!(["mask"])
        );
    }

    #[test]
    fn a_masked_edit_resolves_where_the_model_declares_the_role() {
        let request = image_edit(&[text(), source(), mask()]);
        request.validate().unwrap();
        let operation = request.resolve(&[editor()]).unwrap();
        let OperationInput::Prompt { parts } = operation.input else {
            panic!("a prompt stays a prompt");
        };
        assert!(matches!(
            parts[2],
            ContentPart::Image {
                role: Some(ImageRole::Mask),
                ..
            }
        ));
    }

    #[test]
    fn sampling_options_reach_the_adapter_with_or_without_an_image() {
        let options = json!({"kind":"image_generation","width":64,"height":64,"steps":4});
        for parts in [vec![text()], vec![text(), source()]] {
            prompt(&parts, "png_base64", options.clone())
                .resolve(&[editor()])
                .unwrap();
        }
        let mut plain = prompt(&[text()], "png_base64", options);
        plain.input = Input::Text {
            text: "a red door".into(),
        };
        plain.resolve(&[editor()]).unwrap();
    }

    #[test]
    fn a_role_the_model_does_not_declare_is_refused() {
        let video = json!({"kind":"video_generation","width":64,"height":64,"frames":9});
        let mesh = json!({"kind":"mesh_generation"});
        for (request, capability) in [
            (
                image_edit(&[text(), source(), mask()]),
                Capability::ImageGeneration,
            ),
            (
                prompt(&[text(), source(), mask()], "video_artifact", video),
                Capability::VideoGeneration,
            ),
            (
                prompt(&[mask()], "mesh_artifact", mesh),
                Capability::MeshGeneration,
            ),
        ] {
            request.validate().unwrap();
            let refused = request
                .resolve(&[declared(capability, vec![])])
                .unwrap_err();
            assert_eq!(refused.code, ErrorCode::UnsupportedModality);
            assert!(
                refused.message.contains(
                    "takes no image with role \"mask\"; its runtime declares no image roles"
                ),
                "{}",
                refused.message
            );
        }
    }

    #[test]
    fn a_mask_needs_exactly_one_source_and_comes_alone() {
        for (parts, reason) in [
            (vec![text(), mask()], "a mask but no image to edit"),
            (
                vec![text(), source(), mask(), mask()],
                "2 images with role \"mask\"; an image takes one mask",
            ),
            (
                vec![text(), source(), source(), mask()],
                "at most one image to edit and its mask",
            ),
            (vec![source(), mask()], "text parts"),
        ] {
            let refused = image_edit(&parts).resolve(&[editor()]).unwrap_err();
            assert_eq!(refused.code, ErrorCode::InvalidRequest);
            assert!(refused.message.contains(reason), "{}", refused.message);
        }
    }

    #[test]
    fn a_role_outside_a_prompt_is_refused_before_a_model_is_chosen() {
        let message = json!([{"role":"user","content":[text(), mask()]}]);
        for (input, output) in [
            (json!({"kind":"messages","messages":message}), "text"),
            (json!({"kind":"image_messages","messages":message}), "text"),
            (
                json!({"kind":"content_batch","items":[{"parts":[mask()]}]}),
                "embeddings_float32",
            ),
        ] {
            let request: ModalityRequest = serde_json::from_value(json!({
                "contract_version": 1, "request_id": "mask-1", "model": "m",
                "input": input, "output": output
            }))
            .unwrap();
            let refused = request.validate().unwrap_err();
            assert_eq!(refused.code, ErrorCode::UnsupportedModality);
            assert!(
                refused.message.contains("is an image with role \"mask\""),
                "{}",
                refused.message
            );
        }
    }
}
