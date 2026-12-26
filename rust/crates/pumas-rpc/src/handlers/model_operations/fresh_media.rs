//! The files of a request from another computer, written anew (ADR 0005).
//!
//! No engine reads a file as such a caller sent it. Pumas reads each picture
//! and recording itself, and the engine gets a PNG or a WAV that Pumas wrote.

use super::{audio, ffmpeg, fresh_picture, fresh_picture::Plan, parts};
use crate::request_rules::File;
use crate::server::MAX_REQUEST_BODY_BYTES;
use base64::{engine::general_purpose::STANDARD, Engine as _};
use serde_json::{json, Map, Value};
use std::sync::Arc;
use tokio::sync::{Semaphore, SemaphorePermit};

/// Requests whose files are read at once. Requests of the owner's own apps do
/// not wait for these.
static READERS: Semaphore = Semaphore::const_new(2);

const MIB: u64 = 1024 * 1024;

/// What the pictures that they read take in memory, in MiB.
static MEMORY: Semaphore = Semaphore::const_new((fresh_picture::MEMORY / MIB) as usize);

/// What Pumas may add to a request before a runtime gets it.
const SPARE: usize = 64 * 1024;

type Turn = Arc<SemaphorePermit<'static>>;

/// Put a file that Pumas wrote in the place of each of `files`, the files of a
/// body that arrived as `arrived` bytes. Says how much larger they are, or why
/// the request is refused.
pub(crate) async fn rewrite_files(files: Vec<File<'_>>, arrived: usize) -> Result<usize, String> {
    if files.is_empty() {
        return Ok(0);
    }
    let turn = Arc::new(READERS.acquire().await.expect("it is never closed"));
    tokio::time::timeout(ffmpeg::TIME_LIMIT, rewrite(files, arrived, turn))
        .await
        .unwrap_or_else(|_| {
            Err(format!(
                "the files in this request took more than {} seconds to read; send fewer or \
                 smaller files",
                ffmpeg::TIME_LIMIT.as_secs()
            ))
        })
}

async fn rewrite(files: Vec<File<'_>>, arrived: usize, turn: Turn) -> Result<usize, String> {
    let sent: usize = files.iter().map(|file| encoded(file).len()).sum();
    let rest = arrived.saturating_sub(sent) + SPARE;
    let mut room = Room {
        left: MAX_REQUEST_BODY_BYTES.saturating_sub(rest),
        written: 0,
    };
    let mut places = Vec::new();
    let mut pictures = Vec::new();
    let mut largest = usize::MAX;
    for file in files {
        match file {
            File::Picture(url) => {
                pictures.push(data_of(url.as_str().unwrap_or_default()).to_owned());
                *url = Value::Null;
                places.push(File::Picture(url));
            }
            File::Typed(image) => {
                // The contract of the typed operations has limits of its own.
                largest = parts::MAX_IMAGE_BYTES;
                room.left = room.left.min(parts::MAX_TOTAL_IMAGE_BYTES / 3 * 4);
                pictures.push(take(image, "data_base64"));
                places.push(File::Typed(image));
            }
            File::Recording(part) => {
                let wav = recording(take(part, "data")).await?;
                part.insert("data".into(), json!(room.take(&wav)?));
                part.insert("format".into(), json!("wav"));
            }
        }
    }
    // Every size is known before the first picture is read, so one that is too
    // large costs nothing, and each gets its part of the room.
    let plans = reading(turn.clone(), move || {
        let plan = |data: String| Ok((Plan::of(&decoded(&data)?)?, data));
        pictures
            .into_iter()
            .map(plan)
            .collect::<Result<Vec<_>, String>>()
    })
    .await?;
    let mut pixels: u64 = plans.iter().map(|(plan, _)| plan.pixels()).sum();
    for (place, (plan, data)) in places.into_iter().zip(plans) {
        let share = room.left as u64 * plan.pixels() / pixels;
        pixels -= plan.pixels();
        let share = (share as usize / 4 * 3).min(largest);
        let memory = MEMORY
            .acquire_many(plan.memory.div_ceil(MIB) as u32)
            .await
            .expect("it is never closed");
        let png = reading((turn.clone(), memory), move || {
            plan.png(&decoded(&data)?, share)
        })
        .await?;
        let png = room.take(&png)?;
        match place {
            File::Picture(url) => *url = json!(format!("data:image/png;base64,{png}")),
            File::Typed(image) => {
                image.insert("encoding".into(), json!("png"));
                image.insert("data_base64".into(), json!(png));
            }
            File::Recording(_) => unreachable!("they are done"),
        }
    }
    Ok(room.written.saturating_sub(sent))
}

/// What the files that Pumas writes may take in the request, as base64.
struct Room {
    left: usize,
    written: usize,
}

