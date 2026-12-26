//! A picture from another computer, as a PNG that Pumas wrote (ADR 0005).
//!
//! Its size is read first. That says what reading it may take in memory, and
//! what it is scaled down to when it is larger than Pumas passes on.

use super::parts::{MAX_DIMENSION, MAX_PIXELS};
use super::webp_codes;
use image::{
    codecs::{bmp::BmpDecoder, gif::GifDecoder, png, webp::WebPDecoder},
    imageops::FilterType,
    metadata::Orientation,
    ColorType, DynamicImage, ImageDecoder, ImageEncoder as _, ImageFormat, ImageResult, Limits,
    RgbImage,
};
use std::io::Cursor;
use turbojpeg::{DecompressHeader, Decompressor, PixelFormat, ScalingFactor, Subsamp};

/// What the pictures that are read at the same time may take in memory
/// together. A photo of 50 megapixels takes less.
pub(super) const MEMORY: u64 = 512 * 1024 * 1024;

/// What a file may say beside its pixels, such as a profile or a text.
const METADATA: u64 = 16 * 1024 * 1024;

/// A picture is not made smaller than this to save room.
const SMALLEST_SIDE: u32 = 64;

/// Cameras and editors write about ten passes over a progressive JPEG.
const MOST_JPEG_SCANS: u32 = 100;

const UNREADABLE: &str =
    "an image could not be read; send a complete PNG, JPEG, WebP, GIF or BMP file";

fn unreadable<E>(_: E) -> String {
    UNREADABLE.to_owned()
}

pub(super) type Size = (u32, u32);

fn pixels((width, height): Size) -> u64 {
    u64::from(width) * u64::from(height)
}

/// How a picture is going to be read, from what its file says about itself.
pub(super) struct Plan {
    format: ImageFormat,
    /// The size to pass on, before the picture is turned, and how much smaller
    /// than the picture that is.
    to: Size,
    pub(super) ratio: f64,
    /// The bytes that reading and writing it may take.
    pub(super) memory: u64,
}

impl Plan {
    /// Reads no pixels.
    pub(super) fn of(file: &[u8]) -> Result<Self, String> {
        let format = image::guess_format(file).map_err(unreadable)?;
        let (size, reading) = if format == ImageFormat::Jpeg {
            let header = Decompressor::new()
                .and_then(|mut decoder| decoder.read_header(file))
                .map_err(unreadable)?;
            let side = |side: usize| u32::try_from(side).map_err(unreadable);
            let size = (side(header.width)?, side(header.height)?);
            (size, jpeg_memory(&header, size))
        } else {
            let (decoder, own) = open(format, file).map_err(unreadable)?;
            let size = decoder.dimensions();
            let reading = METADATA.saturating_add(memory(&*decoder, own));
            drop(decoder);
            if !frames_fit(format, file, size).ok_or(UNREADABLE)? {
                return Err(
                    "an image holds a frame that is larger than the image; send it as PNG or JPEG"
                        .to_owned(),
                );
            }
            (size, reading)
        };
        let codes = match format {
            ImageFormat::WebP if reading <= MEMORY => {
                webp_codes::memory(file, size, MEMORY).ok_or(UNREADABLE)?
            }
            _ => 0,
        };
        if pixels(size) == 0 {
            return Err(UNREADABLE.to_owned());
        }
        let ratio = fitting(size);
        let to = scaled(size, ratio);
        // The picture, turned, and its new file; or the picture, scaled down
        // once more to save room.
        let writing = reading.saturating_add(3 * 4 * pixels(to));
        let memory = writing.max((4 + 16 + 4) * pixels(to)) + file.len() as u64;
        let with_codes = memory.saturating_add(codes);
        if memory <= MEMORY && with_codes > MEMORY {
            return Err(
                "a lossless WebP image takes more memory to read than there is here; send it as \
                 PNG or JPEG"
                    .to_owned(),
            );
        }
        if memory > MEMORY {
            return Err(format!(
                "an image is {}x{} pixels, more than can be read here; send a smaller one",
                size.0, size.1
            ));
        }
        Ok(Self {
            format,
            to,
            ratio,
            memory: with_codes,
        })
    }

    /// The pixels that are passed on, unless there is no room for them.
    pub(super) fn pixels(&self) -> u64 {
        pixels(self.to)
    }

