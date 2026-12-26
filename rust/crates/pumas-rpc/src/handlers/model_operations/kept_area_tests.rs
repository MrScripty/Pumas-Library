//! The area a mask keeps after an edit, pixel by pixel. The engine here is a
//! picture that differs from the source everywhere, as one that tints what
//! it should leave alone would return.
use super::*;
use image::{GrayImage, Luma, LumaA, Rgb, RgbImage, RgbaImage};

const SIDE: u32 = 32;

/// A source whose pixels all differ from their neighbours.
fn textured(x: u32, y: u32) -> [u8; 3] {
    [(x * 7) as u8, (y * 5) as u8, ((x * 3) ^ (y * 11)) as u8]
}

/// The engine's pixel at the same place: never the source's.
fn tinted(x: u32, y: u32) -> [u8; 3] {
    let [red, green, blue] = textured(x, y);
    [red ^ 0x80, green ^ 0x40, blue ^ 0x20]
}

fn source() -> DynamicImage {
    RgbImage::from_fn(SIDE, SIDE, |x, y| Rgb(textured(x, y))).into()
}

fn engine() -> DynamicImage {
    RgbImage::from_fn(SIDE, SIDE, |x, y| Rgb(tinted(x, y))).into()
}

/// White from (8, 8) up to (24, 24), black around it.
fn door(x: u32, y: u32) -> bool {
    (8..24).contains(&x) && (8..24).contains(&y)
}

fn mask(width: u32, height: u32, marked: impl Fn(u32, u32) -> bool) -> EncodedImage {
    let image = GrayImage::from_fn(width, height, |x, y| Luma([255 * u8::from(marked(x, y))]));
    encode(&image.into())
}

fn bytes(image: &DynamicImage) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    image.write_to(&mut bytes, image::ImageFormat::Png).unwrap();
    bytes.into_inner()
}

fn encode(image: &DynamicImage) -> EncodedImage {
    (ImageEncoding::Png, STANDARD.encode(bytes(image)))
}

fn read(png: &str) -> DynamicImage {
    image::load_from_memory(&STANDARD.decode(png).unwrap()).unwrap()
}

/// The answer to an edit of `source` by an engine that returned `edited`.
fn answer(source: &EncodedImage, mask: &EncodedImage, edited: &DynamicImage) -> (String, KeptArea) {
    let size = (edited.width(), edited.height());
    composed(encode(edited).1, source, mask, size).unwrap()
}

fn assert_exact(kept: &KeptArea) {
    assert_eq!((kept.state, &kept.reason), (KeptAreaState::Exact, &None));
}

#[test]
fn a_kept_pixel_is_the_sources_and_the_change_fades_in_inside_the_mask() {
    let (png, kept) = answer(&encode(&source()), &mask(SIDE, SIDE, door), &engine());
    assert_exact(&kept);
    let answer = read(&png);
    assert_eq!(answer.color(), image::ColorType::Rgb8);
    for (x, y, pixel) in answer.into_rgb8().enumerate_pixels() {
        let (original, edited) = (textured(x, y), tinted(x, y));
        let into = [x + 1, y + 1, SIDE - x, SIDE - y]
            .into_iter()
            .min()
            .unwrap();
        match into.saturating_sub(8) {
            0 => assert_eq!(pixel.0, original, "kept ({x}, {y})"),
            step if step >= u32::from(FADE) => assert_eq!(pixel.0, edited, "marked ({x}, {y})"),
            step => {
                for ((value, original), edited) in pixel.0.into_iter().zip(original).zip(edited) {
                    let expected = f64::from(original)
                        + (f64::from(edited) - f64::from(original)) * f64::from(step) / 4.;
                    assert!((f64::from(value) - expected).abs() <= 1., "edge ({x}, {y})");
                }
            }
        }
    }
}

