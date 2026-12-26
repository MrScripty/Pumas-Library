//! Whether media inside a request is what its field says.
//!
//! Tools that guess a file's format open what a playlist or manifest names,
//! on this computer or at an address: the host's FFmpeg does, which Pumas
//! runs for audio, and which llama.cpp runs for whatever it cannot read as a
//! picture. So every file inside a request must begin as a format that holds
//! its own content.

use base64::{
    alphabet,
    engine::{DecodePaddingMode, GeneralPurpose, GeneralPurposeConfig},
    Engine as _,
};
use serde_json::{Map, Value};
use std::borrow::Cow;

/// Enough to know any of the formats by.
const HEAD: usize = 64;
/// A sound file has one tag, rarely two.
const MAX_TAGS: usize = 4;

/// As lenient as the runtimes are about how base64 ends.
const LENIENT: GeneralPurpose = GeneralPurpose::new(
    &alphabet::STANDARD,
    GeneralPurposeConfig::new()
        .with_decode_allow_trailing_bits(true)
        .with_decode_padding_mode(DecodePaddingMode::Indifferent),
);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Media {
    Image,
    Audio,
    Video,
    /// Any of them.
    Any,
}

/// The fields that hold a file, wherever in a body they are.
fn media_field(name: &str) -> Option<Media> {
    Some(match name {
        "image_url" | "input_image" | "image" | "images" => Media::Image,
        "input_audio" | "audio_url" | "audio" => Media::Audio,
        "input_video" | "video_url" | "video" => Media::Video,
        "multimodal_data" => Media::Any,
        _ => return None,
    })
}

/// The fields whose content a runtime only reads as text or as a schema. What a
/// tool takes may well be called "image".
fn is_text_only(name: &str) -> bool {
    matches!(
        name,
        "tools" | "functions" | "arguments" | "response_format" | "metadata"
    )
}

/// Check every file inside `body`, a request for a runtime. A file at an
/// address is not inside it, and passes: who may send one is decided where the
/// request comes in.
pub(crate) fn check(body: &Value) -> Result<(), String> {
    match body {
        Value::Object(fields) => fields.iter().try_for_each(|(name, value)| {
            if is_text_only(name) {
                return Ok(());
            }
            if let Some(media) = media_field(name) {
                check_field(name, media, value)?;
            }
            check(value)
        }),
        Value::Array(items) => items.iter().try_for_each(check),
        _ => Ok(()),
    }
}

fn check_field(name: &str, media: Media, value: &Value) -> Result<(), String> {
    let file = |value: &Value| match value.as_str() {
        Some(text) if !holds(media, text) => Err(refusal(name, media)),
        _ => Ok(()),
    };
    let of_object = |fields: &Map<String, Value>| {
        ["url", "data"]
            .iter()
            .filter_map(|field| fields.get(*field))
            .try_for_each(file)
    };
    match value {
        Value::Object(fields) => of_object(fields),
        // A list of files; one that holds objects is checked field by field.
        Value::Array(files) => files.iter().try_for_each(file),
        _ => file(value),
    }
}

fn refusal(name: &str, media: Media) -> String {
    let formats = match media {
        Media::Image => "a PNG, JPEG, WebP, GIF, BMP, TIFF, AVIF or HEIC image",
        Media::Audio => AUDIO_FORMATS,
        Media::Video => "an MP4 or QuickTime, WebM or Matroska video",
        Media::Any => "an image, audio or video file of a known format",
    };
    format!("\"{name}\" must hold {formats} as base64; what it holds is something else")
}

