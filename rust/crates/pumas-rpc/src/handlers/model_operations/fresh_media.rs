//! The files of a request from another computer, written anew (ADR 0005).
//!
//! No engine reads a file as such a caller sent it. Pumas reads each picture
//! and recording itself, and the engine gets a PNG or a WAV that Pumas wrote.

use super::{audio, ffmpeg, parts, types::ErrorCode};
use crate::request_rules::File;
use crate::server::MAX_REQUEST_BODY_BYTES;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Requests whose files are read at once: a small file can hold a large
/// picture. Requests of the owner's own apps do not wait for these.
static READERS: Semaphore = Semaphore::const_new(2);

const UNREADABLE_IMAGE: &str =
    "an image could not be read; send a complete PNG, JPEG, WebP, GIF or BMP file";

/// Put a file that Pumas wrote in the place of each of `files`, the files of a
/// body that arrived as `arrived` bytes. Says how much larger they are, or why
/// the request is refused.
pub(crate) async fn rewrite_files(files: Vec<File<'_>>, arrived: usize) -> Result<usize, String> {
    if files.is_empty() {
        return Ok(0);
    }
    let sent: usize = files.iter().map(|file| encoded(file).len()).sum();
    let mut room = MAX_REQUEST_BODY_BYTES.saturating_sub(arrived.saturating_sub(sent));
    let mut written = 0;
    let mut fits = |file: &[u8]| {
        let size = file.len().div_ceil(3) * 4;
        written += size;
        room = room.checked_sub(size).ok_or_else(|| {
            format!(
                "the files in this request are too large once unpacked: Pumas gives the model PNG \
                 images and WAV audio, and a request may hold {MAX_REQUEST_BODY_BYTES} bytes; send \
                 fewer or smaller files"
            )
        })?;
        Ok::<_, String>(STANDARD.encode(file))
    };
    let turn = READERS.acquire().await.expect("it is never closed");
    let turn = Arc::new(turn);
    let mut budget = parts::Budget::default();
    let mut recordings = 0;
    for file in files {
        match file {
            File::Picture(url) => {
                let data = data_of(url.as_str().unwrap_or_default()).to_owned();
                *url = Value::Null;
                let png;
                (png, budget) = picture(data, budget, &turn).await?;
                *url = json!(format!("data:image/png;base64,{}", fits(&png)?));
            }
            File::Typed(image) => {
                let data = take(image, "data_base64");
                let png;
                (png, budget) = picture(data, budget, &turn).await?;
                image.insert("encoding".into(), json!("png"));
                image.insert("data_base64".into(), json!(fits(&png)?));
            }
            File::Recording(part) => {
                recordings += 1;
                if recordings > parts::MAX_AUDIO_CLIPS {
                    return Err(format!(
                        "the request has more than {} audio files; the limit is {0}",
                        parts::MAX_AUDIO_CLIPS
                    ));
                }
                let wav = recording(take(part, "data")).await?;
                part.insert("data".into(), json!(fits(&wav)?));
                part.insert("format".into(), json!("wav"));
            }
        }
    }
    Ok(written.saturating_sub(sent))
}

/// The base64 in a data URL.
fn data_of(url: &str) -> &str {
    url.split_once(',').map_or("", |(_, data)| data)
}

fn encoded<'a>(file: &'a File<'_>) -> &'a str {
    let text = |object: &'a Map<String, Value>, name| object.get(name).and_then(Value::as_str);
    match file {
        File::Picture(url) => url.as_str().map(data_of),
        File::Recording(part) => text(part, "data"),
        File::Typed(image) => text(image, "data_base64"),
    }
    .unwrap_or_default()
}

fn take(object: &mut Map<String, Value>, name: &str) -> String {
    match object.get_mut(name).map(Value::take) {
        Some(Value::String(text)) => text,
        _ => String::new(),
    }
}