    /// The PNG: upright, 8 bits per channel, one frame and no metadata. It is
    /// scaled down by `ratio`, and further until it has at most `room` bytes.
    /// Says by how much it was.
    pub(super) fn png(
        &self,
        file: &[u8],
        room: usize,
        mut ratio: f64,
    ) -> Result<(Vec<u8>, f64), String> {
        let mut image = self.read(file)?;
        let read = (image.width(), image.height());
        ratio = ratio.min(self.ratio);
        loop {
            let size = scaled(read, ratio / self.ratio);
            if size != (image.width(), image.height()) {
                image = image.resize_exact(size.0, size.1, FilterType::Triangle);
            }
            let png = encode(&image).map_err(unreadable)?;
            let largest = size.0.max(size.1);
            if png.len() <= room || largest <= SMALLEST_SIDE {
                return Ok((png, ratio));
            }
            let less = (room as f64 / png.len() as f64).sqrt() * 0.95;
            ratio *= less.max(f64::from(SMALLEST_SIDE) / f64::from(largest));
        }
    }

    fn read(&self, file: &[u8]) -> Result<DynamicImage, String> {
        let (image, orientation) = if self.format == ImageFormat::Jpeg {
            let image = read_jpeg(file, self.to).map_err(unreadable)?;
            (image, jpeg_orientation(file))
        } else {
            let (mut decoder, _) = open(self.format, file).map_err(unreadable)?;
            decoder
                .set_limits(limits(self.memory))
                .map_err(unreadable)?;
            // This one would make room for as much as the file says it has.
            let orientation = match self.format {
                ImageFormat::WebP => webp_orientation(file),
                _ => decoder.orientation().ok(),
            };
            let image = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
            (image, orientation)
        };
        let image = if image.color().has_alpha() {
            DynamicImage::from(image.into_rgba8())
        } else {
            DynamicImage::from(image.into_rgb8())
        };
        let mut image = if (image.width(), image.height()) == self.to {
            image
        } else {
            image.resize_exact(self.to.0, self.to.1, FilterType::Triangle)
        };
        image.apply_orientation(orientation.unwrap_or(Orientation::NoTransforms));
        Ok(image)
    }
}

/// How much smaller Pumas passes on a picture of `size`; 1 for one that is
/// small enough.
fn fitting(size: Size) -> f64 {
    let side = f64::from(MAX_DIMENSION) / f64::from(size.0.max(size.1));
    let area = (MAX_PIXELS as f64 / pixels(size) as f64).sqrt();
    side.min(area).min(1.0)
}

fn fitted(size: Size) -> Size {
    scaled(size, fitting(size))
}

fn scaled((width, height): Size, ratio: f64) -> Size {
    let side = |side: u32| ((f64::from(side) * ratio) as u32).max(1);
    (side(width), side(height))
}

fn limits(memory: u64) -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(memory);
    limits
}

/// The decoder of a file that is no JPEG, and the bytes for each pixel that it
/// takes beside those it gives.
fn open(format: ImageFormat, file: &[u8]) -> ImageResult<(Box<dyn ImageDecoder + '_>, u64)> {
    let file = Cursor::new(file);
    Ok(match format {
        ImageFormat::Png => {
            let decoder = png::PngDecoder::with_limits(file, limits(METADATA))?;
            (Box::new(decoder), 0)
        }
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(file)?;
            // A frame, and the picture it is put into; or alpha beside colour.
            let twice = decoder.has_animation() || decoder.color_type().has_alpha();
            // And one for what a lossless one says of each part of the picture.
            (Box::new(decoder), if twice { 9 } else { 5 })
        }
        ImageFormat::Gif => (Box::new(GifDecoder::new(file)?), 4),
        ImageFormat::Bmp => (Box::new(BmpDecoder::new(file)?), 0),
        other => {
            return Err(image::ImageError::Unsupported(
                image::error::ImageFormatHint::from(other).into(),
            ))
        }
    })
}

/// Whether no frame is larger than the picture of `size` that it belongs to.
/// The decoders make room for a frame by what it says itself.
fn frames_fit(format: ImageFormat, file: &[u8], size: Size) -> Option<bool> {
    let fits = |frame: Size| frame.0 <= size.0 && frame.1 <= size.1;
    match format {
        ImageFormat::Gif => gif_frame(file).map(fits),
        ImageFormat::WebP => Some(webp_frames(file).all(fits)),
        _ => Some(true),
    }
}

fn sizes(file: &[u8], at: usize) -> Option<Size> {
    let bytes = file.get(at..at + 4)?;
    let side = |low: usize| u32::from(u16::from_le_bytes([bytes[low], bytes[low + 1]]));
    Some((side(0), side(2)))
}

