//! Content primitives (ADR 0005): bounded validation of text, image and audio
//! parts, and their encoding for each llama.cpp protocol (chat, embeddings,
//! systemone). No URL or path acquisition.
//!
//! Image dimensions/pixel/source limits are checked before raster decode. The
//! codec's 64 MiB allocation limit is best effort, not process/OS memory
//! containment. Audio is caller PCM whose declared format must match its
//! bytes exactly; Pumas adds a WAV header and never parses a container.
use super::types::{
    AudioClip, AudioEncoding, ContentPart, ErrorCode, ImageEncoding, ImageRole, OperationInput,
    Rejection, Role, MAX_BYTES,
};
use base64::{engine::general_purpose::STANDARD, Engine};
use image::{
    codecs::{bmp::BmpDecoder, gif::GifDecoder, png, png::PngDecoder, webp::WebPDecoder},
    metadata::Orientation,
    DynamicImage, ImageDecoder, ImageEncoder as _, ImageFormat, Limits,
};
use serde_json::{json, Value};
use std::io::Cursor;

const MAX_IMAGE_BYTES: usize = 8 * 1024 * 1024;
const MAX_TOTAL_IMAGE_BYTES: usize = 16 * 1024 * 1024;
const MAX_IMAGES: usize = 4;
const MAX_MESSAGES: usize = 128;
const MAX_PARTS: usize = 128;
const MAX_ENCODED_BYTES: usize = MAX_IMAGE_BYTES.div_ceil(3) * 4;
const MAX_TOTAL_ENCODED_BYTES: usize = MAX_TOTAL_IMAGE_BYTES.div_ceil(3) * 4 + MAX_IMAGES * 4;
const MAX_DIMENSION: u32 = 4096;
const MAX_PIXELS: u64 = 4_194_304;
const MAX_ALLOC: u64 = 64 * 1024 * 1024;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
pub(super) const MAX_AUDIO_CLIPS: usize = 4;
const MAX_AUDIO_SECONDS: u64 = 30;
const MAX_TOTAL_AUDIO_BYTES: usize = 16 * 1024 * 1024;
pub(super) const MIN_SAMPLE_RATE: u32 = 8_000;
pub(super) const MAX_SAMPLE_RATE: u32 = 192_000;
/// Decoded bytes of video a request can carry: its clips' base64 must fit the
/// request bound. Pumas sets no per-clip or duration limit of its own; clip
/// length is bounded by the served model's context, which its runtime enforces.
const MAX_TOTAL_VIDEO_BYTES: usize = MAX_BYTES / 4 * 3;

#[derive(Default)]
pub(super) struct Budget {
    images: usize,
    encoded: usize,
    source: usize,
    parts: usize,
    text: usize,
    audio_clips: usize,
    audio_bytes: usize,
}
/// A `request_limit` rejection that names the limit and the request's value.
fn limit(message: String) -> Rejection {
    Rejection::new(ErrorCode::RequestLimit, message)
}

/// The decode bounds this module enforces, advertised in `option_bounds` of
/// every image-bearing capability. They protect the decoder, not the model:
/// a model's own image budget is enforced by its provider.
pub(super) fn image_bounds(min_images: usize, messages: bool) -> Vec<super::types::OptionBound> {
    use super::types::OptionName;
    let mut bounds = vec![
        super::bound(OptionName::ImageBytes, 1., MAX_IMAGE_BYTES as f64),
        super::bound(
            OptionName::TotalImageBytes,
            1.,
            MAX_TOTAL_IMAGE_BYTES as f64,
        ),
        super::bound(OptionName::ImagePixels, 1., MAX_PIXELS as f64),
        super::bound(OptionName::ImageCount, min_images as f64, MAX_IMAGES as f64),
        super::bound(OptionName::Width, 1., f64::from(MAX_DIMENSION)),
        super::bound(OptionName::Height, 1., f64::from(MAX_DIMENSION)),
    ];
    if messages {
        bounds.extend(message_bounds());
    }
    bounds
}

/// The decode bounds of an image beside options whose width and height name
/// the output's size. The source's own per-side limit is left out, so each
/// option is described once; a source past it is refused by name.
pub(super) fn source_image_bounds() -> Vec<super::types::OptionBound> {
    use super::types::OptionName;
    let mut bounds = image_bounds(1, false);
    bounds.retain(|bound| !matches!(bound.option, OptionName::Width | OptionName::Height));
    bounds
}

/// The message and content-part bounds for media-bearing messages.
pub(super) fn message_bounds() -> Vec<super::types::OptionBound> {
    use super::types::OptionName;
    vec![
        super::bound(OptionName::MessageCount, 1., MAX_MESSAGES as f64),
        super::bound(OptionName::ContentParts, 1., MAX_PARTS as f64),
    ]
}

/// The audio bounds this module enforces, advertised by every capability
/// that accepts audio parts. A model's own audio length limit is enforced by
/// its provider.
pub(super) fn audio_bounds() -> Vec<super::types::OptionBound> {
    use super::types::OptionName;
    vec![
        super::bound(OptionName::AudioCount, 0., MAX_AUDIO_CLIPS as f64),
        super::bound(
            OptionName::TotalAudioBytes,
            1.,
            MAX_TOTAL_AUDIO_BYTES as f64,
        ),
        super::bound(OptionName::AudioSeconds, 0., MAX_AUDIO_SECONDS as f64),
        super::bound(
            OptionName::SampleRate,
            f64::from(MIN_SAMPLE_RATE),
            f64::from(MAX_SAMPLE_RATE),
        ),
    ]
}

/// The video bounds advertised by capabilities that accept video parts.
pub(super) fn video_bounds() -> Vec<super::types::OptionBound> {
    use super::types::OptionName;
    vec![super::bound(
        OptionName::TotalVideoBytes,
        1.,
        MAX_TOTAL_VIDEO_BYTES as f64,
    )]
}

impl Budget {
    fn image(&mut self, encoded: usize) -> Result<(), Rejection> {
        self.images += 1;
        self.encoded += encoded;
        if self.images > MAX_IMAGES {
            return Err(limit(format!(
                "the request has more than {MAX_IMAGES} images; the limit is {MAX_IMAGES}"
            )));
        }
        if encoded > MAX_ENCODED_BYTES {
            return Err(limit(format!(
                "an image is {encoded} base64 bytes; the limit is {MAX_ENCODED_BYTES} ({MAX_IMAGE_BYTES} decoded bytes)"
            )));
        }
        if self.encoded > MAX_TOTAL_ENCODED_BYTES {
            return Err(limit(format!(
                "the images total {} base64 bytes; the limit is {MAX_TOTAL_ENCODED_BYTES} ({MAX_TOTAL_IMAGE_BYTES} decoded bytes)",
                self.encoded
            )));
        }
        Ok(())
    }
    fn source(&mut self, bytes: usize) -> Result<(), Rejection> {
        self.source += bytes;
        if bytes > MAX_IMAGE_BYTES {
            return Err(limit(format!(
                "an image is {bytes} bytes; the limit is {MAX_IMAGE_BYTES} bytes per image"
            )));
        }
        if self.source > MAX_TOTAL_IMAGE_BYTES {
            return Err(limit(format!(
                "the images total {} bytes; the limit is {MAX_TOTAL_IMAGE_BYTES} bytes",
                self.source
            )));
        }
        Ok(())
    }
    fn part(&mut self) -> Result<(), Rejection> {
        self.parts += 1;
        if self.parts > MAX_PARTS {
            return Err(limit(format!(
                "the request has more than {MAX_PARTS} content parts; the limit is {MAX_PARTS}"
            )));
        }
        Ok(())
    }
    fn text(&mut self, text: &str) -> Result<(), Rejection> {
        if text.trim().is_empty() {
            return Err(Rejection::invalid("a text part must not be blank"));
        }
        self.text += text.len();
        if self.text > MAX_BYTES {
            return Err(limit(format!(
                "the text parts total {} bytes; the limit is {MAX_BYTES} bytes",
                self.text
            )));
        }
        Ok(())
    }
}