#[test]
fn grey_is_kept_below_half_brightness_and_changed_from_there() {
    let grey = GrayImage::from_fn(SIDE, SIDE, |x, _| Luma([if x < 16 { 127 } else { 128 }]));
    let (png, kept) = answer(&encode(&source()), &encode(&grey.into()), &engine());
    assert_exact(&kept);
    let answer = read(&png).into_rgb8();
    assert_eq!(answer.get_pixel(15, 9).0, textured(15, 9));
    assert_eq!(answer.get_pixel(20, 9).0, tinted(20, 9));
}

#[test]
fn the_smallest_mark_a_model_sees_keeps_an_unmixed_middle() {
    let stroke = mask(SIDE, SIDE, |x, _| (8..16).contains(&x));
    let (png, _) = answer(&encode(&source()), &stroke, &engine());
    let answer = read(&png).into_rgb8();
    for x in [11, 12] {
        assert_eq!(answer.get_pixel(x, 0).0, tinted(x, 0));
    }
}

#[test]
fn a_mask_that_keeps_nothing_leaves_the_engines_file_as_it_is() {
    let edited = encode(&engine()).1;
    let white = mask(SIDE, SIDE, |_, _| true);
    let (png, kept) = composed(edited.clone(), &encode(&source()), &white, (SIDE, SIDE)).unwrap();
    assert_exact(&kept);
    assert_eq!(png, edited);
}

#[test]
fn an_output_that_only_crops_the_source_still_keeps_its_pixels() {
    // The centre rows 8 to 23 of the source, one to one.
    let edited = engine().crop_imm(0, 8, SIDE, 16);
    let left = mask(SIDE, SIDE, |x, _| x < 16);
    let (png, kept) = answer(&encode(&source()), &left, &edited);
    assert_exact(&kept);
    for (x, y, pixel) in read(&png).into_rgb8().enumerate_pixels() {
        if x >= 16 {
            assert_eq!(pixel.0, textured(x, y + 8), "({x}, {y})");
        }
    }
}

#[test]
fn an_output_of_another_size_keeps_the_scaled_source_and_says_so() {
    let smooth = |x: u32, y: u32| [(x * 4) as u8, (y * 4) as u8, 90];
    let original = RgbImage::from_fn(64, 64, |x, y| Rgb(smooth(x, y)));
    let marked = mask(64, 64, |x, _| x < 32);
    for side in [32, 128] {
        let edited = RgbImage::from_pixel(side, side, Rgb([255, 0, 255]));
        let (png, kept) = answer(&encode(&original.clone().into()), &marked, &edited.into());
        assert_eq!(kept.state, KeptAreaState::Scaled);
        let reason = kept.reason.unwrap();
        assert!(reason.contains(&format!("{side}x{side}")) && reason.contains("64x64"));
        let answer = read(&png).into_rgb8();
        assert_eq!(answer.get_pixel(side / 4, side / 2).0, [255, 0, 255]);
        let step = 64. / f64::from(side);
        for (x, y, pixel) in answer.enumerate_pixels() {
            // Away from the picture's border, where the filter runs out of pixels.
            if x < side / 2 || x + 8 > side || y < 8 || y + 8 > side {
                continue;
            }
            let middle = |at: u32| 4. * ((f64::from(at) + 0.5) * step - 0.5);
            for (value, expected) in pixel.0.into_iter().zip([middle(x), middle(y), 90.]) {
                assert!((f64::from(value) - expected).abs() <= 1.5, "({x}, {y})");
            }
        }
    }
}

#[test]
fn scaling_does_not_show_what_transparent_pixels_hide() {
    // A white shape on a transparent background that hides black.
    let cut_out = RgbaImage::from_fn(64, 64, |x, _| Rgba(if x < 40 { [255; 4] } else { [0; 4] }));
    let marked = mask(64, 64, |x, _| x < 8);
    let edited = RgbImage::from_pixel(32, 32, Rgb([9, 9, 9])).into();
    let (png, _) = answer(&encode(&cut_out.into()), &marked, &edited);
    for (x, _, pixel) in read(&png).into_rgba8().enumerate_pixels() {
        if x >= 8 && pixel.0[3] > 0 {
            assert!(pixel.0[..3].iter().all(|value| *value >= 254), "{pixel:?}");
        }
    }
}