/// The size of the first frame, the one that is read.
fn gif_frame(file: &[u8]) -> Option<Size> {
    let colors = match file.get(10)? {
        flags if flags & 0x80 != 0 => 3 << ((flags & 7) + 1),
        _ => 0,
    };
    let mut at = 13 + colors;
    loop {
        match file.get(at)? {
            // An extension: its label, and parts up to an empty one.
            0x21 => {
                at += 2;
                while let length @ 1.. = usize::from(*file.get(at)?) {
                    at += 1 + length;
                }
                at += 1;
            }
            // Its place comes before its size.
            0x2c => return sizes(file, at + 5),
            _ => return None,
        }
    }
}

/// The name and the content of each block of a WebP file, from `rest` on. Of
/// one that says it is longer than the file, what there is.
pub(super) fn webp_blocks(mut rest: &[u8]) -> impl Iterator<Item = (&[u8], &[u8])> {
    std::iter::from_fn(move || {
        let (name, after) = rest.split_at_checked(4)?;
        let (length, after) = after.split_first_chunk::<4>()?;
        let length = u32::from_le_bytes(*length) as usize;
        let block = &after[..length.min(after.len())];
        rest = after.get(length + length % 2..).unwrap_or_default();
        Some((name, block))
    })
}

/// The sizes of the lossy frames. The decoder compares the others itself
/// before it makes room for them.
fn webp_frames(file: &[u8]) -> impl Iterator<Item = Size> + '_ {
    webp_blocks(file.get(12..).unwrap_or_default())
        .flat_map(|(name, block)| {
            // A frame of an animation: its place and size, then its blocks.
            let within = match name {
                b"ANMF" => block.get(16..),
                _ => None,
            };
            std::iter::once((name, block)).chain(webp_blocks(within.unwrap_or_default()))
        })
        .filter(|(name, _)| *name == b"VP8 ")
        .filter_map(|(_, frame)| sizes(frame, 6))
        // Their upper two bits say how to show the frame.
        .map(|(width, height)| (width & 0x3fff, height & 0x3fff))
}

fn webp_orientation(file: &[u8]) -> Option<Orientation> {
    let (_, exif) = webp_blocks(file.get(12..)?).find(|(name, _)| *name == b"EXIF")?;
    // Some programs write it as a JPEG has it.
    Orientation::from_exif_chunk(exif.strip_prefix(b"Exif\0\0").unwrap_or(exif))
}

/// The memory for reading a picture that `decoder` opened and scaling it.
fn memory(decoder: &dyn ImageDecoder, own: u64) -> u64 {
    let size = decoder.dimensions();
    let color = decoder.color_type();
    let given = decoder.total_bytes();
    let eight_bit = pixels(size) * if color.has_alpha() { 4 } else { 3 };
    let converting = match color {
        ColorType::Rgb8 | ColorType::Rgba8 => 0,
        _ => eight_bit,
    };
    let reading = given.saturating_add(converting.max(pixels(size).saturating_mul(own)));
    reading.max(eight_bit.saturating_add(scaling(size, fitted(size))))
}

/// The scaling goes by way of rows of the old width, of four floats a pixel.
fn scaling(from: Size, to: Size) -> u64 {
    if from == to {
        0
    } else {
        pixels((from.0, to.1)) * 16
    }
}

/// The memory for reading a JPEG. A progressive one is held whole, as numbers
/// of two bytes; others may be too.
fn jpeg_memory(header: &DecompressHeader, size: Size) -> u64 {
    let held = match header.subsamp {
        Subsamp::Gray => 2,
        Subsamp::Sub2x2 | Subsamp::Sub4x1 | Subsamp::Sub1x4 => 3,
        Subsamp::Sub2x1 | Subsamp::Sub1x2 => 4,
        Subsamp::None => 6,
        _ => 8,
    };
    let to = fitted(size);
    let read = header.scaled(jpeg_scale(header, to));
    let read = (read.width as u32, read.height as u32);
    pixels(size) * held + pixels(read) * 3 + scaling(read, to)
}

/// The smallest size at which the decoder can give a picture of `to`.
fn jpeg_scale(header: &DecompressHeader, to: Size) -> ScalingFactor {
    let enough = |factor: &ScalingFactor| {
        let read = header.scaled(*factor);
        read.width >= to.0 as usize && read.height >= to.1 as usize
    };
    (1..8)
        .map(|eighths| ScalingFactor::new(eighths, 8))
        .find(|factor| !header.is_lossless && enough(factor))
        .unwrap_or(ScalingFactor::ONE)
}

