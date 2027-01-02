//! The area a mask keeps, after an edit (`docs/contracts/model-operations-v1.md`,
//! "Masks").
//!
//! An engine decodes the whole picture again, so what a mask keeps comes back
//! slightly changed. [`restore`] is the one step, after every engine, that
//! puts the source's own pixels back: a pixel the mask does not mark is the
//! source's, bit for bit. The change fades in over the first pixels inside
//! the marked area, where the engine's colours would otherwise start with a
//! visible line. An engine adapter calls it and adds nothing of its own.
use super::parts::{self, EncodedImage, ImagePrompt, Window};
use super::types::*;
use base64::{engine::general_purpose::STANDARD, Engine};
use image::codecs::png::{CompressionType, FilterType, PngDecoder, PngEncoder};
use image::{
    imageops, DynamicImage, ImageBuffer, ImageDecoder, ImageEncoder, ImageError, ImageResult, Rgba,
};
use std::io::Cursor;

/// Holds any picture this step meets without loss, 8 bits or 16.
type Picture = ImageBuffer<Rgba<u16>, Vec<u16>>;

/// The marked pixel, counted from the kept area, that is the engine's alone;
/// the ones before it are mixed with the source. Image models work on cells of
/// 8 pixels, so the smallest mark they can see keeps an unmixed middle.
const FADE: u8 = 4;
/// What a PNG says its numbers mean, besides a profile, and how long each is.
/// Readers may refuse a file with one of another length, or two of a kind.
const COLOUR_CHUNKS: [(&[u8; 4], usize); 4] =
    [(b"cICP", 4), (b"sRGB", 1), (b"gAMA", 4), (b"cHRM", 32)];
/// What `sd-server` writes about a generation (its prompt and settings).
const TEXT_CHUNKS: [&[u8]; 3] = [b"tEXt", b"zTXt", b"iTXt"];
/// The signature and `IHDR`, which come first in every PNG.
const PNG_HEADER: usize = 8 + 25;

/// The result of a masked edit with the source's pixels back in the area its
/// mask keeps, and what was done there. Any other result is left as it is.
pub(super) async fn restore(
    request: &OperationRequest,
    result: OperationResult,
) -> Result<OperationResult, Rejection> {
    let OperationOptions::ImageGeneration { width, height, .. } = request.options else {
        return Ok(result);
    };
    let ImagePrompt {
        image: Some(source),
        mask: Some(mask),
        ..
    } = parts::image_prompt(&request.input)?
    else {
        return Ok(result);
    };
    let OperationResult::Image {
        png_base64, seed, ..
    } = result
    else {
        return Ok(result);
    };
    tokio::task::spawn_blocking(move || {
        let (png_base64, kept_area) = composed(png_base64, &source, &mask, (width, height))?;
        Ok(OperationResult::Image {
            png_base64,
            seed,
            kept_area: Some(kept_area),
        })
    })
    .await
    .unwrap_or_else(|_| Err(unusable("it could not be combined with the source")))
}

fn unusable(reason: &str) -> Rejection {
    Rejection::new(
        ErrorCode::InvalidProviderResult,
        format!("the edited image cannot be used: {reason}"),
    )
}

fn composed(
    edited: String,
    source: &EncodedImage,
    mask: &EncodedImage,
    (width, height): (u32, u32),
) -> Result<(String, KeptArea), Rejection> {
    let exact = KeptArea {
        state: KeptAreaState::Exact,
        reason: None,
    };
    let mask = parts::decoded(mask)?.into_rgba16();
    if mask.pixels().all(parts::marks_change) {
        return Ok((edited, exact));
    }
    let png = STANDARD
        .decode(&edited)
        .map_err(|_| unusable("it is not base64"))?;
    let unreadable = |_| unusable("it is not a complete PNG");
    let decoder = PngDecoder::new(Cursor::new(&png)).map_err(unreadable)?;
    let size = decoder.dimensions();
    let not_kept = |reason: String| KeptArea {
        state: KeptAreaState::NotKept,
        reason: Some(reason),
    };
    if size != (width, height) {
        let reason = format!(
            "the model made {}x{} pixels where {width}x{height} were asked for, so the source \
             cannot be lined up with them",
            size.0, size.1
        );
        return Ok((edited, not_kept(reason)));
    }
    if let Err(limit) = parts::dimensions(width, height) {
        let reason = format!(
            "the output is too large to put the source's pixels back: {}",
            limit.message
        );
        return Ok((edited, not_kept(reason)));
    }
    let columns = Window::new(mask.width(), mask.height(), width, height);
    let rows = Window::new(mask.height(), mask.width(), height, width);
    let shares = shares(width, height, |x, y| {
        parts::marks_change(mask.get_pixel(columns.pixel(x), rows.pixel(y)))
    });
    drop(mask);
    let edited = DynamicImage::from_decoder(decoder).map_err(unreadable)?;
    let original = parts::decoded(source)?;
    let layout = Layout {
        alpha: original.color().has_alpha() || edited.color().has_alpha(),
        sixteen: [original.color(), edited.color()]
            .iter()
            .any(|colour| colour.bytes_per_pixel() / colour.channel_count() > 1),
    };
    let kept_area = if columns.unscaled() && rows.unscaled() {
        exact
    } else {
        KeptArea {
            state: KeptAreaState::Scaled,
            reason: Some(format!(
                "the output is {width}x{height} and the source {}x{}, so the area the mask keeps \
                 is the source scaled to the output; an output of the source's own size keeps its \
                 pixels exactly",
                original.width(),
                original.height()
            )),
        }
    };
    let mut picture = shown(original, columns, rows, (width, height));
    let edited = edited.into_rgba16();
    for ((pixel, edited), share) in picture.pixels_mut().zip(edited.pixels()).zip(shares) {
        *pixel = mixed(*pixel, *edited, share);
    }
    drop(edited);
    let png =
        encoded(picture, layout, source, &png).map_err(|_| unusable("it cannot be encoded"))?;
    Ok((STANDARD.encode(png), kept_area))
}