#[test]
fn pixels_that_cannot_be_kept_are_reported_with_the_reason() {
    let (original, marked) = (encode(&source()), mask(SIDE, SIDE, door));
    let edited = encode(&engine()).1;
    let (png, kept) = composed(edited.clone(), &original, &marked, (64, 64)).unwrap();
    assert_eq!(kept.state, KeptAreaState::NotKept);
    assert!(kept.reason.unwrap().contains("32x32 pixels where 64x64"));
    assert_eq!(png, edited);

    let large = encode(&GrayImage::new(4096, 2048).into()).1;
    let (png, kept) = composed(large.clone(), &original, &marked, (4096, 2048)).unwrap();
    assert_eq!(kept.state, KeptAreaState::NotKept);
    assert!(kept.reason.unwrap().contains("too large"));
    assert_eq!(png, large);
}

#[test]
fn an_answer_that_is_no_whole_png_is_refused() {
    let (original, marked) = (encode(&source()), mask(SIDE, SIDE, door));
    let whole = bytes(&engine());
    for broken in [&whole[..whole.len() / 2], b"\x89PNG\r\n\x1a\n"] {
        let size = (SIDE, SIDE);
        let refused = composed(STANDARD.encode(broken), &original, &marked, size).unwrap_err();
        assert_eq!(refused.code, ErrorCode::InvalidProviderResult);
        assert!(refused.message.contains("not a complete PNG"));
    }
}

#[test]
fn transparency_is_kept_and_the_changed_area_is_opaque() {
    let original = RgbaImage::from_fn(SIDE, SIDE, |x, y| {
        let [red, green, blue] = textured(x, y);
        Rgba([red, green, blue, (x * 8) as u8])
    });
    let marked = mask(SIDE, SIDE, door);
    let (png, kept) = answer(&encode(&original.clone().into()), &marked, &engine());
    assert_exact(&kept);
    let answer = read(&png);
    assert_eq!(answer.color(), image::ColorType::Rgba8);
    let answer = answer.into_rgba8();
    for (x, y, pixel) in answer.enumerate_pixels().filter(|(x, y, _)| !door(*x, *y)) {
        assert_eq!(pixel, original.get_pixel(x, y), "({x}, {y})");
    }
    let [red, green, blue] = tinted(16, 16);
    assert_eq!(answer.get_pixel(16, 16).0, [red, green, blue, 255]);
    // From a clear source pixel the change takes the engine's colour at once.
    let clear = RgbaImage::new(SIDE, SIDE);
    let (png, _) = answer_of(&clear.into(), &marked);
    let edge = read(&png).into_rgba8().get_pixel(8, 16).0;
    assert_eq!(edge[..3], tinted(8, 16));
    assert_eq!(edge[3], 64);
}

fn answer_of(source: &DynamicImage, mask: &EncodedImage) -> (String, KeptArea) {
    answer(&encode(source), mask, &engine())
}

#[test]
fn sixteen_bit_sources_keep_every_bit() {
    let original = ImageBuffer::from_fn(SIDE, SIDE, |x, y| {
        Rgb([
            (x * 2003) as u16,
            (y * 1999) as u16,
            (x * 61 + y * 1021) as u16,
        ])
    });
    let (png, kept) = answer_of(&original.clone().into(), &mask(SIDE, SIDE, door));
    assert_exact(&kept);
    let answer = read(&png);
    assert_eq!(answer.color(), image::ColorType::Rgb16);
    let answer = answer.into_rgb16();
    for (x, y, pixel) in answer.enumerate_pixels().filter(|(x, y, _)| !door(*x, *y)) {
        assert_eq!(pixel, original.get_pixel(x, y), "({x}, {y})");
    }
    let edited = tinted(16, 16).map(|value| u16::from(value) * 257);
    assert_eq!(answer.get_pixel(16, 16).0, edited);
}