/// A JPEG, at `to` or larger. The library takes a warning, such as for a part
/// that is missing, as an error.
fn read_jpeg(file: &[u8], to: Size) -> turbojpeg::Result<DynamicImage> {
    let mut decoder = Decompressor::new()?;
    decoder.set_scan_limit(MOST_JPEG_SCANS)?;
    let header = decoder.read_header(file)?;
    let scale = jpeg_scale(&header, to);
    decoder.set_scaling_factor(scale)?;
    let read = header.scaled(scale);
    let mut image = RgbImage::new(read.width as u32, read.height as u32);
    let output = turbojpeg::Image {
        pixels: image.as_flat_samples_mut().samples,
        width: read.width,
        pitch: read.width * 3,
        height: read.height,
        format: PixelFormat::RGB,
    };
    decoder.decompress(file, output)?;
    Ok(image.into())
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

fn encode(image: &DynamicImage) -> ImageResult<Vec<u8>> {
    let mut file = Vec::new();
    png::PngEncoder::new(&mut file).write_image(
        image.as_bytes(),
        image.width(),
        image.height(),
        image.color().into(),
    )?;
    Ok(file)
}

#[cfg(test)]
mod tests {
    use super::super::fresh_media::samples::{encoded, is_upright, picture, TURNED};
    use super::*;

    fn reason(file: &[u8]) -> String {
        Plan::of(file).err().unwrap()
    }

    #[test]
    fn what_reading_takes_covers_the_file_and_scaling_it_down_again() {
        for format in [ImageFormat::Png, ImageFormat::Jpeg, ImageFormat::WebP] {
            let file = encoded(&RgbImage::new(2000, 2000), format);
            let plan = Plan::of(&file).unwrap();
            let again = 24 * pixels((2000, 2000)) + file.len() as u64;
            assert!((again..MEMORY).contains(&plan.memory), "{format:?}");
            let (png, ratio) = plan.png(&file, 1 << 20, 0.5).unwrap();
            let size = image::load_from_memory(&png).unwrap().into_rgb8();
            assert_eq!((size.dimensions(), ratio), ((1000, 1000), 0.5));
        }
    }

    #[test]
    fn what_a_png_says_beside_its_pixels_has_a_limit() {
        let png = encoded(&picture(), ImageFormat::Png);
        let with_text = |length: u64| {
            let text = [&b"tEXta\0"[..], &vec![b'a'; length as usize]].concat();
            let sum = crc32fast::hash(&text).to_be_bytes();
            let length = (text.len() as u32 - 4).to_be_bytes();
            [&png[..33], &length, &text, &sum, &png[33..]].concat()
        };
        assert!(Plan::of(&with_text(1 << 20)).is_ok());
        assert_eq!(reason(&with_text(METADATA)), UNREADABLE);
    }

    /// A WebP file in the extended form, which has a size of its own.
    fn webp(flags: u8, size: Size, blocks: &[(&[u8; 4], &[u8])]) -> Vec<u8> {
        let side = |side: u32| (side - 1).to_le_bytes();
        let about = [&[flags, 0, 0, 0], &side(size.0)[..3], &side(size.1)[..3]].concat();
        let mut file = b"WEBP".to_vec();
        for (name, block) in [&[(b"VP8X", &about[..])], blocks].concat() {
            file.extend_from_slice(name);
            file.extend_from_slice(&(block.len() as u32).to_le_bytes());
            file.extend_from_slice(block);
            file.resize(file.len().next_multiple_of(2), 0);
        }
        [&b"RIFF"[..], &(file.len() as u32).to_le_bytes(), &file].concat()
    }

    #[test]
    fn the_tables_of_the_picture_that_the_decoder_reads_are_counted() {
        const SIZE: Size = (64, 48);
        const ANIMATED: u8 = 2;
        // One block, without what a file has before it.
        let data = |parts| webp_codes::tests::with_tables(SIZE, parts)[20..].to_vec();
        let (few, many) = (data(2), data(300));
        let framed = |data: &[u8]| {
            let mut frame = [0; 16].to_vec();
            frame[6] = SIZE.0 as u8 - 1;
            frame[9] = SIZE.1 as u8 - 1;
            // The block as it is in a file, after the header.
            frame.extend_from_slice(&webp(0, SIZE, &[(b"VP8L", data)])[30..]);
            frame
        };
        let (few_framed, many_framed) = (framed(&few), framed(&many));
        let count = |flags, blocks: &[(&[u8; 4], &[u8])]| {
            let file = webp(flags, SIZE, blocks);
            let tables = webp_codes::memory(&file, SIZE, u64::MAX);
            assert!(tables.is_none() || image::load_from_memory(&file).is_ok());
            tables
        };
        let of_few = count(0, &[(b"VP8L", &few)]).unwrap();
        let of_many = count(0, &[(b"VP8L", &many)]).unwrap();
        assert!(of_many > 100 * of_few);

        // The first frame counts, not the next or a still picture beside it.
        let anim: (&[u8; 4], &[u8]) = (b"ANIM", &[0; 6]);
        let first_many = [anim, (b"ANMF", &many_framed), (b"ANMF", &few_framed)];
        assert_eq!(count(ANIMATED, &first_many), Some(of_many));
        let beside = [(b"VP8L", &few[..]), anim, (b"ANMF", &many_framed)];
        assert_eq!(count(ANIMATED, &beside), Some(of_many));
        let beside = [anim, (b"ANMF", &few_framed), (b"VP8L", &many)];
        assert_eq!(count(ANIMATED, &beside), Some(of_few));

        // Frames that the header does not tell of, and the other way round.
        for blocks in [
            [(b"ANMF", &few_framed[..]), (b"VP8L", &many)],
            [(b"VP8L", &many), (b"ANMF", &few_framed)],
        ] {
            assert_eq!(count(0, &blocks), None);
            assert_eq!(reason(&webp(0, SIZE, &blocks)), UNREADABLE);
        }
        assert_eq!(count(ANIMATED, &[anim, (b"VP8L", &few)]), None);
    }

    #[test]
    fn a_frame_larger_than_its_picture_is_refused_before_it_is_read() {
        let mut gif = encoded(&picture(), ImageFormat::Gif);
        assert_eq!(gif_frame(&gif), Some((24, 16)));
        assert!(Plan::of(&gif).is_ok());
        gif[6..10].copy_from_slice(&[24, 0, 8, 0]);
        assert!(reason(&gif).contains("larger than the image"));

        let frame = b"\0\0\0\x9d\x01\x2a\x18\0\x10\0";
        let place = [0; 16];
        let animated = [&place[..], b"VP8 \x0a\0\0\0", frame].concat();
        for (flags, blocks) in [
            (0, &[(b"VP8 ", &frame[..])][..]),
            (2, &[(b"ANIM", &[0; 6][..]), (b"ANMF", &animated)]),
        ] {
            assert!(Plan::of(&webp(flags, (24, 16), blocks)).is_ok());
            let refused = reason(&webp(flags, (24, 8), blocks));
            assert!(refused.contains("larger than the image"), "{refused}");
        }
    }

    #[test]
    fn the_code_tables_of_a_lossless_webp_are_counted() {
        let size = (256, 256);
        let plan = |parts| Plan::of(&webp_codes::tests::with_tables(size, parts));
        let few = plan(1).unwrap().memory;
        let many = webp_codes::tests::with_tables(size, 2000);
        let plan_of_many = plan(2000).unwrap();
        assert!(plan_of_many.memory - few > 2000 * 5 * 2048);
        assert!(plan_of_many.png(&many, 1 << 20, 1.0).is_ok());
        let refused = plan(1 << 16).err().unwrap();
        assert!(refused.contains("send it as PNG or JPEG"), "{refused}");
    }

    #[test]
    fn a_webp_photo_is_turned_by_its_own_bytes() {
        let picture = RgbImage::from_fn(240, 160, |x, _| match x {
            ..120 => image::Rgb([255, 0, 0]),
            _ => image::Rgb([0, 0, 255]),
        });
        let simple = encoded(&picture, ImageFormat::WebP);
        assert_eq!(&simple[12..16], b"VP8L");
        let length = u32::from_le_bytes(simple[16..20].try_into().unwrap()) as usize;
        let pixels = &simple[20..20 + length];
        for exif in [TURNED, &TURNED[6..]] {
            let mut photo = webp(8, (240, 160), &[(b"VP8L", pixels), (b"EXIF", exif)]);
            let read = |photo: &[u8]| {
                let (png, _) = Plan::of(photo).unwrap().png(photo, 1 << 20, 1.0).unwrap();
                image::load_from_memory(&png).unwrap().into_rgb8()
            };
            assert_eq!(read(&photo).dimensions(), (160, 240));
            assert!(is_upright(&read(&photo)));
            // One that says it is longer than the file gives what is there.
            let length = photo.len() - exif.len() - 4;
            photo[length..length + 4].copy_from_slice(&u32::MAX.to_le_bytes());
            assert!(is_upright(&read(&photo)));
        }
    }
}