/// The picture as a PNG, read off the async runtime.
async fn picture(
    data: String,
    mut budget: parts::Budget,
    turn: &Arc<SemaphorePermit<'static>>,
) -> Result<(Vec<u8>, parts::Budget), String> {
    // A codec cannot be interrupted: it keeps the turn until it is done.
    let turn = turn.clone();
    tokio::task::spawn_blocking(move || {
        let _turn = turn;
        parts::fresh_png(&data, &mut budget).map(|png| (png, budget))
    })
    .await
    .map_err(|_| UNREADABLE_IMAGE.to_owned())?
    .map_err(|refusal| match refusal.code {
        // A limit names itself.
        ErrorCode::RequestLimit => refusal.message,
        _ => UNREADABLE_IMAGE.to_owned(),
    })
}

/// The recording as a WAV.
async fn recording(data: String) -> Result<Vec<u8>, String> {
    let unreadable = || {
        format!(
            "an audio file could not be read; send {} that is complete and short enough for {} \
             bytes of 16-bit samples",
            ffmpeg::AUDIO_FORMATS,
            ffmpeg::MAX_DECODED_BYTES
        )
    };
    let file = STANDARD.decode(data).map_err(|_| unreadable())?;
    let pcm = ffmpeg::decode(&file).await.map_err(|error| match error {
        // How the host is set up is not the caller's to know.
        ffmpeg::ConversionError::Unavailable(_) => {
            "only WAV audio of 16-bit or float samples can be read here now".to_owned()
        }
        ffmpeg::ConversionError::Invalid(_) => unreadable(),
    })?;
    if !(parts::MIN_SAMPLE_RATE..=parts::MAX_SAMPLE_RATE).contains(&pcm.sample_rate_hz) {
        return Err(format!(
            "an audio file has {} samples per second; the limits are {} and {}",
            pcm.sample_rate_hz,
            parts::MIN_SAMPLE_RATE,
            parts::MAX_SAMPLE_RATE
        ));
    }
    Ok(audio::write_wav(&pcm))
}

/// Files for the tests of each way in.
#[cfg(test)]
pub(crate) mod samples {
    use super::*;
    use image::{DynamicImage, ImageFormat, Rgb, RgbImage};
    use std::io::Cursor;

    /// 24 by 16 pixels, its left half red and its right half blue.
    pub(crate) fn picture() -> RgbImage {
        RgbImage::from_fn(24, 16, |x, _| match x {
            0..12 => Rgb([255, 0, 0]),
            _ => Rgb([0, 0, 255]),
        })
    }

    pub(crate) fn encoded(picture: &RgbImage, format: ImageFormat) -> Vec<u8> {
        if format == ImageFormat::Jpeg {
            return turbojpeg::compress(
                turbojpeg::Image {
                    pixels: picture.as_raw().as_slice(),
                    width: picture.width() as usize,
                    pitch: picture.width() as usize * 3,
                    height: picture.height() as usize,
                    format: turbojpeg::PixelFormat::RGB,
                },
                95,
                turbojpeg::Subsamp::None,
            )
            .unwrap()
            .to_vec();
        }
        let mut file = Cursor::new(Vec::new());
        DynamicImage::from(picture.clone())
            .write_to(&mut file, format)
            .unwrap();
        file.into_inner()
    }