pub(super) fn provider_messages(input: &OperationInput) -> Result<Value, Rejection> {
    let mut budget = Budget::default();
    match input {
        OperationInput::Image {
            encoding,
            data_base64,
        } => {
            let image = image_part(*encoding, data_base64, &mut budget)?;
            Ok(json!([{"role":"user", "content":[
                {"type":"text", "text":"Describe this image."}, image
            ]}]))
        }
        OperationInput::ImageMessages { messages } => {
            if messages.is_empty() {
                return Err(ErrorCode::InvalidRequest.into());
            }
            if messages.len() > MAX_MESSAGES {
                return Err(limit(format!(
                    "input.messages has {} messages; the limit is {MAX_MESSAGES}",
                    messages.len()
                )));
            }
            let mut output = Vec::with_capacity(messages.len());
            let mut user_media = false;
            for message in messages {
                if message.content.is_empty() {
                    return Err(ErrorCode::InvalidRequest.into());
                }
                if message.content.len() > MAX_PARTS {
                    return Err(limit(format!(
                        "a message has {} content parts; the limit is {MAX_PARTS}",
                        message.content.len()
                    )));
                }
                let mut content = Vec::with_capacity(message.content.len());
                for part in &message.content {
                    budget.part()?;
                    content.push(match part {
                        ContentPart::Text { text } => {
                            budget.text(text)?;
                            json!({"type":"text", "text":text})
                        }
                        ContentPart::Image { role: Some(_), .. } => return Err(content_only()),
                        ContentPart::Image {
                            encoding,
                            data_base64,
                            role: None,
                        } => {
                            if !matches!(message.role, Role::User) {
                                return Err(ErrorCode::InvalidRequest.into());
                            }
                            user_media = true;
                            image_part(*encoding, data_base64, &mut budget)?
                        }
                        ContentPart::Audio {
                            encoding,
                            sample_rate_hz,
                            channels,
                            sample_count,
                            data_base64,
                        } => {
                            if !matches!(message.role, Role::User) {
                                return Err(Rejection::invalid(
                                    "audio parts are accepted in user messages only",
                                ));
                            }
                            user_media = true;
                            let clip = AudioClip {
                                encoding: *encoding,
                                sample_rate_hz: *sample_rate_hz,
                                channels: *channels,
                                sample_count: *sample_count,
                                data_base64: data_base64.clone(),
                            };
                            input_audio_part(&clip, &mut budget)?
                        }
                        ContentPart::Video {
                            encoding: _,
                            data_base64,
                        } => {
                            if !matches!(message.role, Role::User) {
                                return Err(Rejection::invalid(
                                    "video parts are accepted in user messages only",
                                ));
                            }
                            user_media = true;
                            input_video_part(data_base64)
                        }
                    });
                }
                let role = match message.role {
                    Role::System => "system",
                    Role::User => "user",
                    Role::Assistant => "assistant",
                };
                output.push(json!({"role":role, "content":content}));
            }
            if !user_media {
                return Err(ErrorCode::InvalidRequest.into());
            }
            Ok(Value::Array(output))
        }
        _ => Err(ErrorCode::InvalidRequest.into()),
    }
}