/// How much of each pixel is the engine's, in `FADE`ths: none of a kept
/// pixel, more with each step into the marked area, and all from the
/// `FADE`th on. The picture's own border starts no fade.
fn shares(width: u32, height: u32, changes: impl Fn(u32, u32) -> bool) -> Vec<u8> {
    let (across, down) = (width as usize, height as usize);
    let mut shares: Vec<u8> = (0..height)
        .flat_map(|y| (0..width).map(move |x| (x, y)))
        .map(|(x, y)| if changes(x, y) { FADE } else { 0 })
        .collect();
    // One pass from each corner gives the distance to the nearest kept pixel.
    let mut settle = |x: usize, y: usize, forward: bool| {
        let near = |across_by: isize, down_by: isize| {
            let x = x.checked_add_signed(across_by).filter(|x| *x < across)?;
            let y = y.checked_add_signed(down_by).filter(|y| *y < down)?;
            Some(shares[y * across + x])
        };
        let sign = if forward { -1 } else { 1 };
        let nearest = [(sign, 0), (-1, sign), (0, sign), (1, sign)]
            .into_iter()
            .filter_map(|(across_by, down_by)| near(across_by, down_by))
            .min()
            .unwrap_or(FADE);
        let share = &mut shares[y * across + x];
        *share = (*share).min(nearest + 1);
    };
    for y in 0..down {
        for x in 0..across {
            settle(x, y, true);
        }
    }
    for y in (0..down).rev() {
        for x in (0..across).rev() {
            settle(x, y, false);
        }
    }
    shares
}

/// One pixel of the answer. Colours are weighted by their opacity, so what a
/// transparent source pixel hides does not show in the mix.
fn mixed(source: Rgba<u16>, edited: Rgba<u16>, share: u8) -> Rgba<u16> {
    match share {
        0 => return source,
        FADE => return edited,
        _ => {}
    }
    let of_edited = u64::from(share) * u64::from(edited.0[3]);
    let of_source = u64::from(FADE - share) * u64::from(source.0[3]);
    let opacity = of_edited + of_source;
    if opacity == 0 {
        return edited;
    }
    let mut pixel = [0; 4];
    for (channel, value) in pixel.iter_mut().take(3).enumerate() {
        let sum =
            u64::from(source.0[channel]) * of_source + u64::from(edited.0[channel]) * of_edited;
        *value = ((sum + opacity / 2) / opacity) as u16;
    }
    pixel[3] = (opacity / u64::from(FADE)) as u16;
    Rgba(pixel)
}

/// The part of the source an output shows, at the output's size.
fn shown(
    source: DynamicImage,
    columns: Window,
    rows: Window,
    (width, height): (u32, u32),
) -> Picture {
    let part = source.crop_imm(columns.start, rows.start, columns.kept, rows.kept);
    drop(source);
    let transparent = part.color().has_alpha();
    let mut part = part.into_rgba16();
    if columns.unscaled() && rows.unscaled() {
        return part;
    }
    if transparent {
        weigh(&mut part, |value, alpha| {
            value * alpha / u64::from(u16::MAX)
        });
    }
    let mut scaled = imageops::resize(&part, width, height, imageops::FilterType::Lanczos3);
    if transparent {
        weigh(&mut scaled, |value, alpha| {
            (value * u64::from(u16::MAX))
                .checked_div(alpha)
                .unwrap_or(0)
        });
    }
    scaled
}

/// Apply `weight` to each colour value and its pixel's opacity.
fn weigh(image: &mut Picture, weight: impl Fn(u64, u64) -> u64) {
    for pixel in image.pixels_mut() {
        let alpha = u64::from(pixel.0[3]);
        for value in &mut pixel.0[..3] {
            *value = u16::try_from(weight(u64::from(*value), alpha)).unwrap_or(u16::MAX);
        }
    }
}