/// Whether `text` is an address, or a file of `media` in base64.
fn holds(media: Media, text: &str) -> bool {
    let address = |scheme: &str| {
        text.get(..scheme.len())
            .is_some_and(|start| start.eq_ignore_ascii_case(scheme))
    };
    if ["http://", "https://", "file://"].into_iter().any(address) {
        return true;
    }
    let encoded = match text.strip_prefix("data:") {
        Some(rest) => match rest.split_once(',') {
            Some((kind, data)) if kind.ends_with(";base64") => data,
            _ => return false,
        },
        // Some runtimes take base64 without saying so.
        None => text,
    };
    // A clip can be a list of pictures.
    let encoded = encoded.split(',').next().unwrap_or_default();
    let encoded: Cow<'_, str> = if encoded.contains(|c: char| c.is_ascii_whitespace()) {
        encoded.split_ascii_whitespace().collect::<String>().into()
    } else {
        encoded.into()
    };
    let head = bytes_at(&encoded, 0);
    let is_audio = || {
        // What follows a tag is read as if it came first.
        let mut offset = 0;
        for _ in 0..MAX_TAGS {
            let start = bytes_at(&encoded, offset);
            match tag_length(&start) {
                Some(length) => offset += length,
                None => {
                    return audio_container(&start).is_some()
                        || (offset > 0 && start.first() == Some(&0))
                }
            }
        }
        false
    };
    match media {
        Media::Image => is_image(&head),
        Media::Audio => is_audio(),
        Media::Video => video_container(&head).is_some() || is_image(&head),
        Media::Any => is_image(&head) || video_container(&head).is_some() || is_audio(),
    }
}

/// Up to `HEAD` bytes of the file from `offset` on; none if they are not
/// base64.
fn bytes_at(encoded: &str, offset: usize) -> Vec<u8> {
    let start = offset / 3 * 4;
    let end = encoded.len().min(start + (HEAD / 3 + 2) * 4);
    encoded
        .get(start..end)
        .and_then(|part| LENIENT.decode(part).ok())
        .and_then(|bytes| bytes.get(offset % 3..).map(<[u8]>::to_vec))
        .unwrap_or_default()
}

fn at(file: &[u8], offset: usize, magic: &[u8]) -> bool {
    file.get(offset..)
        .is_some_and(|rest| rest.starts_with(magic))
}

/// The brand of an ISO media file: its first box, shorter than 16 MiB, is
/// `ftyp`.
fn iso_brand(file: &[u8]) -> Option<&[u8]> {
    if file.first() == Some(&0) && at(file, 4, b"ftyp") {
        file.get(8..12)
    } else {
        None
    }
}

fn is_image(file: &[u8]) -> bool {
    at(file, 0, b"\x89PNG\r\n\x1a\n")
        || at(file, 0, b"\xff\xd8\xff")
        || at(file, 0, b"GIF87a")
        || at(file, 0, b"GIF89a")
        || at(file, 0, b"RIFF") && at(file, 8, b"WEBP")
        // The four bytes after the size are reserved.
        || at(file, 0, b"BM") && at(file, 6, &[0; 4])
        || at(file, 0, b"II*\0")
        || at(file, 0, b"MM\0*")
        || iso_brand(file).is_some_and(|brand| {
            matches!(
                brand,
                b"avif" | b"avis" | b"heic" | b"heix" | b"hevc" | b"mif1" | b"msf1"
            )
        })
}

/// The name of the container that `file` begins as, one that holds its own
/// frames.
pub(crate) fn video_container(file: &[u8]) -> Option<&'static str> {
    if at(file, 0, EBML) {
        return Some("webm");
    }
    // JPEG 2000 and JPEG XL begin as this family too.
    iso_brand(file)
        .filter(|brand| !matches!(*brand, b"jp2 " | b"jpx " | b"jxl "))
        .map(|_| "mp4")
}

const EBML: &[u8] = b"\x1a\x45\xdf\xa3";

/// The audio formats [`audio_container`] knows.
pub(crate) const AUDIO_FORMATS: &str =
    "a WAV, MP3, AAC, FLAC, Ogg, M4A or MP4, WebM or Matroska, AIFF, CAF, AMR or WMA file";