/// llama.cpp multimodal embedding input: one `{"content": [parts]}` object
/// per vector. Images pass the same bounded validation as vision chat.
pub(super) fn embedding_items(input: &OperationInput) -> Result<Value, Rejection> {
    let mut budget = Budget::default();
    let items: Vec<&[ContentPart]> = match input {
        OperationInput::Image {
            encoding,
            data_base64,
        } => {
            let image = image_part(*encoding, data_base64, &mut budget)?;
            return Ok(json!([{ "content": [image] }]));
        }
        OperationInput::ContentBatch { items } => {
            items.iter().map(|item| item.parts.as_slice()).collect()
        }
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    if items.is_empty() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut output = Vec::with_capacity(items.len());
    for parts in items {
        if parts.is_empty() {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let mut content = Vec::with_capacity(parts.len());
        for part in parts {
            content.push(match part {
                ContentPart::Text { text } => {
                    budget.text(text)?;
                    json!({"type":"text", "text":text})
                }
                ContentPart::Image { role: Some(_), .. } => return Err(content_only()),
                ContentPart::Image {
                    encoding,
                    data_base64,
                    role: None,
                } => image_part(*encoding, data_base64, &mut budget)?,
                ContentPart::Audio {
                    encoding,
                    sample_rate_hz,
                    channels,
                    sample_count,
                    data_base64,
                } => input_audio_part(
                    &AudioClip {
                        encoding: *encoding,
                        sample_rate_hz: *sample_rate_hz,
                        channels: *channels,
                        sample_count: *sample_count,
                        data_base64: data_base64.clone(),
                    },
                    &mut budget,
                )?,
                ContentPart::Video { .. } => {
                    return Err(Rejection::new(
                        ErrorCode::UnsupportedModality,
                        "multimodal_embedding does not accept video parts",
                    ))
                }
            });
        }
        output.push(json!({ "content": content }));
    }
    Ok(Value::Array(output))
}

fn content_only() -> Rejection {
    Rejection::new(
        ErrorCode::UnsupportedModality,
        "this input takes images as content, without a role",
    )
}

/// An image as a request carries it: its encoding and its base64 data.
pub(super) type EncodedImage = (ImageEncoding, String);

/// What a generation request asks for: its prompt, and the image it changes.
pub(super) struct ImagePrompt {
    pub text: String,
    pub image: Option<EncodedImage>,
    pub mask: Option<EncodedImage>,
}

/// Read a generation input: text, or a prompt of text parts with at most one
/// image and its mask.
pub(super) fn image_prompt(input: &OperationInput) -> Result<ImagePrompt, Rejection> {
    let (mut image, mut mask) = (None, None);
    let text = match input {
        OperationInput::Text { text } => text.clone(),
        OperationInput::Prompt { parts } => {
            let mut texts = Vec::new();
            for part in parts {
                match part {
                    ContentPart::Text { text } => texts.push(text.as_str()),
                    ContentPart::Image {
                        encoding,
                        data_base64,
                        role: None,
                    } if image.is_none() => image = Some((*encoding, data_base64.clone())),
                    ContentPart::Image {
                        encoding,
                        data_base64,
                        role: Some(ImageRole::Mask),
                    } if mask.is_none() => mask = Some((*encoding, data_base64.clone())),
                    _ => {
                        return Err(Rejection::new(
                            ErrorCode::UnsupportedModality,
                            "the prompt takes text parts, at most one image part and its mask",
                        ))
                    }
                }
            }
            texts.join("\n")
        }
        _ => return Err(Rejection::invalid("generation takes text or a prompt")),
    };
    Ok(ImagePrompt { text, image, mask })
}

/// The rules of `options.strength` that hold on every runtime.
pub(super) fn checked_strength(strength: f64, has_image: bool) -> Result<(), Rejection> {
    if !strength.is_finite() || !(0. ..=1.).contains(&strength) {
        return Err(Rejection::invalid(format!(
            "options.strength must be a number from 0 to 1; got {strength}"
        )));
    }
    if !has_image {
        return Err(Rejection::invalid(
            "options.strength sets how far a source image may change; send an image or omit it",
        ));
    }
    Ok(())
}

/// Decode and check a request's image, with its mask, off the async runtime.
pub(super) async fn check_images(
    image: Option<EncodedImage>,
    mask: Option<EncodedImage>,
    size: (u32, u32),
) -> Result<(), Rejection> {
    let Some((encoding, data)) = image else {
        return Ok(());
    };
    tokio::task::spawn_blocking(move || match mask {
        Some((mask_encoding, mask)) => {
            checked_edit((encoding, &data), (mask_encoding, &mask), size)
        }
        None => checked_image(encoding, &data),
    })
    .await
    .unwrap_or_else(|_| Err(Rejection::invalid("image decoding failed")))
}

/// Check one conditioning image with the shared image primitive (decode
/// bounds and container checks) before it reaches a generation adapter.
pub(super) fn checked_image(encoding: ImageEncoding, data_base64: &str) -> Result<(), Rejection> {
    image_part(encoding, data_base64, &mut Budget::default()).map(|_| ())
}

/// Check an image to edit and its mask before they reach a generation
/// adapter: both decode within the shared bounds, the mask has the image's
/// size, no transparency, and marks something to change in the part of the
/// image an output of `width`x`height` keeps.
pub(super) fn checked_edit(
    source: (ImageEncoding, &str),
    mask: (ImageEncoding, &str),
    (width, height): (u32, u32),
) -> Result<(), Rejection> {
    let mut budget = Budget::default();
    let source = {
        let (image, _) = decoded_image(source.0, source.1, &mut budget)
            .map_err(|refusal| unreadable("the image to edit", source.0, refusal))?;
        (image.width(), image.height())
    };
    let (mask, _) = decoded_image(mask.0, mask.1, &mut budget)
        .map_err(|refusal| unreadable("the mask", mask.0, refusal))?;
    let size = (mask.width(), mask.height());
    if size != source {
        return Err(Rejection::invalid(format!(
            "the mask is {}x{} pixels and its image is {}x{}; a mask must have the size of the \
             image it applies to",
            size.0, size.1, source.0, source.1
        )));
    }
    let pixels = mask.into_rgba16();
    // Runtimes read a mask's brightness and drop its transparency, so a
    // cut-out would not mean what its author sees.
    if pixels.pixels().any(|pixel| pixel.0[3] != u16::MAX) {
        return Err(Rejection::invalid(
            "the mask has transparent pixels, which carry no meaning here; send an opaque image, \
             white where the picture should change and black where it is kept",
        ));
    }
    if !pixels.pixels().any(marks_change) {
        return Err(Rejection::invalid(
            "the mask marks nothing to change: no pixel is brighter than 50% grey. Paint white \
             where the picture should change",
        ));
    }
    let columns = kept_pixels(size.0, size.1, width, height);
    let rows = kept_pixels(size.1, size.0, height, width);
    if !rows.iter().any(|&y| {
        columns
            .iter()
            .any(|&x| marks_change(pixels.get_pixel(x, y)))
    }) {
        return Err(Rejection::invalid(format!(
            "the mask marks nothing to change in a {width}x{height} output: its white lies in \
             edges that the output's shape crops, or is too thin to survive the scaling. Mark a \
             larger area or ask for the image's own size, {}x{}",
            size.0, size.1
        )));
    }
    Ok(())
}

/// Say which image of an edit cannot be read; a limit already names itself.
fn unreadable(what: &str, encoding: ImageEncoding, refusal: Rejection) -> Rejection {
    if refusal.code != ErrorCode::InvalidRequest {
        return refusal;
    }
    let format = match encoding {
        ImageEncoding::Png => "PNG",
        ImageEncoding::Jpeg => "JPEG",
    };
    Rejection::invalid(format!(
        "{what} is not a complete, still {format} as its encoding says; send a PNG or JPEG with \
         the matching encoding"
    ))
}

/// Whether a mask pixel means "change": at least half brightness, measured as
/// `sd-server`'s decoder and the Torch sidecar's `fit_mask` do (Rec. 601
/// weights on the 8-bit channels).
fn marks_change(pixel: &image::Rgba<u16>) -> bool {
    let [red, green, blue, _] = pixel.0.map(|channel| u32::from(channel >> 8));
    (red * 77 + green * 150 + blue * 29) >> 8 >= 128
}

/// The pixels along one side of a mask that a runtime reads for an output: it
/// crops the centre to the output's shape, then takes the nearest pixel to
/// each output pixel's middle (`fit_canvas`, `nearest_exact` in `sd-server`;
/// `fit_mask` in `torch-server/image_input.py`). A pixel read more than once,
/// when the output is larger, is listed once.
fn kept_pixels(side: u32, other: u32, output: u32, output_other: u32) -> Vec<u32> {
    let [side, other, output, output_other] = [side, other, output, output_other].map(u64::from);
    let kept = side.min(other * output / output_other.max(1));
    if kept == 0 {
        return Vec::new();
    }
    let start = (side - kept) / 2;
    let kept_pixel = |pixel: u64| u32::try_from(start + pixel).ok();
    if output >= kept {
        // Scaled up, every kept pixel is read, however large the output is.
        return (0..kept).filter_map(kept_pixel).collect();
    }
    (0..output)
        .filter_map(|at| kept_pixel((2 * at + 1) * kept / (2 * output)))
        .collect()
}

/// Data URLs for decision-model images, after the same bounded validation.
pub(super) fn decision_images(
    images: &[super::types::DecisionImage],
) -> Result<Vec<String>, Rejection> {
    let mut budget = Budget::default();
    images
        .iter()
        .map(|image| {
            let part = image_part(image.encoding, &image.data_base64, &mut budget)?;
            part.pointer("/image_url/url")
                .and_then(Value::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ErrorCode::InvalidRequest.into())
        })
        .collect()
}

/// Data URLs for decision-model audio clips (`files` in `/v1/systemone`).
pub(super) fn decision_files(clips: &[AudioClip]) -> Result<Vec<String>, Rejection> {
    let mut budget = Budget::default();
    clips
        .iter()
        .map(|clip| {
            Ok(format!(
                "data:audio/wav;base64,{}",
                wav_base64(clip, &mut budget)?
            ))
        })
        .collect()
}

/// A chat content part: llama.cpp's `input_video`, the encoded clip as the
/// caller sent it. The grammar has already checked its base64 and container
/// signature; llama.cpp decodes and samples it with ffmpeg.
fn input_video_part(data_base64: &str) -> Value {
    json!({"type":"input_video", "input_video":{"data": data_base64}})
}

/// A chat or embedding content part: llama.cpp's `input_audio`.
fn input_audio_part(clip: &AudioClip, budget: &mut Budget) -> Result<Value, Rejection> {
    Ok(
        json!({"type":"input_audio", "input_audio":{"data": wav_base64(clip, budget)?, "format":"wav"}}),
    )
}

/// One validated PCM clip as a WAV file, for a runtime route that takes an
/// uploaded recording (llama.cpp `/v1/audio/transcriptions`).
pub(super) fn wav_file(clip: &AudioClip) -> Result<Vec<u8>, Rejection> {
    let encoded = wav_base64(clip, &mut Budget::default())?;
    STANDARD
        .decode(encoded)
        .map_err(|_| Rejection::invalid("audio could not be wrapped as WAV"))
}

/// Validate a PCM clip against its declared format and wrap it as WAV.
fn wav_base64(clip: &AudioClip, budget: &mut Budget) -> Result<String, Rejection> {
    let (format_tag, bits): (u16, u16) = match clip.encoding {
        AudioEncoding::PcmS16le => (1, 16),
        AudioEncoding::PcmF32le => (3, 32),
        AudioEncoding::File => {
            return Err(Rejection::invalid(
                "audio files are decoded to PCM before they reach a runtime",
            ))
        }
    };
    if !(MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&clip.sample_rate_hz) {
        return Err(Rejection::invalid(format!(
            "audio sample_rate_hz is {}; it must be {MIN_SAMPLE_RATE} to {MAX_SAMPLE_RATE}",
            clip.sample_rate_hz
        )));
    }
    if !matches!(clip.channels, 1 | 2) {
        return Err(Rejection::invalid(format!(
            "audio channels is {}; it must be 1 or 2",
            clip.channels
        )));
    }
    let seconds_limit = u64::from(clip.sample_rate_hz) * MAX_AUDIO_SECONDS;
    if clip.sample_count == 0 || clip.sample_count > seconds_limit {
        return Err(limit(format!(
            "an audio clip has {} samples at {} Hz; the limit is {MAX_AUDIO_SECONDS} seconds ({seconds_limit} samples)",
            clip.sample_count, clip.sample_rate_hz
        )));
    }
    budget.audio_clips += 1;
    if budget.audio_clips > MAX_AUDIO_CLIPS {
        return Err(limit(format!(
            "the request has more than {MAX_AUDIO_CLIPS} audio clips; the limit is {MAX_AUDIO_CLIPS}"
        )));
    }
    let declared = clip
        .sample_count
        .checked_mul(u64::from(clip.channels) * u64::from(bits / 8))
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| Rejection::invalid("audio sample_count overflows its byte length"))?;
    if clip.data_base64.len() > declared.div_ceil(3) * 4 {
        return Err(Rejection::invalid(
            "audio data_base64 is longer than its declared samples",
        ));
    }
    let pcm = STANDARD
        .decode(&clip.data_base64)
        .map_err(|_| Rejection::invalid("audio data_base64 must be standard padded base64"))?;
    if STANDARD.encode(&pcm) != clip.data_base64 {
        return Err(Rejection::invalid(
            "audio data_base64 must be canonical standard padded base64",
        ));
    }
    if pcm.len() != declared {
        return Err(Rejection::invalid(format!(
            "audio data is {} bytes; sample_count x channels x sample size declares {declared}",
            pcm.len()
        )));
    }
    if matches!(clip.encoding, AudioEncoding::PcmF32le)
        && pcm.as_chunks::<4>().0.iter().any(|sample| {
            let value = f32::from_le_bytes(*sample);
            !(value.is_finite() && (-1.0..=1.0).contains(&value))
        })
    {
        return Err(Rejection::invalid(
            "pcm_f32le audio samples must be finite and within [-1, 1]",
        ));
    }
    budget.audio_bytes += pcm.len();
    if budget.audio_bytes > MAX_TOTAL_AUDIO_BYTES {
        return Err(limit(format!(
            "the audio totals {} bytes; the limit is {MAX_TOTAL_AUDIO_BYTES} bytes",
            budget.audio_bytes
        )));
    }
    Ok(STANDARD.encode(wav(
        &pcm,
        clip.sample_rate_hz,
        clip.channels,
        format_tag,
        bits,
    )))
}

/// A canonical 44-byte RIFF/WAVE header over PCM samples.
fn wav(pcm: &[u8], sample_rate: u32, channels: u16, format_tag: u16, bits: u16) -> Vec<u8> {
    let block = channels * (bits / 8);
    let data_len = u32::try_from(pcm.len()).expect("audio is bounded below 4 GiB");
    let mut out = Vec::with_capacity(44 + pcm.len());
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&format_tag.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate * u32::from(block)).to_le_bytes());
    out.extend_from_slice(&block.to_le_bytes());
    out.extend_from_slice(&bits.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());
    out.extend_from_slice(pcm);
    out
}