/// How the answer stores its pixels: as the source or the engine does,
/// whichever holds more, so neither loses anything.
struct Layout {
    alpha: bool,
    sixteen: bool,
}

/// The picture as a PNG. Its numbers mean what the source's did, so the
/// source's colour profile goes with it, and so does what the engine wrote
/// about the generation.
fn encoded(
    picture: Picture,
    layout: Layout,
    (encoding, source): &EncodedImage,
    edited: &[u8],
) -> ImageResult<Vec<u8>> {
    let picture = DynamicImage::ImageRgba16(picture);
    let picture = match (layout.alpha, layout.sixteen) {
        (true, true) => picture,
        (false, true) => picture.into_rgb16().into(),
        (true, false) => picture.into_rgba8().into(),
        (false, false) => picture.into_rgb8().into(),
    };
    let source = STANDARD.decode(source).unwrap_or_default();
    let mut bytes = Vec::new();
    let mut encoder =
        PngEncoder::new_with_quality(&mut bytes, CompressionType::Default, FilterType::Adaptive);
    let mut carried = Vec::new();
    let profile = match encoding {
        ImageEncoding::Jpeg => jpeg_profile(&source),
        ImageEncoding::Png => {
            carried.extend(COLOUR_CHUNKS.iter().flat_map(|(kind, length)| {
                chunks(&source, &[*kind])
                    .next()
                    .filter(|chunk| chunk.len() == length + 12)
                    .unwrap_or_default()
            }));
            parts::png_profile(&source)
        }
    };
    if let Some(profile) = profile.and_then(rgb_profile) {
        encoder
            .set_icc_profile(profile)
            .map_err(ImageError::Unsupported)?;
    }
    carried.extend(chunks(edited, &TEXT_CHUNKS).flatten());
    encoder.write_image(
        picture.as_bytes(),
        picture.width(),
        picture.height(),
        picture.color().into(),
    )?;
    bytes.splice(PNG_HEADER..PNG_HEADER, carried);
    Ok(bytes)
}

/// The chunks of a PNG of the given `kinds`, whole.
fn chunks<'a, 'k>(
    png: &'a [u8],
    kinds: &'k [&'k [u8]],
) -> impl Iterator<Item = &'a [u8]> + use<'a, 'k> {
    let mut rest = png.get(8..).unwrap_or_default();
    std::iter::from_fn(move || {
        let length = u32::from_be_bytes(rest.get(..4)?.try_into().ok()?);
        let end = usize::try_from(length).ok()?.checked_add(12)?;
        let (chunk, after) = rest.split_at_checked(end)?;
        rest = after;
        Some(chunk)
    })
    .filter(|chunk| kinds.contains(&&chunk[4..8]))
}

/// A profile as long as its header says, if it is for RGB. One for grey cannot
/// describe a picture that now has colour.
fn rgb_profile(mut profile: Vec<u8>) -> Option<Vec<u8>> {
    const HEADER: usize = 128;
    let length = u32::from_be_bytes(profile.get(..4)?.try_into().ok()?);
    let length = usize::try_from(length).ok()?;
    let whole = (HEADER..=profile.len()).contains(&length);
    profile.truncate(length);
    (whole && &profile[16..20] == b"RGB ").then_some(profile)
}

/// The colour profile of a JPEG, which it may hold in several numbered
/// segments; `None` without a whole one.
fn jpeg_profile(jpeg: &[u8]) -> Option<Vec<u8>> {
    const APP2: u8 = 0xe2;
    const SCAN: u8 = 0xda;
    const NAME: &[u8] = b"ICC_PROFILE\0";
    let mut segments = std::collections::BTreeMap::new();
    let mut expected = 0;
    let mut rest = jpeg.get(2..)?;
    loop {
        let marker = rest.iter().position(|byte| *byte != 0xff)?;
        let kind = rest[marker];
        if kind == SCAN {
            break;
        }
        let segment = rest.get(marker + 1..)?;
        let length = usize::from(u16::from_be_bytes(segment.get(..2)?.try_into().ok()?));
        let (segment, after) = segment.split_at_checked(length)?;
        rest = after;
        if let Some([number, count, data @ ..]) = segment
            .get(2..)
            .filter(|_| kind == APP2)
            .and_then(|data| data.strip_prefix(NAME))
        {
            segments.insert(*number, data);
            expected = usize::from(*count);
        }
    }
    let whole = expected > 0 && segments.keys().copied().eq(1..=segments.len() as u8);
    let profile = segments.into_values().collect::<Vec<_>>();
    (whole && profile.len() == expected).then(|| profile.concat())
}

#[cfg(test)]
#[path = "kept_area_tests.rs"]
mod tests;