#[test]
fn grey_sources_keep_their_greys_beside_an_edit_in_colour() {
    let marked = mask(SIDE, SIDE, door);
    let level = |x: u32, y: u32| (x * 7 + y) as u8;
    let grey: DynamicImage = GrayImage::from_fn(SIDE, SIDE, |x, y| Luma([level(x, y)])).into();
    let clear: DynamicImage =
        image::GrayAlphaImage::from_fn(SIDE, SIDE, |x, y| LumaA([level(x, y), x as u8])).into();
    let deep: DynamicImage =
        ImageBuffer::from_fn(SIDE, SIDE, |x, y| Luma([(x * 2003 + y) as u16])).into();
    for original in [grey, clear, deep] {
        let (png, kept) = answer_of(&original, &marked);
        assert_exact(&kept);
        let answer = read(&png);
        assert!(answer.color().has_color());
        let (answer, original) = (answer.into_rgba16(), original.into_rgba16());
        for (x, y, pixel) in answer.enumerate_pixels().filter(|(x, y, _)| !door(*x, *y)) {
            assert_eq!(pixel, original.get_pixel(x, y), "({x}, {y})");
        }
    }
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let body = [kind, data].concat();
    let length = u32::try_from(data.len()).unwrap().to_be_bytes();
    let check = crc32fast::hash(&body).to_be_bytes();
    [&length[..], &body, &check].concat()
}

fn with_chunks(image: &DynamicImage, added: &[Vec<u8>]) -> String {
    let mut png = bytes(image);
    png.splice(PNG_HEADER..PNG_HEADER, added.concat());
    STANDARD.encode(png)
}

/// An RGB profile's header, with something recognisable after it.
fn profile(length: usize) -> Vec<u8> {
    let mut profile: Vec<u8> = (0..length).map(|at| (at % 251) as u8).collect();
    profile[16..20].copy_from_slice(b"RGB ");
    profile
}

/// The numbers of the answer mean what they do in the source.
#[test]
fn the_sources_colour_profile_and_the_engines_notes_go_with_the_answer() {
    // `iCCP` holds a name, a method and zlib data, copied without reading it.
    let icc = chunk(b"iCCP", b"screen\0\0x\x9c\x03\0\0\0\0\x01");
    let gamma = chunk(b"gAMA", &45_455_u32.to_be_bytes());
    let own_note = chunk(b"tEXt", b"parameters\0how the source was made");
    let note = chunk(b"iTXt", b"parameters\0\0\0\0\0a red door");
    let edited = with_chunks(&engine(), std::slice::from_ref(&note));
    let marked = mask(SIDE, SIDE, door);
    let grey = GrayImage::new(SIDE, SIDE).into();
    for (original, takes_profile) in [(source(), true), (grey, false)] {
        let added = [icc.clone(), gamma.clone(), own_note.clone()];
        let original = (ImageEncoding::Png, with_chunks(&original, &added));
        let (png, kept) = composed(edited.clone(), &original, &marked, (SIDE, SIDE)).unwrap();
        assert_exact(&kept);
        let png = STANDARD.decode(png).unwrap();
        let found: Vec<_> = chunks(&png, &[b"iCCP", b"gAMA", b"iTXt", b"tEXt"])
            .map(<[u8]>::to_vec)
            .collect();
        let expected = if takes_profile {
            vec![icc.clone(), gamma.clone(), note.clone()]
        } else {
            vec![gamma.clone(), note.clone()]
        };
        assert_eq!(found, expected);
    }
}

fn segment(marker: u8, data: &[u8]) -> Vec<u8> {
    let length = u16::try_from(data.len() + 2).unwrap().to_be_bytes();
    [&[0xff, marker][..], &length, data].concat()
}

/// A JPEG of a `width`x`height` picture with `added` segments.
fn jpeg(width: u32, height: u32, added: &[Vec<u8>]) -> EncodedImage {
    let image = RgbImage::from_fn(width, height, |x, y| Rgb(textured(x, y)));
    let image = turbojpeg::Image {
        pixels: image.as_raw().as_slice(),
        width: width as usize,
        pitch: 3 * width as usize,
        height: height as usize,
        format: turbojpeg::PixelFormat::RGB,
    };
    let mut bytes = turbojpeg::compress(image, 90, turbojpeg::Subsamp::Sub2x2)
        .unwrap()
        .to_vec();
    bytes.splice(2..2, added.concat());
    (ImageEncoding::Jpeg, STANDARD.encode(bytes))
}