fn image_part(
    encoding: ImageEncoding,
    encoded: &str,
    budget: &mut Budget,
) -> Result<Value, Rejection> {
    let (_, mime) = decoded_image(encoding, encoded, budget)?;
    // Preserve the validated compressed source bytes; never rewrite image content.
    Ok(json!({"type":"image_url", "image_url":{"url":format!("data:{mime};base64,{encoded}")}}))
}

/// Decode one image within the bounds, with its media type.
fn decoded_image(
    encoding: ImageEncoding,
    encoded: &str,
    budget: &mut Budget,
) -> Result<(DynamicImage, &'static str), Rejection> {
    let bytes = source_bytes(encoded, budget)?;
    Ok(match encoding {
        ImageEncoding::Png => {
            png_container(&bytes)?;
            let decoder = PngDecoder::with_limits(Cursor::new(&bytes), decode_limits())
                .map_err(codec_error)?;
            (decode(decoder)?, "image/png")
        }
        ImageEncoding::Jpeg => {
            jpeg_container(&bytes)?;
            (strict_jpeg(&bytes)?.into(), "image/jpeg")
        }
    })
}

/// The picture in `encoded`, in any format Pumas reads, as a PNG that Pumas
/// wrote: upright, 8 bits per channel, one frame and no metadata.
pub(super) fn fresh_png(encoded: &str, budget: &mut Budget) -> Result<Vec<u8>, Rejection> {
    let bytes = source_bytes(encoded, budget)?;
    let source = Cursor::new(bytes.as_slice());
    let format = image::guess_format(&bytes).map_err(codec_error)?;
    let image = match format {
        ImageFormat::Jpeg => {
            let mut image = DynamicImage::from(strict_jpeg(&bytes)?);
            if let Some(orientation) = jpeg_orientation(&bytes) {
                image.apply_orientation(orientation);
            }
            image
        }
        ImageFormat::Png => {
            upright(PngDecoder::with_limits(source, decode_limits()).map_err(codec_error)?)?
        }
        ImageFormat::WebP => upright(WebPDecoder::new(source).map_err(codec_error)?)?,
        ImageFormat::Gif => upright(GifDecoder::new(source).map_err(codec_error)?)?,
        ImageFormat::Bmp => upright(BmpDecoder::new(source).map_err(codec_error)?)?,
        _ => return Err(ErrorCode::InvalidRequest.into()),
    };
    let image = if image.color().has_alpha() {
        DynamicImage::from(image.into_rgba8())
    } else {
        DynamicImage::from(image.into_rgb8())
    };
    let mut png = Vec::new();
    png::PngEncoder::new(&mut png)
        .write_image(
            image.as_bytes(),
            image.width(),
            image.height(),
            image.color().into(),
        )
        .map_err(codec_error)?;
    Ok(png)
}

/// Decode within the bounds, turned as the file says it has to be.
fn upright(mut decoder: impl ImageDecoder) -> Result<DynamicImage, Rejection> {
    let (width, height) = decoder.dimensions();
    dimensions(width, height)?;
    decoder.set_limits(decode_limits()).map_err(codec_error)?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = decode(decoder)?;
    image.apply_orientation(orientation);
    Ok(image)
}

/// How a JPEG has to be turned, by the EXIF block before its picture.
fn jpeg_orientation(bytes: &[u8]) -> Option<Orientation> {
    let mut at = 2;
    loop {
        let marker = bytes.get(at..at + 4)?;
        if marker[0] != 0xff || marker[1] == 0xda {
            return None;
        }
        if marker[1] == 0xff {
            at += 1;
            continue;
        }
        let end = at + 2 + usize::from(u16::from_be_bytes([marker[2], marker[3]]));
        let block = bytes.get(at + 4..end)?;
        match block.strip_prefix(b"Exif\0\0") {
            Some(exif) if marker[1] == 0xe1 => return Orientation::from_exif_chunk(exif),
            _ => at = end,
        }
    }
}

/// The file in `encoded`, counted against the request's bounds.
fn source_bytes(encoded: &str, budget: &mut Budget) -> Result<Vec<u8>, Rejection> {
    budget.image(encoded.len())?;
    let bytes = STANDARD
        .decode(encoded)
        .map_err(|_| ErrorCode::InvalidRequest)?;
    if bytes.is_empty() {
        return Err(ErrorCode::InvalidRequest.into());
    }
    budget.source(bytes.len())?;
    // Standard alphabet/padding and zero pad bits are mandatory; URLs, data-URL
    // envelopes, whitespace and noncanonical encodings are not inputs.
    if STANDARD.encode(&bytes) != encoded {
        return Err(ErrorCode::InvalidRequest.into());
    }
    Ok(bytes)
}

