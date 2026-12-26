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
use tokio::time::Instant;

const MIB: u64 = 1024 * 1024;

/// How many requests of one kind of caller have their files read at once, and
/// what their pictures take in memory, in MiB. Each kind waits only for its
/// own, and requests of the owner's own apps for none.
pub(crate) struct Readers {
    places: Semaphore,
    memory: Semaphore,
}

impl Readers {
    pub(crate) const PLACES: u32 = 2;

    pub(crate) const fn new() -> Self {
        Self {
            places: Semaphore::const_new(Self::PLACES as usize),
            memory: Semaphore::const_new((fresh_picture::MEMORY / MIB) as usize),
        }
    }

    /// Every place, so that a test has its requests wait.
    #[cfg(test)]
    pub(crate) async fn all(&self) -> SemaphorePermit<'_> {
        self.places.acquire_many(Self::PLACES).await.unwrap()
    }
}

/// What Pumas may add to a request before a runtime gets it.
const SPARE: usize = 64 * 1024;

type Turn = Arc<SemaphorePermit<'static>>;

/// Why files were not written anew.
#[derive(Debug)]
pub(crate) enum Unread {
    /// Those of other requests took all the time.
    Busy,
    /// What is wrong with them.
    Refused(String),
}

impl From<String> for Unread {
    fn from(reason: String) -> Self {
        Self::Refused(reason)
    }
}

/// `count` of what the files share, unless others hold it until `end`.
async fn share_of(
    all: &'static Semaphore,
    count: u32,
    end: Instant,
) -> Result<SemaphorePermit<'static>, Unread> {
    match tokio::time::timeout_at(end, all.acquire_many(count)).await {
        Ok(share) => Ok(share.expect("it is never closed")),
        Err(_) => Err(Unread::Busy),
    }
}

/// Put a file that Pumas wrote in the place of each of `files`, the files of a
/// body that arrived as `arrived` bytes. Says how much larger they are, or why
/// the request is refused. Dropping it ends it, apart from the picture that is
/// just being read.
pub(crate) async fn rewrite_files(
    files: Vec<File<'_>>,
    arrived: usize,
    readers: &'static Readers,
) -> Result<usize, Unread> {
    if files.is_empty() {
        return Ok(0);
    }
    let end = Instant::now() + ffmpeg::TIME_LIMIT;
    let rewritten = async {
        let turn = Arc::new(share_of(&readers.places, 1, end).await?);
        rewrite(files, arrived, &readers.memory, turn, end).await
    };
    tokio::time::timeout_at(end, rewritten)
        .await
        .unwrap_or_else(|_| Err(too_slow()))
}

fn too_slow() -> Unread {
    Unread::Refused(format!(
        "the files in this request were not read within {} seconds; send fewer or smaller files",
        ffmpeg::TIME_LIMIT.as_secs()
    ))
}

/// For each of many files that take no time by themselves.
fn in_time(end: Instant) -> Result<(), Unread> {
    (Instant::now() < end).then_some(()).ok_or_else(too_slow)
}

