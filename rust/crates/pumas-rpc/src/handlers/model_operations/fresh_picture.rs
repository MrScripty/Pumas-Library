//! A picture from another computer, as a PNG that Pumas wrote (ADR 0005).
//!
//! Its size is read first. That says what reading it may take in memory, and
//! what it is scaled down to when it is larger than Pumas passes on.

use super::parts::{MAX_DIMENSION, MAX_PIXELS};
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

/// A picture is not made smaller than this to save room.
const SMALLEST_SIDE: u32 = 64;

/// Cameras and editors write about ten passes over a progressive JPEG.
const MOST_JPEG_SCANS: u32 = 100;

const UNREADABLE: &str =
    "an image could not be read; send a complete PNG, JPEG, WebP, GIF or BMP file";

fn unreadable<E>(_: E) -> String {
    UNREADABLE.to_owned()
}

type Size = (u32, u32);

fn pixels((width, height): Size) -> u64 {
    u64::from(width) * u64::from(height)
}

/// How a picture is going to be read, from what its file says about itself.
pub(super) struct Plan {
    format: ImageFormat,
    /// The size to pass on, before the picture is turned.
    to: Size,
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
            (size, memory(&*decoder, own))
        };
        if pixels(size) == 0 {
            return Err(UNREADABLE.to_owned());
        }
        let to = fitted(size);
        // The picture, turned, and its file.
        let memory = reading.saturating_add(3 * 4 * pixels(to));
        if memory > MEMORY {
            return Err(format!(
                "an image is {}x{} pixels, more than can be read here; send a smaller one",
                size.0, size.1
            ));
        }
        Ok(Self { format, to, memory })
    }

    /// The pixels that are passed on, unless there is no room for them.
    pub(super) fn pixels(&self) -> u64 {
        pixels(self.to)
    }

    /// The PNG: upright, 8 bits per channel, one frame and no metadata. It is
    /// scaled down until it has at most `room` bytes.
    pub(super) fn png(&self, file: &[u8], room: usize) -> Result<Vec<u8>, String> {
        let mut image = self.read(file)?;
        loop {
            let png = encode(&image).map_err(unreadable)?;
            let largest = image.width().max(image.height());
            if png.len() <= room || largest <= SMALLEST_SIDE {
                return Ok(png);
            }
            let ratio = (room as f64 / png.len() as f64).sqrt() * 0.95;
            let ratio = ratio.max(f64::from(SMALLEST_SIDE) / f64::from(largest));
            let (width, height) = scaled((image.width(), image.height()), ratio);
            image = image.resize_exact(width, height, FilterType::Triangle);
        }
    }

    fn read(&self, file: &[u8]) -> Result<DynamicImage, String> {
        let (image, orientation) = if self.format == ImageFormat::Jpeg {
            let image = read_jpeg(file, self.to).map_err(unreadable)?;
            (image, jpeg_orientation(file))
        } else {
            let (mut decoder, _) = open(self.format, file).map_err(unreadable)?;
            decoder.set_limits(limits()).map_err(unreadable)?;
            let orientation = decoder.orientation().ok();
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

/// `size`, scaled down to what Pumas passes on where it is larger.
fn fitted(size: Size) -> Size {
    let side = f64::from(MAX_DIMENSION) / f64::from(size.0.max(size.1));
    let area = (MAX_PIXELS as f64 / pixels(size) as f64).sqrt();
    match side.min(area) {
        ratio if ratio < 1.0 => scaled(size, ratio),
        _ => size,
    }
}

fn scaled((width, height): Size, ratio: f64) -> Size {
    let side = |side: u32| ((f64::from(side) * ratio) as u32).max(1);
    (side(width), side(height))
}

fn limits() -> Limits {
    let mut limits = Limits::default();
    limits.max_alloc = Some(MEMORY);
    limits
}

/// The decoder of a file that is no JPEG, and the bytes for each pixel that it
/// takes beside those it gives.
fn open(format: ImageFormat, file: &[u8]) -> ImageResult<(Box<dyn ImageDecoder + '_>, u64)> {
    let file = Cursor::new(file);
    Ok(match format {
        ImageFormat::Png => (Box::new(png::PngDecoder::with_limits(file, limits())?), 0),
        ImageFormat::WebP => {
            let decoder = WebPDecoder::new(file)?;
            // A frame, and the picture it is put into; or alpha beside colour.
            let twice = decoder.has_animation() || decoder.color_type().has_alpha();
            (Box::new(decoder), if twice { 8 } else { 4 })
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