/// [`decode`] holds the size of the picture against its own limits.
fn decode_limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MAX_ALLOC);
    limits
}

fn allocation_limit() -> Rejection {
    limit(format!(
        "decoding the image needs more than the {} MiB decode allocation limit",
        MAX_ALLOC / (1024 * 1024)
    ))
}
fn codec_error(error: image::ImageError) -> Rejection {
    if matches!(error, image::ImageError::Limits(_)) {
        allocation_limit()
    } else {
        ErrorCode::InvalidRequest.into()
    }
}
fn dimensions(width: u32, height: u32) -> Result<(), Rejection> {
    if width == 0 || height == 0 {
        return Err(ErrorCode::InvalidRequest.into());
    }
    if width > MAX_DIMENSION
        || height > MAX_DIMENSION
        || u64::from(width) * u64::from(height) > MAX_PIXELS
    {
        return Err(limit(format!(
            "the image is {width}x{height} pixels; the limits are {MAX_DIMENSION} pixels per side and {MAX_PIXELS} pixels in total"
        )));
    }
    Ok(())
}
fn decode(decoder: impl ImageDecoder) -> Result<DynamicImage, Rejection> {
    let (width, height) = decoder.dimensions();
    dimensions(width, height)?;
    DynamicImage::from_decoder(decoder).map_err(codec_error)
}

fn strict_jpeg(bytes: &[u8]) -> Result<image::RgbImage, Rejection> {
    // The safe TurboJPEG wrapper returns errors for warnings as well as fatal
    // errors. In particular, incomplete MCU entropy cannot be accepted through
    // libjpeg's zero-bit recovery. Container framing alone cannot prove this.
    let mut decoder = turbojpeg::Decompressor::new().map_err(|_| ErrorCode::InvalidRequest)?;
    let header = decoder
        .read_header(bytes)
        .map_err(|_| ErrorCode::InvalidRequest)?;
    let side = |value: usize| {
        u32::try_from(value).map_err(|_| {
            limit(format!(
                "the image is {} pixels on one side; the limit is {MAX_DIMENSION}",
                value
            ))
        })
    };
    let (width, height) = (side(header.width)?, side(header.height)?);
    dimensions(width, height)?;
    let pitch = header.width.checked_mul(3).ok_or_else(allocation_limit)?;
    let output_size = pitch
        .checked_mul(header.height)
        .filter(|size| *size <= MAX_ALLOC as usize)
        .ok_or_else(allocation_limit)?;
    // This bound covers the RGB output raster; native codec scratch allocations
    // remain codec-managed, not a hard 64 MiB total allocation budget.
    let mut pixels = vec![0; output_size];
    decoder
        .decompress(
            bytes,
            turbojpeg::Image {
                pixels: pixels.as_mut_slice(),
                width: header.width,
                pitch,
                height: header.height,
                format: turbojpeg::PixelFormat::RGB,
            },
        )
        .map_err(|_| ErrorCode::InvalidRequest)?;
    image::RgbImage::from_raw(width, height, pixels).ok_or_else(|| ErrorCode::InvalidRequest.into())
}