async fn rewrite(
    files: Vec<File<'_>>,
    arrived: usize,
    memory: &'static Semaphore,
    turn: Turn,
    end: Instant,
) -> Result<usize, Unread> {
    let sent: usize = files.iter().map(|file| encoded(file).len()).sum();
    let rest = arrived.saturating_sub(sent) + SPARE;
    let mut room = Room {
        left: MAX_REQUEST_BODY_BYTES.saturating_sub(rest),
        written: 0,
    };
    let mut places = Vec::new();
    let mut pictures = Vec::new();
    let mut largest = usize::MAX;
    let mut masked = false;
    for file in files {
        in_time(end)?;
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
                masked |= image.get("role").is_some_and(|role| role == "mask");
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
    let mut planned = Vec::new();
    for data in pictures {
        in_time(end)?;
        let plan = move || {
            let plan = Plan::of(&decoded(&data)?)?;
            Ok(Arc::new(Picture { plan, data }))
        };
        planned.push(reading(turn.clone(), plan).await?);
    }
    let pictures = planned;
    let mut pixels: u64 = pictures.iter().map(|picture| picture.plan.pixels()).sum();
    let mut places = places.into_iter();
    // A mask has the size of its picture, so the two are scaled alike.
    let alike = if masked { pictures.len() } else { 1 };
    for pictures in pictures.chunks(alike.max(1)) {
        let share = |picture: &Arc<Picture>| {
            let share = room.left as u64 * picture.plan.pixels() / pixels;
            (share as usize / 4 * 3).min(largest)
        };
        let rooms: Vec<usize> = pictures.iter().map(share).collect();
        pixels -= pictures
            .iter()
            .map(|picture| picture.plan.pixels())
            .sum::<u64>();
        for png in scaled_alike(pictures, &rooms, memory, &turn, end).await? {
            let png = room.take(&png)?;
            match places.next() {
                Some(File::Picture(url)) => *url = json!(format!("data:image/png;base64,{png}")),
                Some(File::Typed(image)) => {
                    image.insert("encoding".into(), json!("png"));
                    image.insert("data_base64".into(), json!(png));
                }
                Some(File::Recording(_)) | None => unreachable!("only pictures have a place"),
            }
        }
    }
    Ok(room.written.saturating_sub(sent))
}

/// A picture still to be read, its file as base64.
struct Picture {
    plan: Plan,
    data: String,
}

/// The PNGs of `pictures`, all scaled down by the same ratio, so that each
/// fits into its part of `rooms`.
async fn scaled_alike(
    pictures: &[Arc<Picture>],
    rooms: &[usize],
    memory: &'static Semaphore,
    turn: &Turn,
    end: Instant,
) -> Result<Vec<Vec<u8>>, Unread> {
    let ratios = pictures.iter().map(|picture| picture.plan.ratio);
    let mut ratio = ratios.fold(1.0, f64::min);
    let mut written = Vec::new();
    while let Some(picture) = pictures.get(written.len()).cloned() {
        let room = rooms[written.len()];
        let needed = picture.plan.memory.div_ceil(MIB) as u32;
        let memory = share_of(memory, needed, end).await?;
        let (png, reached) = reading((turn.clone(), memory), move || {
            let file = decoded(&picture.data)?;
            picture.plan.png(&file, room, ratio)
        })
        .await?;
        // One that had to get smaller takes those before it along.
        if reached < ratio && !written.is_empty() {
            written.clear();
        } else {
            written.push(png);
        }
        ratio = reached;
    }
    Ok(written)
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

    /// The EXIF block of a picture that has to be turned clockwise.
    pub(crate) const TURNED: &[u8] =
        b"Exif\0\0II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";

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
        let length = u16::try_from(TURNED.len() + 2).unwrap().to_be_bytes();
        [&jpeg[..2], b"\xff\xe1", &length, TURNED, &jpeg[2..]].concat()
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

    static READERS: Readers = Readers::new();

    fn told(unread: Unread) -> String {
        match unread {
            Unread::Refused(reason) => reason,
            Unread::Busy => "busy".into(),
        }
    }

    async fn rewritten(rules: BodyRules, mut body: Value) -> Result<Value, String> {
        let arrived = body.to_string().len();
        let found = files(rules, body.as_object_mut().unwrap());
        let written = rewrite_files(found, arrived, &READERS).await;
        written.map_err(told)?;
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

    /// A picture that no format makes smaller.
    fn noise(width: u32, height: u32) -> RgbImage {
        let mut state = 1_u32;
        RgbImage::from_fn(width, height, |_, _| {
            state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let [red, green, blue, _] = state.to_be_bytes();
            Rgb([red, green, blue])
        })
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
    async fn a_picture_and_its_mask_keep_the_same_size() {
        // The picture is too large as a PNG and the mask is not, either way
        // round.
        let source = samples::encoded(&noise(1900, 1900), ImageFormat::Jpeg);
        let mask = samples::encoded(
            &RgbImage::from_pixel(1900, 1900, Rgb([255; 3])),
            ImageFormat::Png,
        );
        let part = |file: &[u8], encoding: &str| json!({"kind": "image", "encoding": encoding, "data_base64": STANDARD.encode(file)});
        let source = part(&source, "jpeg");
        let mut mask = part(&mask, "png");
        mask["role"] = json!("mask");
        for parts in [[source.clone(), mask.clone()], [mask, source]] {
            let body = json!({"input": {"kind": "prompt", "parts": parts}});
            let body = rewritten(BodyRules::Typed, body).await.unwrap();
            let size = |part: usize| {
                let data = body["input"]["parts"][part]["data_base64"]
                    .as_str()
                    .unwrap();
                let file = STANDARD.decode(data).unwrap();
                assert!(file.len() <= parts::MAX_IMAGE_BYTES);
                image::load_from_memory(&file)
                    .unwrap()
                    .into_rgb8()
                    .dimensions()
            };
            assert_eq!(size(0), size(1));
            assert!((1000..1900).contains(&size(0).0), "{:?}", size(0));
        }
    }

    /// Whoever has a place, and only waits for the memory of others, is no
    /// different. A file that takes all the time by itself is refused.
    #[tokio::test(start_paused = true)]
    async fn only_waiting_for_others_is_told_as_being_busy() {
        static OWN: Readers = Readers::new();
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let mut body = chat(&[image_part(&png)]);
        let all = OWN.memory.available_permits() as u32;
        let _memory = OWN.memory.acquire_many(all).await.unwrap();
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        let refused = rewrite_files(found, 0, &OWN).await.unwrap_err();
        assert!(matches!(refused, Unread::Busy), "{refused:?}");
    }

    #[tokio::test(start_paused = true)]
    async fn waiting_for_a_place_has_a_limit_and_each_kind_of_caller_has_its_own() {
        // Readers of its own: with a stopped clock, waiting for another test
        // takes no time and all of the limit.
        static BUSY: Readers = Readers::new();
        static OTHER: Readers = Readers::new();
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let mut body = chat(&[image_part(&png)]);
        let _all = BUSY.all().await;
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        let refused = rewrite_files(found, 0, &BUSY).await.unwrap_err();
        assert!(matches!(refused, Unread::Busy), "{refused:?}");
        let mut body = chat(&[image_part(&png)]);
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        rewrite_files(found, 0, &OTHER).await.unwrap();
    }

    #[tokio::test]
    async fn files_that_are_still_to_be_looked_at_after_the_time_are_not() {
        static OWN: Readers = Readers::new();
        let png = samples::encoded(&samples::picture(), ImageFormat::Png);
        let mut body = chat(&vec![image_part(&png); 3]);
        let before = body.clone();
        let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
        let end = Instant::now();
        let turn = Arc::new(share_of(&OWN.places, 1, end).await.unwrap());
        let refused = rewrite(found, 0, &OWN.memory, turn, end).await;
        assert!(told(refused.unwrap_err()).contains("were not read within"));
        assert_eq!(body, before);
        // Its place is free again.
        assert_eq!(OWN.places.available_permits(), Readers::PLACES as usize);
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
        let jpeg = samples::encoded(&noise(300, 300), ImageFormat::Jpeg);
        let sent = 2 * STANDARD.encode(&jpeg).len();
        let parts = [image_part(&jpeg), image_part(&jpeg)];
        // Two PNGs take 720,000 bytes. There is room for `room`.
        let within = async |room: usize| {
            let mut body = chat(&parts);
            let found = files(BodyRules::Chat, body.as_object_mut().unwrap());
            let arrived = MAX_REQUEST_BODY_BYTES - SPARE - room + sent;
            rewrite_files(found, arrived, &READERS)
                .await
                .map_err(told)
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