impl Room {
    fn take(&mut self, file: &[u8]) -> Result<String, String> {
        let size = file.len().div_ceil(3) * 4;
        self.written += size;
        self.left = self.left.checked_sub(size).ok_or_else(|| {
            format!(
                "the files in this request are too large once unpacked: Pumas gives the model PNG \
                 images and WAV audio, and a request may hold {MAX_REQUEST_BODY_BYTES} bytes; send \
                 fewer or smaller files"
            )
        })?;
        Ok(STANDARD.encode(file))
    }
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

fn decoded(data: &str) -> Result<Vec<u8>, String> {
    STANDARD
        .decode(data)
        .map_err(|_| "an image is not standard padded base64".to_owned())
}

/// Read pictures off the async runtime. A codec cannot be interrupted, so what
/// it was `given` to use is kept until it is done.
async fn reading<T: Send + 'static>(
    given: impl Send + 'static,
    read: impl FnOnce() -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    tokio::task::spawn_blocking(move || {
        let _given = given;
        read()
    })
    .await
    .unwrap_or_else(|_| Err("an image could not be read".to_owned()))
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
        halves(24, 16)
    }

    fn halves(width: u32, height: u32) -> RgbImage {
        let half = width as usize / 2;
        let row = [[255, 0, 0].repeat(half), [0, 0, 255].repeat(half)].concat();
        RgbImage::from_raw(width, height, row.repeat(height as usize)).unwrap()
    }

    /// The same as a JPEG of a camera held on its side: it says that it has to
    /// be turned clockwise, which brings the red to the top.
    pub(crate) fn photo(width: u32, height: u32) -> Vec<u8> {
        let jpeg = encoded(&halves(width, height), ImageFormat::Jpeg);
        let exif = b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let length = u16::try_from(exif.len() + 2).unwrap().to_be_bytes();
        [&jpeg[..2], b"\xff\xe1", &length, exif, &jpeg[2..]].concat()
    }

    /// Whether a photo, written anew, is upright.
    pub(crate) fn is_upright(photo: &RgbImage) -> bool {
        let (width, height) = photo.dimensions();
        let Rgb([top, ..]) = photo.get_pixel(width / 2, height / 8);
        let Rgb([.., bottom]) = photo.get_pixel(width / 2, height - height / 8);
        *top > 200 && *bottom > 200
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

    fn picture_in(body: &Value) -> RgbImage {
        let url = body["messages"][0]["content"][0]["image_url"]["url"].as_str();
        let data = url.unwrap().strip_prefix("data:image/png;base64,");
        let file = STANDARD.decode(data.unwrap()).unwrap();
        image::load_from_memory_with_format(&file, ImageFormat::Png)
            .unwrap()
            .into_rgb8()
    }

    /// The file says that it holds a picture of another size.
    fn claiming(mut png: Vec<u8>, side: u32) -> Vec<u8> {
        png[16..20].copy_from_slice(&side.to_be_bytes());
        png[20..24].copy_from_slice(&side.to_be_bytes());
        let sum = crc32fast::hash(&png[12..29]);
        png[29..33].copy_from_slice(&sum.to_be_bytes());
        png
    }

    #[tokio::test]
    async fn a_large_picture_of_any_format_is_scaled_down() {
        // Of these, only the JPEG can be read at a smaller size.
        for format in [ImageFormat::Jpeg, ImageFormat::Png, ImageFormat::Bmp] {
            let wide = samples::encoded(&RgbImage::new(5000, 100), format);
            let body = rewritten(BodyRules::Chat, chat(&[image_part(&wide)]))
                .await
                .unwrap();
            assert_eq!(picture_in(&body).dimensions(), (4096, 81), "{format:?}");
        }
    }

    #[test]
    fn a_picture_that_is_too_large_to_read_is_refused_by_what_its_file_says() {
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let refused = Plan::of(&claiming(png, 60_000)).err().unwrap();
        assert!(refused.contains("60000x60000 pixels"), "{refused}");
        // What reading a photo takes is within the bound, and counted.
        let photo = Plan::of(&samples::photo(8000, 6000)).unwrap();
        assert!(photo.pixels() <= parts::MAX_PIXELS);
        assert!((200 * MIB..fresh_picture::MEMORY).contains(&photo.memory));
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
    async fn what_is_not_a_whole_file_is_refused_with_the_reason() {
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let sound = |data: &[u8]| {
            json!({"type": "input_audio",
                "input_audio": {"data": STANDARD.encode(data), "format": "wav"}})
        };
        for (part, reason) in [
            (image_part(&png[..60]), "could not be read"),
            (image_part(b"some words"), "PNG, JPEG, WebP, GIF or BMP"),
            (sound(b"some words"), "a WAV, MP3, AAC"),
        ] {
            let refused = rewritten(BodyRules::Chat, chat(&[part])).await.unwrap_err();
            assert!(refused.contains(reason), "{refused}");
        }
    }

    #[tokio::test]
    async fn pictures_that_grow_are_made_to_fit_in_the_request() {
        let mut state = 1_u32;
        let noise = RgbImage::from_fn(300, 300, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [red, green, blue, _] = state.to_be_bytes();
            Rgb([red, green, blue])
        });
        let jpeg = samples::encoded(&noise, ImageFormat::Jpeg);
        let sent = 2 * STANDARD.encode(&jpeg).len();
        let parts = [image_part(&jpeg), image_part(&jpeg)];
        // Two PNGs take 720,000 bytes. There is room for `room`.
        let within = async |room: usize| {
            let mut body = chat(&parts);
            let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
            let arrived = MAX_REQUEST_BODY_BYTES - SPARE - room + sent;
            rewrite_files(found, arrived)
                .await
                .map(|larger| (larger, body))
        };
        let (larger, body) = within(1_000_000).await.unwrap();
        assert!(larger > 0);
        assert_eq!(picture_in(&body).dimensions(), (300, 300));
        let (_, body) = within(200_000).await.unwrap();
        let (width, height) = picture_in(&body).dimensions();
        assert!(width == height && (100..300).contains(&width), "{width}");
        assert!(body.to_string().len() < 201_000);
        let refused = within(1_000).await.unwrap_err();
        assert!(refused.contains("too large once unpacked"), "{refused}");
    }
}