// PNG container framing/CRCs supplement full raster decode: reject APNG and a
// truncated/missing IEND or extra trailing payload, including ignored metadata.
fn png_container(bytes: &[u8]) -> Result<(), Rejection> {
    if !bytes.starts_with(PNG_MAGIC) {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut offset = PNG_MAGIC.len();
    let mut header = false;
    while offset < bytes.len() {
        let prefix = bytes
            .get(offset..offset + 8)
            .ok_or(ErrorCode::InvalidRequest)?;
        let length = u32::from_be_bytes(
            prefix[..4]
                .try_into()
                .map_err(|_| ErrorCode::InvalidRequest)?,
        ) as usize;
        let end = offset
            .checked_add(12)
            .and_then(|n| n.checked_add(length))
            .filter(|n| *n <= bytes.len())
            .ok_or(ErrorCode::InvalidRequest)?;
        let kind = &prefix[4..8];
        if matches!(kind, b"acTL" | b"fcTL" | b"fdAT") {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let crc = u32::from_be_bytes(
            bytes[end - 4..end]
                .try_into()
                .map_err(|_| ErrorCode::InvalidRequest)?,
        );
        if crc32(&bytes[offset + 4..end - 4]) != crc {
            return Err(ErrorCode::InvalidRequest.into());
        }
        if !header {
            if kind != b"IHDR" || length != 13 {
                return Err(ErrorCode::InvalidRequest.into());
            }
            let data = &bytes[offset + 8..end - 4];
            dimensions(
                u32::from_be_bytes(
                    data[..4]
                        .try_into()
                        .map_err(|_| ErrorCode::InvalidRequest)?,
                ),
                u32::from_be_bytes(
                    data[4..8]
                        .try_into()
                        .map_err(|_| ErrorCode::InvalidRequest)?,
                ),
            )?;
            header = true;
        } else if kind == b"IHDR" {
            return Err(ErrorCode::InvalidRequest.into());
        }
        if kind == b"IEND" {
            return if length == 0 && end == bytes.len() {
                Ok(())
            } else {
                Err(ErrorCode::InvalidRequest.into())
            };
        }
        offset = end;
    }
    Err(ErrorCode::InvalidRequest.into())
}

fn crc32(bytes: &[u8]) -> u32 {
    crc32fast::hash(bytes)
}

// Require a complete single JPEG marker stream, not a decoder-recovered missing
// end marker. The codec remains authoritative for tables and raster/entropy data.
fn jpeg_container(bytes: &[u8]) -> Result<(), Rejection> {
    if !bytes.starts_with(b"\xff\xd8") {
        return Err(ErrorCode::InvalidRequest.into());
    }
    let mut offset = 2;
    let mut scan = false;
    let mut saw_scan = false;
    let mut frame = false;
    while offset < bytes.len() {
        if scan && bytes[offset] != 0xff {
            offset += 1;
            continue;
        }
        if bytes[offset] != 0xff {
            return Err(ErrorCode::InvalidRequest.into());
        }
        while bytes.get(offset) == Some(&0xff) {
            offset += 1;
        }
        let marker = *bytes.get(offset).ok_or(ErrorCode::InvalidRequest)?;
        offset += 1;
        if scan && (marker == 0 || (0xd0..=0xd7).contains(&marker)) {
            continue;
        }
        scan = false;
        if marker == 0xd9 {
            return if frame && saw_scan && offset == bytes.len() {
                Ok(())
            } else {
                Err(ErrorCode::InvalidRequest.into())
            };
        }
        if marker == 0 || marker == 0xd8 || (0xd0..=0xd7).contains(&marker) {
            return Err(ErrorCode::InvalidRequest.into());
        }
        let length = bytes
            .get(offset..offset + 2)
            .ok_or(ErrorCode::InvalidRequest)?;
        let length = usize::from(u16::from_be_bytes([length[0], length[1]]));
        let end = offset
            .checked_add(length)
            .filter(|n| length >= 2 && *n <= bytes.len())
            .ok_or(ErrorCode::InvalidRequest)?;
        let data = &bytes[offset + 2..end];
        if marker == 0xe2 && data.starts_with(b"MPF\0") {
            return Err(ErrorCode::InvalidRequest.into());
        }
        if (0xc0..=0xcf).contains(&marker) && !matches!(marker, 0xc4 | 0xc8 | 0xcc) {
            if frame || data.len() < 6 || data.len() != 6 + 3 * usize::from(data[5]) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            dimensions(
                u32::from(u16::from_be_bytes([data[3], data[4]])),
                u32::from(u16::from_be_bytes([data[1], data[2]])),
            )?;
            frame = true;
        }
        if marker == 0xda {
            if !frame || data.is_empty() || data.len() != 4 + 2 * usize::from(data[0]) {
                return Err(ErrorCode::InvalidRequest.into());
            }
            saw_scan = true;
            scan = true;
        }
        offset = end;
    }
    Err(ErrorCode::InvalidRequest.into())
}

#[cfg(test)]
mod tests {
    use super::super::types::ImageMessage;
    use super::*;
    const PNG: &[u8] = include_bytes!("../../../tests/fixtures/image-text/red-blue.png");
    const JPEG: &[u8] = include_bytes!("../../../tests/fixtures/image-text/red-blue.jpg");
    const APNG: &[u8] = include_bytes!("../../../tests/fixtures/image-text/animated-red-blue.png");
    const PROGRESSIVE: &[u8] =
        include_bytes!("../../../tests/fixtures/image-text/progressive-red-blue.jpg");
    fn input(encoding: ImageEncoding, bytes: &[u8]) -> OperationInput {
        OperationInput::Image {
            encoding,
            data_base64: STANDARD.encode(bytes),
        }
    }
    fn image(encoding: ImageEncoding, bytes: &[u8]) -> ContentPart {
        ContentPart::Image {
            encoding,
            data_base64: STANDARD.encode(bytes),
            role: None,
        }
    }
    #[test]
    fn real_png_jpeg_pixels_and_original_bytes_are_preserved() {
        for (encoding, bytes, mime) in [
            (ImageEncoding::Png, PNG, "image/png"),
            (ImageEncoding::Jpeg, JPEG, "image/jpeg"),
        ] {
            let pixels = match encoding {
                ImageEncoding::Png => {
                    let decoded = image::load_from_memory(bytes).unwrap().to_rgb8();
                    assert_eq!(decoded.dimensions(), (2, 1));
                    decoded.into_raw()
                }
                ImageEncoding::Jpeg => strict_jpeg(bytes).unwrap().into_raw(),
            };
            assert_eq!(pixels.len(), 6);
            let red = &pixels[..3];
            let blue = &pixels[3..];
            assert!(red[0] >= 250 && red[1] <= 5 && red[2] <= 5);
            assert!(blue[0] <= 5 && blue[1] <= 5 && blue[2] >= 250);
            let result = provider_messages(&input(encoding, bytes)).unwrap();
            assert_eq!(result[0]["content"][0]["text"], "Describe this image.");
            assert_eq!(
                result[0]["content"][1]["image_url"]["url"],
                format!("data:{mime};base64,{}", STANDARD.encode(bytes))
            );
        }
    }
    /// A `width`x`height` mask, white where `white` says so.
    fn painted(width: u32, height: u32, white: impl Fn(u32, u32) -> bool) -> String {
        encoded(DynamicImage::ImageLuma8(image::GrayImage::from_fn(
            width,
            height,
            |x, y| image::Luma([if white(x, y) { 255 } else { 0 }]),
        )))
    }
    fn encoded(image: DynamicImage) -> String {
        let mut bytes = Cursor::new(Vec::new());
        image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
        STANDARD.encode(bytes.into_inner())
    }
    fn edit(source: &str, mask: &str, output: (u32, u32)) -> Result<(), Rejection> {
        checked_edit(
            (ImageEncoding::Png, source),
            (ImageEncoding::Png, mask),
            output,
        )
    }

    #[test]
    fn an_edit_takes_a_mask_of_its_images_size_that_marks_something() {
        let source = painted(8, 4, |_, _| true);
        edit(&source, &painted(8, 4, |x, _| x == 0), (64, 32)).unwrap();
        // A JPEG source and a PNG mask of the same size go together.
        checked_edit(
            (ImageEncoding::Jpeg, &STANDARD.encode(JPEG)),
            (ImageEncoding::Png, &painted(2, 1, |_, _| true)),
            (64, 32),
        )
        .unwrap();
        for (mask, reason) in [
            (
                painted(4, 8, |_, _| true),
                "the mask is 4x8 pixels and its image is 8x4",
            ),
            (
                painted(8, 4, |_, _| false),
                "the mask marks nothing to change: no pixel is brighter than 50% grey",
            ),
        ] {
            let refused = edit(&source, &mask, (64, 32)).unwrap_err();
            assert_eq!(refused.code, ErrorCode::InvalidRequest);
            assert!(refused.message.contains(reason), "{}", refused.message);
        }
    }

    #[test]
    fn a_soft_mask_changes_from_half_brightness() {
        let source = painted(2, 1, |_, _| true);
        let grey = |level: u8| {
            encoded(DynamicImage::ImageLuma8(image::GrayImage::from_pixel(
                2,
                1,
                image::Luma([level]),
            )))
        };
        edit(&source, &grey(128), (64, 32)).unwrap();
        assert!(edit(&source, &grey(127), (64, 32)).is_err());
        // Colour counts by its brightness: green is light, blue is dark.
        let colour = |rgb: [u8; 3]| {
            encoded(DynamicImage::ImageRgb8(image::RgbImage::from_pixel(
                2,
                1,
                image::Rgb(rgb),
            )))
        };
        edit(&source, &colour([0, 255, 0]), (64, 32)).unwrap();
        assert!(edit(&source, &colour([0, 0, 255]), (64, 32)).is_err());
    }

    #[test]
    fn a_transparent_mask_is_refused_because_runtimes_drop_transparency() {
        let cut_out = encoded(DynamicImage::ImageRgba8(image::RgbaImage::from_fn(
            2,
            1,
            |x, _| image::Rgba([255, 255, 255, if x == 0 { 0 } else { 255 }]),
        )));
        let refused = edit(&painted(2, 1, |_, _| true), &cut_out, (64, 32)).unwrap_err();
        assert!(
            refused.message.contains("transparent pixels"),
            "{}",
            refused.message
        );
    }

    #[test]
    fn a_mask_must_mark_something_the_output_keeps() {
        // The runtime crops the centre 4x4 of an 8x4 image for a square.
        assert_eq!(kept_pixels(8, 4, 4, 4), [2, 3, 4, 5]);
        assert_eq!(kept_pixels(4, 8, 4, 4), [0, 1, 2, 3]);
        assert_eq!(kept_pixels(4, 2, 8, 4), [0, 1, 2, 3]);
        assert_eq!(kept_pixels(8, 8, 4, 4), [1, 3, 5, 7]);
        // The largest size a request can state costs no more than the mask.
        assert_eq!(kept_pixels(4, 4, u32::MAX, u32::MAX), [0, 1, 2, 3]);
        let source = painted(8, 4, |_, _| true);
        let edge = painted(8, 4, |x, _| x < 2);
        edit(&source, &edge, (128, 64)).unwrap();
        let refused = edit(&source, &edge, (64, 64)).unwrap_err();
        assert!(
            refused.message.contains("64x64 output") && refused.message.contains("8x4"),
            "{}",
            refused.message
        );
        edit(&source, &painted(8, 4, |x, _| x == 2), (64, 64)).unwrap();
        // Halving an image reads every other column, so a thin line can vanish.
        let line = |at: u32| painted(8, 8, move |x, _| x == at);
        let square = painted(8, 8, |_, _| true);
        edit(&square, &line(3), (4, 4)).unwrap();
        let refused = edit(&square, &line(2), (4, 4)).unwrap_err();
        assert!(refused.message.contains("too thin"), "{}", refused.message);
    }

    #[test]
    fn an_unreadable_image_of_an_edit_is_named() {
        let good = painted(2, 1, |_, _| true);
        let bad = STANDARD.encode(&PNG[..PNG.len() - 4]);
        for (source, mask, name) in [
            (&good, &bad, "the mask"),
            (&bad, &good, "the image to edit"),
        ] {
            let refused = edit(source, mask, (64, 32)).unwrap_err();
            assert_eq!(refused.code, ErrorCode::InvalidRequest);
            let reason = format!("{name} is not a complete, still PNG");
            assert!(refused.message.starts_with(&reason), "{}", refused.message);
        }
    }

    #[test]
    fn messages_and_embeddings_take_no_image_role() {
        let masked = ContentPart::Image {
            encoding: ImageEncoding::Png,
            data_base64: STANDARD.encode(PNG),
            role: Some(crate::handlers::model_operations::types::ImageRole::Mask),
        };
        let chat = provider_messages(&OperationInput::ImageMessages {
            messages: vec![ImageMessage {
                role: Role::User,
                content: vec![masked.clone()],
            }],
        });
        let embedding = embedding_items(&OperationInput::ContentBatch {
            items: vec![super::super::types::ContentItem {
                parts: vec![masked],
            }],
        });
        for refused in [chat.unwrap_err(), embedding.unwrap_err()] {
            assert_eq!(refused.code, ErrorCode::UnsupportedModality);
        }
    }

    #[test]
    fn ordered_mixed_text_roles_and_image_parts_are_preserved() {
        let messages = vec![
            ImageMessage {
                role: Role::System,
                content: vec![ContentPart::Text {
                    text: "Answer briefly.".into(),
                }],
            },
            ImageMessage {
                role: Role::User,
                content: vec![
                    ContentPart::Text {
                        text: "Compare: ".into(),
                    },
                    image(ImageEncoding::Png, PNG),
                    ContentPart::Text {
                        text: " then ".into(),
                    },
                    image(ImageEncoding::Jpeg, JPEG),
                ],
            },
            ImageMessage {
                role: Role::Assistant,
                content: vec![ContentPart::Text {
                    text: "Earlier answer".into(),
                }],
            },
        ];
        let result = provider_messages(&OperationInput::ImageMessages { messages }).unwrap();
        assert_eq!(result[0]["role"], "system");
        assert_eq!(result[1]["content"].as_array().unwrap().len(), 4);
        assert_eq!(result[1]["content"][2]["text"], " then ");
        assert_eq!(result[2]["role"], "assistant");
    }
    #[test]
    fn corruption_truncation_apng_and_mismatched_magic_are_refused() {
        let mut corrupt = PNG.to_vec();
        corrupt[20] ^= 1;
        for request in [
            input(ImageEncoding::Png, &corrupt),
            input(ImageEncoding::Png, &PNG[..PNG.len() - 1]),
            input(ImageEncoding::Jpeg, &JPEG[..JPEG.len() - 2]),
            input(ImageEncoding::Png, APNG),
            input(ImageEncoding::Png, JPEG),
            input(ImageEncoding::Jpeg, PNG),
            input(ImageEncoding::Png, b"GIF89a"),
            input(ImageEncoding::Jpeg, b"\xff\xd8\xff\xd9"),
        ] {
            assert_eq!(
                provider_messages(&request).map_err(|r| r.code),
                Err(ErrorCode::InvalidRequest)
            );
        }
    }
    #[test]
    fn corrupt_raster_with_correct_png_crc_is_refused_by_codec() {
        let mut bytes = PNG.to_vec();
        let offset = bytes.windows(4).position(|x| x == b"IDAT").unwrap();
        let len = u32::from_be_bytes(bytes[offset - 4..offset].try_into().unwrap()) as usize;
        bytes[offset + 4] ^= 1;
        let crc = crc32(&bytes[offset..offset + 4 + len]);
        bytes[offset + 4 + len..offset + 8 + len].copy_from_slice(&crc.to_be_bytes());
        assert_eq!(
            provider_messages(&input(ImageEncoding::Png, &bytes)).map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
    }
    #[test]
    fn canonical_padding_alphabet_and_data_urls_are_required() {
        let original = STANDARD.encode(PNG);
        assert!(original.ends_with("=="));
        let mut nonzero_padding = original.as_bytes().to_vec();
        // For two pads, the final data symbol's lower four bits must be zero.
        let index = nonzero_padding.len() - 3;
        let alphabet = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let symbol = alphabet
            .iter()
            .position(|x| *x == nonzero_padding[index])
            .unwrap();
        nonzero_padding[index] = alphabet[symbol + 1];
        for data in [
            "".into(),
            format!("{original}\n"),
            original.trim_end_matches('=').into(),
            format!("data:image/png;base64,{original}"),
            "____".into(),
            String::from_utf8(nonzero_padding).unwrap(),
        ] {
            assert_eq!(
                provider_messages(&OperationInput::Image {
                    encoding: ImageEncoding::Png,
                    data_base64: data
                })
                .map_err(|r| r.code),
                Err(ErrorCode::InvalidRequest)
            );
        }
    }
    #[test]
    fn png_dimensions_and_pixel_bombs_refuse_before_raster_decode() {
        for (w, h) in [(4097_u32, 1_u32), (1, 4097), (4096, 4096), (2049, 2048)] {
            let mut bytes = PNG.to_vec();
            bytes[16..20].copy_from_slice(&w.to_be_bytes());
            bytes[20..24].copy_from_slice(&h.to_be_bytes());
            let crc = crc32(&bytes[12..29]);
            bytes[29..33].copy_from_slice(&crc.to_be_bytes());
            assert_eq!(
                provider_messages(&input(ImageEncoding::Png, &bytes)).map_err(|r| r.code),
                Err(ErrorCode::RequestLimit)
            );
        }
    }
    #[test]
    fn user_image_is_required_and_other_role_images_are_refused() {
        for role in [Role::System, Role::Assistant] {
            assert_eq!(
                provider_messages(&OperationInput::ImageMessages {
                    messages: vec![ImageMessage {
                        role,
                        content: vec![image(ImageEncoding::Png, PNG)]
                    }]
                })
                .map_err(|r| r.code),
                Err(ErrorCode::InvalidRequest)
            );
        }
        assert_eq!(
            provider_messages(&OperationInput::ImageMessages {
                messages: vec![ImageMessage {
                    role: Role::User,
                    content: vec![ContentPart::Text {
                        text: "No image".into()
                    }]
                }]
            })
            .map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
    }
    #[test]
    fn image_count_and_total_part_count_are_bounded() {
        let request = |content| OperationInput::ImageMessages {
            messages: vec![ImageMessage {
                role: Role::User,
                content,
            }],
        };
        assert!(provider_messages(&request(vec![image(ImageEncoding::Png, PNG); 4])).is_ok());
        assert_eq!(
            provider_messages(&request(vec![image(ImageEncoding::Png, PNG); 5]))
                .map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
        let mut content = vec![ContentPart::Text { text: "a".into() }; 128];
        content.push(image(ImageEncoding::Png, PNG));
        assert_eq!(
            provider_messages(&request(content)).map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
    }
    #[test]
    fn source_and_encoded_limits_have_exact_boundaries() {
        let mut budget = Budget::default();
        assert_eq!(budget.source(MAX_IMAGE_BYTES), Ok(()));
        assert_eq!(budget.source(MAX_IMAGE_BYTES), Ok(()));
        assert_eq!(
            budget.source(1).map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
        assert_eq!(
            Budget::default()
                .source(MAX_IMAGE_BYTES + 1)
                .map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
        assert_eq!(
            Budget::default()
                .image(MAX_ENCODED_BYTES + 1)
                .map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
        assert_eq!(MAX_ENCODED_BYTES, 11_184_812);
        let mut encoded_budget = Budget::default();
        assert_eq!(encoded_budget.image(MAX_ENCODED_BYTES), Ok(()));
        assert_eq!(encoded_budget.image(MAX_ENCODED_BYTES), Ok(()));
        assert_eq!(
            encoded_budget.image(32).map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
    }
    #[test]
    fn strict_jpeg_accepts_progressive_and_refuses_truncated_entropy() {
        assert!(provider_messages(&input(ImageEncoding::Jpeg, PROGRESSIVE)).is_ok());
        let mut truncated = JPEG[..JPEG.len() - 12].to_vec();
        truncated.extend_from_slice(b"\xff\xd9");
        assert_eq!(
            provider_messages(&input(ImageEncoding::Jpeg, &truncated)).map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
    }
    #[test]
    fn jpeg_entropy_cuts_with_complete_container_are_refused_by_codec() {
        // Keep valid SOS/EOI framing: these cut the baseline fixture's entropy,
        // so the container checker passes and the raster decoder must refuse.
        for cut in [12, 18, 24, 32] {
            let mut truncated = JPEG[..JPEG.len() - cut].to_vec();
            truncated.extend_from_slice(b"\xff\xd9");
            assert_eq!(jpeg_container(&truncated), Ok(()));
            assert_eq!(
                strict_jpeg(&truncated).map_err(|r| r.code),
                Err(ErrorCode::InvalidRequest)
            );
            assert_eq!(
                provider_messages(&input(ImageEncoding::Jpeg, &truncated)).map_err(|r| r.code),
                Err(ErrorCode::InvalidRequest)
            );
        }
    }
    #[test]
    fn jpeg_dimension_and_pixel_bombs_refuse_before_raster_decode() {
        let frame = JPEG.windows(2).position(|x| x == b"\xff\xc0").unwrap();
        for (width, height) in [(4097_u16, 1_u16), (4096, 4096)] {
            let mut bytes = JPEG.to_vec();
            bytes[frame + 5..frame + 7].copy_from_slice(&height.to_be_bytes());
            bytes[frame + 7..frame + 9].copy_from_slice(&width.to_be_bytes());
            assert_eq!(
                provider_messages(&input(ImageEncoding::Jpeg, &bytes)).map_err(|r| r.code),
                Err(ErrorCode::RequestLimit)
            );
        }
    }
    #[test]
    fn message_and_total_part_limits_include_text_only_messages() {
        let text = || ImageMessage {
            role: Role::System,
            content: vec![ContentPart::Text { text: "a".into() }],
        };
        let mut messages = vec![text(); 127];
        messages.push(ImageMessage {
            role: Role::User,
            content: vec![image(ImageEncoding::Png, PNG)],
        });
        assert!(provider_messages(&OperationInput::ImageMessages {
            messages: messages.clone()
        })
        .is_ok());
        messages.push(text());
        assert_eq!(
            provider_messages(&OperationInput::ImageMessages { messages }).map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
        let messages = vec![
            ImageMessage {
                role: Role::System,
                content: vec![ContentPart::Text { text: "a".into() }; 64],
            },
            ImageMessage {
                role: Role::User,
                content: {
                    let mut content = vec![ContentPart::Text { text: "a".into() }; 64];
                    content.push(image(ImageEncoding::Png, PNG));
                    content
                },
            },
        ];
        assert_eq!(
            provider_messages(&OperationInput::ImageMessages { messages }).map_err(|r| r.code),
            Err(ErrorCode::RequestLimit)
        );
    }
    #[test]
    fn empty_messages_parts_and_zero_dimensions_are_refused() {
        assert_eq!(
            provider_messages(&OperationInput::ImageMessages { messages: vec![] })
                .map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            provider_messages(&OperationInput::ImageMessages {
                messages: vec![ImageMessage {
                    role: Role::User,
                    content: vec![]
                }]
            })
            .map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            dimensions(0, 1).map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(
            dimensions(1, 0).map_err(|r| r.code),
            Err(ErrorCode::InvalidRequest)
        );
        assert_eq!(dimensions(4096, 1024), Ok(()));
    }
    fn clip(
        encoding: AudioEncoding,
        rate: u32,
        channels: u16,
        samples: u64,
        bytes: usize,
    ) -> AudioClip {
        AudioClip {
            encoding,
            sample_rate_hz: rate,
            channels,
            sample_count: samples,
            data_base64: STANDARD.encode(vec![7u8; bytes]),
        }
    }
    #[test]
    fn pcm_is_wrapped_as_wav_with_its_declared_format() {
        for (encoding, tag, bits, channels) in [
            (AudioEncoding::PcmS16le, 1u16, 16u16, 1u16),
            (AudioEncoding::PcmF32le, 3, 32, 2),
        ] {
            let bytes = 100 * usize::from(channels) * usize::from(bits / 8);
            let url = &decision_files(&[clip(encoding, 22050, channels, 100, bytes)]).unwrap()[0];
            let wav = STANDARD
                .decode(url.strip_prefix("data:audio/wav;base64,").unwrap())
                .unwrap();
            assert_eq!(wav.len(), 44 + bytes);
            assert_eq!(&wav[..4], b"RIFF");
            assert_eq!(
                u32::from_le_bytes(wav[4..8].try_into().unwrap()) as usize,
                36 + bytes
            );
            assert_eq!(u16::from_le_bytes([wav[20], wav[21]]), tag);
            assert_eq!(u16::from_le_bytes([wav[22], wav[23]]), channels);
            assert_eq!(u32::from_le_bytes(wav[24..28].try_into().unwrap()), 22050);
            assert_eq!(u16::from_le_bytes([wav[34], wav[35]]), bits);
            assert_eq!(&wav[36..40], b"data");
            assert!(wav[44..].iter().all(|b| *b == 7), "samples are unchanged");
        }
    }
    #[test]
    fn pcm_that_disagrees_with_its_declaration_is_refused_with_a_reason() {
        use AudioEncoding::PcmS16le as S16;
        let mut not_canonical = clip(S16, 16000, 1, 2, 4);
        not_canonical.data_base64 = "BwcHBw".into();
        for (bad, says) in [
            (clip(S16, 16000, 1, 10, 19), "declares 20"),
            (
                clip(S16, 16000, 1, 10, 30),
                "longer than its declared samples",
            ),
            (clip(S16, 4000, 1, 10, 20), "sample_rate_hz is 4000"),
            (clip(S16, 16000, 3, 10, 60), "channels is 3"),
            (clip(S16, 16000, 1, 0, 0), "samples at 16000 Hz"),
            (clip(S16, 16000, 1, 16000 * 31, 0), "30 seconds"),
            (not_canonical, "base64"),
        ] {
            let rejection = decision_files(&[bad]).unwrap_err();
            assert!(rejection.message.contains(says), "{}", rejection.message);
        }
        for sample in [f32::NAN, f32::INFINITY, 1.5, -1.01] {
            let mut loud = clip(AudioEncoding::PcmF32le, 16000, 1, 1, 4);
            loud.data_base64 = STANDARD.encode(sample.to_le_bytes());
            assert!(decision_files(&[loud])
                .unwrap_err()
                .message
                .contains("within [-1, 1]"));
        }
        let mut quiet = clip(AudioEncoding::PcmF32le, 16000, 1, 2, 8);
        quiet.data_base64 =
            STANDARD.encode([(-1.0f32).to_le_bytes(), 1.0f32.to_le_bytes()].concat());
        assert!(decision_files(&[quiet]).is_ok());
        let five: Vec<_> = (0..5).map(|_| clip(S16, 16000, 1, 1, 2)).collect();
        assert!(decision_files(&five)
            .unwrap_err()
            .message
            .contains("more than 4 audio clips"));
    }
}