    /// A second of sound in a file of that name; none without FFmpeg.
    pub(crate) async fn recording(name: &str, codec: &str) -> Option<Vec<u8>> {
        ffmpeg::recorded(name, codec).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::request_rules::{files, BodyRules};
    use image::{ImageFormat, Rgb, RgbImage};

    async fn rewritten(rules: BodyRules, mut body: Value) -> Result<Value, String> {
        let arrived = body.to_string().len();
        rewrite_files(files(rules, body.as_object_mut().unwrap()), arrived).await?;
        Ok(body)
    }

    fn chat(parts: &[Value]) -> Value {
        json!({"messages": [{"role": "user", "content": parts}]})
    }

    fn image_part(file: &[u8]) -> Value {
        json!({"type": "image_url",
            "image_url": {"url": format!("data:image/png;base64,{}", STANDARD.encode(file))}})
    }

    fn pixels(url: &Value) -> RgbImage {
        let data = url.as_str().unwrap().strip_prefix("data:image/png;base64,");
        let file = STANDARD.decode(data.unwrap()).unwrap();
        image::load_from_memory_with_format(&file, ImageFormat::Png)
            .unwrap()
            .into_rgb8()
    }

    #[tokio::test]
    async fn a_photo_is_turned_the_way_its_file_says() {
        let jpeg = samples::encoded(&samples::picture(), ImageFormat::Jpeg);
        // What a camera held on its side writes: to be turned clockwise.
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let length = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        let photo = [&jpeg[..2], b"\xff\xe1", &length, exif, &jpeg[2..]].concat();
        let body = rewritten(BodyRules::Chat, chat(&[image_part(&photo)]))
            .await
            .unwrap();
        let turned = pixels(&body["messages"][0]["content"][0]["image_url"]["url"]);
        assert_eq!(turned.dimensions(), (16, 24));
        let Rgb([top, ..]) = turned.get_pixel(8, 2);
        let Rgb([.., bottom]) = turned.get_pixel(8, 21);
        assert!(*top > 200 && *bottom > 200, "red comes to the top");
    }

    #[tokio::test]
    async fn the_picture_of_a_typed_operation_is_written_anew() {
        let jpeg = STANDARD.encode(samples::encoded(&samples::picture(), ImageFormat::Jpeg));
        let own = json!({"data_base64": jpeg, "encoding": "jpeg"});
        let body = json!({"input": {"kind": "decision", "state": own,
            "images": [{"encoding": "jpeg", "data_base64": jpeg}]}});
        let body = rewritten(BodyRules::Typed, body).await.unwrap();
        assert_eq!(body["input"]["state"], own);
        let image = &body["input"]["images"][0];
        assert_eq!(image["encoding"], "png");
        let png = STANDARD.decode(image["data_base64"].as_str().unwrap());
        assert!(png.unwrap().starts_with(b"\x89PNG"));
    }

    #[tokio::test]
    async fn what_is_not_a_whole_file_or_too_large_is_refused_with_the_reason() {
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let wide = samples::encoded(&RgbImage::new(5000, 1), ImageFormat::Png);
        let many = vec![image_part(&png); 5];
        let sound = |data: &[u8]| {
            json!({"type": "input_audio",
                "input_audio": {"data": STANDARD.encode(data), "format": "wav"}})
        };
        for (parts, reason) in [
            (vec![image_part(&png[..60])], "could not be read"),
            (
                vec![image_part(b"some words")],
                "PNG, JPEG, WebP, GIF or BMP",
            ),
            (vec![image_part(&wide)], "5000x1 pixels"),
            (many, "more than 4 images"),
            (vec![sound(b"some words")], "a WAV, MP3, AAC"),
        ] {
            let refused = rewritten(BodyRules::Chat, chat(&parts)).await.unwrap_err();
            assert!(refused.contains(reason), "{refused}");
        }
        // A small file of a large picture: what it takes unpacked is counted.
        let mut state = 1_u32;
        let noise = RgbImage::from_fn(300, 300, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [red, green, blue, _] = state.to_be_bytes();
            Rgb([red, green, blue])
        });
        let jpeg = samples::encoded(&noise, ImageFormat::Jpeg);
        let mut body = chat(&[image_part(&jpeg)]);
        let sent = STANDARD.encode(&jpeg).len();
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        let refused = rewrite_files(found, MAX_REQUEST_BODY_BYTES + sent - 100_000).await;
        assert!(refused.unwrap_err().contains("too large once unpacked"));
        let mut body = chat(&[image_part(&jpeg)]);
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        assert!(rewrite_files(found, sent).await.unwrap() > 0);
    }
}