#[test]
fn a_jpeg_keeps_its_stored_pixels_and_its_profile() {
    let icc = profile(300);
    let part = |number: u8, data: &[u8]| {
        segment(0xe2, &[&b"ICC_PROFILE\0"[..], &[number, 2], data].concat())
    };
    // Orientation 6: a viewer turns this picture by 90 degrees; engines and
    // masks read it as it is stored.
    let turned = segment(
        0xe1,
        b"Exif\0\0MM\0*\0\0\0\x08\0\x01\x01\x12\0\x03\0\0\0\x01\0\x06\0\0\0\0\0\0",
    );
    let added = [turned, part(2, &icc[200..]), part(1, &icc[..200])];
    let original = jpeg(48, SIDE, &added);
    let edited = RgbImage::from_pixel(48, SIDE, Rgb([1, 2, 3])).into();
    let (png, kept) = answer(&original, &mask(48, SIDE, door), &edited);
    assert_exact(&kept);
    let stored = parts::decoded(&original).unwrap().into_rgb8();
    let mut decoder = PngDecoder::new(Cursor::new(STANDARD.decode(&png).unwrap())).unwrap();
    assert_eq!(decoder.icc_profile().unwrap(), Some(icc.clone()));
    let answer = read(&png).into_rgb8();
    assert_eq!(answer.dimensions(), (48, SIDE));
    for (x, y, pixel) in answer.enumerate_pixels().filter(|(x, y, _)| !door(*x, *y)) {
        assert_eq!(pixel, stored.get_pixel(x, y), "({x}, {y})");
    }

    // A profile with a part missing, or for another kind of colour, is left out.
    let mut print = icc.clone();
    print[16..20].copy_from_slice(b"CMYK");
    let incomplete = STANDARD
        .decode(jpeg(8, 8, &[part(1, &icc[..200])]).1)
        .unwrap();
    let foreign = [part(1, &print[..200]), part(2, &print[200..])];
    let foreign = STANDARD.decode(jpeg(8, 8, &foreign).1).unwrap();
    assert_eq!(jpeg_profile(&incomplete), None);
    assert_eq!(jpeg_profile(&foreign), None);
}

fn request(images: Vec<ContentPart>) -> OperationRequest {
    let mut parts = vec![ContentPart::Text {
        text: "a red door".into(),
    }];
    parts.extend(images);
    serde_json::from_value(serde_json::json!({
        "contract_version": 1, "request_id": "edit-1", "model": "m",
        "capability": "image_generation", "output": "png_base64",
        "input": {"kind": "prompt", "parts": parts},
        "options": {"kind": "image_generation", "width": SIDE, "height": SIDE}
    }))
    .unwrap()
}

fn part((encoding, data_base64): EncodedImage, role: Option<ImageRole>) -> ContentPart {
    ContentPart::Image {
        encoding,
        data_base64,
        role,
    }
}

#[tokio::test]
async fn only_the_result_of_a_masked_edit_is_changed() {
    let made = OperationResult::Image {
        png_base64: encode(&engine()).1,
        seed: Some(7),
        kept_area: None,
    };
    let original = part(encode(&source()), None);
    for images in [vec![], vec![original.clone()]] {
        assert_eq!(restore(&request(images), made.clone()).await.unwrap(), made);
    }
    let marked = part(mask(SIDE, SIDE, door), Some(ImageRole::Mask));
    let masked = request(vec![original, marked]);
    let OperationResult::Image {
        png_base64,
        seed,
        kept_area,
    } = restore(&masked, made).await.unwrap()
    else {
        panic!("an edit answers with an image");
    };
    assert_eq!(seed, Some(7));
    assert_exact(&kept_area.unwrap());
    assert_eq!(
        read(&png_base64).into_rgb8().get_pixel(0, 0).0,
        textured(0, 0)
    );
}