/// FFmpeg's name for the container `file` begins as, one that holds its own
/// sound. Of a file with an ID3 tag, `file` must reach past the tag.
pub(crate) fn audio_container(file: &[u8]) -> Option<&'static str> {
    if let Some(length) = tag_length(file) {
        // Padding and damaged tags are common before MP3 only.
        return Some(
            match file.get(length..).filter(|rest| tag_length(rest).is_none()) {
                Some(rest) => match audio_container(rest) {
                    Some(container @ ("aac" | "flac")) => container,
                    _ => "mp3",
                },
                None => "mp3",
            },
        );
    }
    Some(match file {
        _ if at(file, 0, b"RIFF") && at(file, 8, b"WAVE") => "wav",
        _ if at(file, 0, b"RF64") && at(file, 8, b"WAVE") => "wav",
        _ if at(file, 0, b"fLaC") => "flac",
        _ if at(file, 0, b"OggS") => "ogg",
        // QuickTime files from before `ftyp` begin with another box.
        _ if [&b"ftyp"[..], b"moov", b"mdat", b"wide", b"free", b"skip"]
            .iter()
            .any(|kind| at(file, 4, kind)) =>
        {
            "mov"
        }
        _ if at(file, 0, EBML) => "matroska",
        _ if at(file, 0, b"FORM") && (at(file, 8, b"AIFF") || at(file, 8, b"AIFC")) => "aiff",
        _ if at(file, 0, b"caff") => "caf",
        _ if at(file, 0, b"#!AMR") => "amr",
        _ if at(file, 0, b"\x30\x26\xb2\x75\x8e\x66\xcf\x11") => "asf",
        // An MPEG audio frame: layer 0 is AAC in ADTS.
        [0xff, second, ..] if second & 0xf6 == 0xf0 => "aac",
        [0xff, second, ..] if second & 0xe0 == 0xe0 && second & 0x06 != 0 => "mp3",
        _ => return None,
    })
}

/// The length of the ID3v2 tag that `file` begins with.
fn tag_length(file: &[u8]) -> Option<usize> {
    let Some([b'I', b'D', b'3', _, _, flags, size @ ..]) = file.get(..10) else {
        return None;
    };
    let size = size
        .iter()
        .fold(0, |size, byte| (size << 7) | usize::from(byte & 0x7f));
    Some(10 + size + if flags & 0x10 == 0 { 0 } else { 10 })
}

#[cfg(test)]
mod tests {
    use super::*;
    use base64::engine::general_purpose::STANDARD;
    use serde_json::json;

    /// What makes FFmpeg open the address it names.
    const MANIFEST: &[u8] =
        br#"<MPD xmlns="urn:mpeg:dash:schema:mpd:2011" type="static"><Period/></MPD>"#;
    const PNG: &[u8] = b"\x89PNG\r\n\x1a\n\0\0\0\rIHDR";
    const MP4: &[u8] = b"\0\0\0\x18ftypisom\0\0\x02\0isommp41";
    const WAV: &[u8] = b"RIFF\x24\0\0\0WAVEfmt ";

    fn chat(part: Value) -> Value {
        json!({"model": "m", "messages": [{"role": "user", "content": [part]}]})
    }

    fn data(kind: &str, file: &[u8]) -> String {
        format!("data:{kind};base64,{}", STANDARD.encode(file))
    }

    #[test]
    fn media_of_its_kind_passes_and_so_do_addresses_and_text() {
        for body in [
            chat(json!({"type": "image_url", "image_url": {"url": data("image/png", PNG)}})),
            // Clients often name the wrong type.
            chat(json!({"type": "image_url", "image_url": {"url": data("image/jpeg", PNG)}})),
            chat(json!({"type": "input_image", "image_url": data("image/png", PNG)})),
            chat(json!({"type": "image_url", "image_url": {"url": STANDARD.encode(PNG)}})),
            chat(json!({"type": "image_url", "image_url": {"url": "https://example.org/a.png"}})),
            chat(json!({"type": "input_audio",
                "input_audio": {"data": STANDARD.encode(WAV), "format": "wav"}})),
            chat(json!({"type": "input_video", "input_video": {"data": STANDARD.encode(MP4)}})),
            chat(
                json!({"type": "video_url", "video_url": {"url": format!("{},{}",
                data("video/jpeg", b"\xff\xd8\xff\xe0\0\x10JFIF"), STANDARD.encode(PNG))}}),
            ),
            json!({"messages": [{"role": "user", "content": "<MPD> image_url"}]}),
            json!({"input": ["a", "b"], "image_url": null}),
            // A tool can have an argument of such a name.
            json!({"tools": [{"function": {"parameters": {"properties":
                {"image_url": {"type": "string"}, "image": {"default": "cat.png"}}},
                "examples": [{"image": "cat.png"}]}}]}),
            json!({"messages": [{"role": "assistant", "tool_calls": [{"function":
                {"name": "draw", "arguments": {"image": "cat.png"}}}]}]}),
        ] {
            assert_eq!(check(&body), Ok(()), "{body}");
        }
    }

    #[test]
    fn a_manifest_is_refused_in_every_field_and_form() {
        let bare = STANDARD.encode(MANIFEST);
        let broken = format!("{}\n{}", &bare[..40], &bare[40..]);
        let tagged = [&b"ID3\x04\0\0\0\0\0\0"[..], MANIFEST].concat();
        for file in [
            data("image/png", MANIFEST),
            data("audio/mpeg", &tagged),
            STANDARD.encode(&tagged),
            bare.clone(),
            broken,
            // A decoder that stops at what is not base64 reads what precedes.
            format!("{bare}."),
            format!("/{bare}"),
            format!("DATA:image/png;base64,{bare}"),
            format!(" data:image/png;base64,{bare}"),
            "data:image/svg+xml,<svg/>".to_owned(),
            format!("data:image/png,{bare}"),
            "ftp://127.0.0.1/a".to_owned(),
            "/etc/passwd".to_owned(),
            String::new(),
        ] {
            for part in [
                json!({"type": "image_url", "image_url": {"url": file}}),
                json!({"type": "image_url", "image_url": file}),
                json!({"image_url": {"url": file}}),
                json!({"type": "input_audio", "input_audio": {"data": file}}),
                json!({"type": "audio_url", "audio_url": {"url": file}}),
                json!({"type": "input_video", "input_video": {"data": file}}),
                json!({"type": "input_video", "input_video": {"url": file}}),
                json!({"type": "video_url", "video_url": {"url": file}}),
            ] {
                let reason = check(&chat(part.clone())).unwrap_err();
                assert!(reason.contains("something else"), "{part}: {reason}");
            }
            for body in [
                json!({"prompt": {"prompt_string": "a", "multimodal_data": [file]}}),
                json!({"input": [{"content": {"multimodal_data": [file]}}]}),
                json!({"messages": [{"role": "user", "content": "a", "images": [file]}]}),
                json!({"messages": [{"role": "tool", "content":
                    [{"type": "image_url", "image_url": {"url": file}}]}]}),
            ] {
                assert!(check(&body).is_err(), "{body}");
            }
        }
    }

    #[test]
    fn a_file_of_another_kind_is_refused() {
        let image = |file: &[u8]| chat(json!({"image_url": {"url": data("image/png", file)}}));
        assert!(check(&image(MP4)).is_err());
        assert!(check(&image(WAV)).is_err());
        assert!(check(&image(b"BM<MPD></MPD>")).is_err());
        // The size of the first box cannot be text.
        assert!(video_container(b"aaaaftypisom").is_none());
        assert!(video_container(b"\0\0\0\x0cftypjp2 ").is_none());
        let audio = |file: &[u8]| chat(json!({"input_audio": {"data": STANDARD.encode(file)}}));
        assert!(check(&audio(PNG)).is_err());
    }

    #[test]
    fn what_follows_a_long_tag_is_looked_at() {
        for size in [0_usize, 1, 2, 300, 70_000] {
            let tag = |rest: &[u8]| {
                let mut file = b"ID3\x03\0\0".to_vec();
                file.extend([21, 14, 7, 0].map(|shift| ((size >> shift) & 0x7f) as u8));
                file.extend(vec![b'x'; size]);
                file.extend(rest);
                chat(json!({"input_audio": {"data": STANDARD.encode(file)}}))
            };
            assert!(check(&tag(b"\xff\xfb\x90\0")).is_ok(), "{size}");
            assert!(check(&tag(&[0; 40])).is_ok(), "{size}");
            assert!(check(&tag(MANIFEST)).is_err(), "{size}");
            assert!(check(&tag(b"")).is_err(), "{size}");
            let second = |rest: &[u8]| tag(&[&b"ID3\x04\0\0\0\0\0\0"[..], rest].concat());
            assert!(check(&second(b"\xff\xfb\x90\0")).is_ok(), "{size}");
            assert!(check(&second(MANIFEST)).is_err(), "{size}");
        }
    }
}
