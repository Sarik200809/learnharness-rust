//! `processImage` model-envelope behavior: normalization passthrough,
//! BMP conversion, hints, omission messages, `autoResizeImages: false`.
//! parity: learnharness/tests/image-processing.test.ts:93-118 (already-fit,
//! native dimensions), :193-209 (omission at 1x1 cap), :211-224 (BMP
//! conversion hint), :284-296 (corrupt input + bypass), :298-306 (sniff
//! shapes) — spec 02. Re-encoded bytes differ from Photon by design
//! (spec parity-deviations D23); byte-identity assertions below are only
//! for the already-fit / passthrough paths, as in TS.

use std::io::Cursor;

use image::{DynamicImage, GenericImageView as _, ImageBuffer, Rgba};
use lh_media::{
    process_image, process_image_with_setting, sniff_mime, ProcessedImage, ResizeEnvelope,
    ResizeSetting, OMITTED_CONVERSION_MESSAGE, OMITTED_RESIZE_MESSAGE,
};

fn encode(img: DynamicImage, format: image::ImageFormat) -> Vec<u8> {
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), format).unwrap();
    out
}

fn solid(width: u32, height: u32) -> DynamicImage {
    DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
        width,
        height,
        Rgba([0x33, 0xaa, 0xdd, 255]),
    ))
}

fn solid_png(width: u32, height: u32) -> Vec<u8> {
    encode(solid(width, height), image::ImageFormat::Png)
}

fn solid_jpeg(width: u32, height: u32) -> Vec<u8> {
    encode(solid(width, height), image::ImageFormat::Jpeg)
}

fn solid_gif(width: u32, height: u32) -> Vec<u8> {
    encode(solid(width, height), image::ImageFormat::Gif)
}

fn solid_webp(width: u32, height: u32) -> Vec<u8> {
    encode(solid(width, height), image::ImageFormat::WebP)
}

/// Two-frame 8x8 animation, distinct frame colors.
fn animated_gif() -> Vec<u8> {
    use image::{codecs::gif::GifEncoder, Delay, Frame, RgbaImage};
    let frame = |rgba: [u8; 4]| {
        Frame::from_parts(
            RgbaImage::from_pixel(8, 8, Rgba(rgba)),
            0,
            0,
            Delay::from_numer_denom_ms(1, 10),
        )
    };
    let mut out = Vec::new();
    {
        let mut encoder = GifEncoder::new_with_speed(&mut out, 30);
        encoder.encode_frame(frame([255, 0, 0, 255])).unwrap();
        encoder.encode_frame(frame([0, 0, 255, 255])).unwrap();
    }
    out
}

/// TS test fixture `bmp()` (image-processing.test.ts:55-69) generalized
/// from 2x1: uncompressed 24-bit BMP, zero (black) pixels, padded rows.
fn bmp_bytes(width: u32, height: u32) -> Vec<u8> {
    let stride = (width as usize * 3).div_ceil(4) * 4;
    let file_size = 54 + stride * height as usize;
    let mut bytes = vec![0u8; file_size];
    bytes[0..2].copy_from_slice(b"BM");
    bytes[2..6].copy_from_slice(&(file_size as u32).to_le_bytes());
    bytes[10..14].copy_from_slice(&54u32.to_le_bytes());
    bytes[14..18].copy_from_slice(&40u32.to_le_bytes());
    bytes[18..22].copy_from_slice(&(width as i32).to_le_bytes());
    bytes[22..26].copy_from_slice(&(height as i32).to_le_bytes());
    bytes[26..28].copy_from_slice(&1u16.to_le_bytes());
    bytes[28..30].copy_from_slice(&24u16.to_le_bytes());
    bytes[34..38].copy_from_slice(&((stride * height as usize) as u32).to_le_bytes());
    bytes
}

/// TS test fixture `exifJpeg()` (image-processing.test.ts:71-91) at 12x8.
fn exif_jpeg(orientation: u16) -> Vec<u8> {
    use image::ImageEncoder as _;
    let img = solid(12, 8);
    let mut jpeg = Vec::new();
    let rgb = img.to_rgb8();
    image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .unwrap();
    let mut segment = vec![0u8; 36];
    segment[0..4].copy_from_slice(&[0xff, 0xe1, 0, 34]);
    segment[4..10].copy_from_slice(b"Exif\0\0");
    segment[10..12].copy_from_slice(b"II");
    segment[12..14].copy_from_slice(&42u16.to_le_bytes());
    segment[14..18].copy_from_slice(&8u32.to_le_bytes());
    segment[18..20].copy_from_slice(&1u16.to_le_bytes());
    segment[20..22].copy_from_slice(&0x0112u16.to_le_bytes());
    segment[22..24].copy_from_slice(&3u16.to_le_bytes());
    segment[24..28].copy_from_slice(&1u32.to_le_bytes());
    segment[28..30].copy_from_slice(&orientation.to_le_bytes());
    let mut bytes = jpeg[0..2].to_vec();
    bytes.extend_from_slice(&segment);
    bytes.extend_from_slice(&jpeg[2..]);
    bytes
}

fn expect_processed(result: &ProcessedImage) -> (String, &[u8], u32, u32, &[String], bool) {
    match result {
        ProcessedImage::Processed {
            mime,
            bytes,
            width,
            height,
            notes,
            was_converted,
        } => (mime.clone(), bytes, *width, *height, notes, *was_converted),
        ProcessedImage::Omitted { message } => panic!("expected Processed, got Omitted: {message}"),
    }
}

fn expect_omitted(result: &ProcessedImage) -> &str {
    match result {
        ProcessedImage::Omitted { message } => message,
        ProcessedImage::Processed { mime, .. } => panic!("expected Omitted, got Processed {mime}"),
    }
}

// parity: resize-core.mjs:11-17 — TS DEFAULT_OPTIONS.
#[test]
fn default_envelope_matches_ts_defaults() {
    let envelope = ResizeEnvelope::default();
    assert_eq!(envelope.max_width, 2000);
    assert_eq!(envelope.max_height, 2000);
    assert_eq!(envelope.max_bytes_base64, 4_718_592); // 4.5 * 1024 * 1024
    assert_eq!(envelope.jpeg_quality, 80);
    assert_eq!(ResizeSetting::default(), ResizeSetting::Enveloped(envelope));
}

// parity: image-processing.test.ts:93-101 — already-fit bytes unchanged,
// MIME aliases/casing/parameters normalize; animated GIF bytes preserved.
#[test]
fn already_fit_images_pass_through_byte_identical() {
    let png = solid_png(96, 96);
    let result = process_image(
        &png,
        " Image/PNG; charset=binary ",
        &ResizeEnvelope::default(),
    );
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, png.as_slice());
    assert_eq!((w, h), (96, 96));
    assert!(notes.is_empty());
    assert!(!converted);

    let jpeg = solid_jpeg(32, 24);
    let result = process_image(&jpeg, "image/jpg", &ResizeEnvelope::default());
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/jpeg", "jpg alias normalizes to jpeg");
    assert_eq!(bytes, jpeg.as_slice());
    assert_eq!((w, h), (32, 24));
    assert!(notes.is_empty());
    assert!(!converted);

    let gif = solid_gif(20, 10);
    let result = process_image(&gif, "image/gif", &ResizeEnvelope::default());
    let (mime, bytes, _, _, notes, _) = expect_processed(&result);
    assert_eq!(mime, "image/gif");
    assert_eq!(bytes, gif.as_slice());
    assert!(notes.is_empty());

    let animated = animated_gif();
    use image::AnimationDecoder as _;
    let frame_count = image::codecs::gif::GifDecoder::new(Cursor::new(animated.clone()))
        .unwrap()
        .into_frames()
        .collect_frames()
        .unwrap()
        .len();
    assert_eq!(frame_count, 2, "fixture must really carry two frames");
    let result = process_image(&animated, "image/gif", &ResizeEnvelope::default());
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/gif");
    assert_eq!(
        bytes,
        animated.as_slice(),
        "animated GIF bytes are preserved untouched on the fit path"
    );
    assert_eq!((w, h), (8, 8));
    assert!(notes.is_empty());
    assert!(!converted);

    let webp = solid_webp(16, 16);
    let result = process_image(&webp, "image/webp", &ResizeEnvelope::default());
    let (mime, bytes, w, h, notes, _) = expect_processed(&result);
    assert_eq!(mime, "image/webp");
    assert_eq!(bytes, webp.as_slice());
    assert_eq!((w, h), (16, 16));
    assert!(notes.is_empty());
}

// parity: image-processing.test.ts:284-288 — corrupt bytes, supported
// MIME, autoResize on: normalize keeps bytes, resize fails -> omitted.
#[test]
fn corrupt_supported_input_is_omitted_with_resize_message() {
    let result = process_image(b"not an image", "image/png", &ResizeEnvelope::default());
    assert_eq!(
        expect_omitted(&result),
        "[Image omitted: could not be resized below the inline image size limit.]"
    );
    assert_eq!(expect_omitted(&result), OMITTED_RESIZE_MESSAGE);
}

// parity: image-processing.test.ts:284-287 — corrupt bytes, unsupported
// MIME: conversion fails -> omitted (in both autoResize modes, because
// normalization precedes the branch at index.ts:39-42 vs :43).
#[test]
fn corrupt_unsupported_input_is_omitted_with_conversion_message() {
    let expected = "[Image omitted: could not be converted to a supported inline image format.]";
    let enveloped = process_image(b"not an image", "image/bmp", &ResizeEnvelope::default());
    assert_eq!(expect_omitted(&enveloped), expected);
    assert_eq!(expect_omitted(&enveloped), OMITTED_CONVERSION_MESSAGE);
    let passthrough =
        process_image_with_setting(b"not an image", "image/bmp", &ResizeSetting::Passthrough);
    assert_eq!(expect_omitted(&passthrough), expected);
}

// parity: image-processing.test.ts:284-288 — corrupt bytes, supported
// MIME, autoResizeImages: false still succeeds (no decode attempted).
#[test]
fn corrupt_supported_input_passes_through_when_resize_disabled() {
    let result =
        process_image_with_setting(b"not an image", "image/png", &ResizeSetting::Passthrough);
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, b"not an image");
    assert!(notes.is_empty());
    assert!(!converted);
    assert_eq!((w, h), (0, 0), "undecodable passthrough reports 0x0 dims");
}

// parity: image-processing.test.ts:211-224 — BMP converts to PNG with
// the native conversion hint (declared MIME case-insensitive).
#[test]
fn bmp_converts_to_png_with_hint() {
    let bmp = bmp_bytes(2, 1);
    assert_eq!(sniff_mime(&bmp), Some("image/bmp"));
    let result = process_image(&bmp, "IMAGE/BMP", &ResizeEnvelope::default());
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_ne!(bytes, bmp.as_slice());
    assert_eq!(sniff_mime(bytes), Some("image/png"));
    assert_eq!((w, h), (2, 1));
    assert_eq!(
        notes,
        ["[Image converted from image/bmp to image/png.]".to_string()].as_slice()
    );
    assert!(converted);
    assert_eq!(image::load_from_memory(bytes).unwrap().dimensions(), (2, 1));
}

// parity: index.ts:24-35 generically — any decodable bytes under an
// unsupported declared MIME convert to PNG and name the declared MIME.
#[test]
fn decodable_bytes_under_unsupported_mime_convert_to_png() {
    let png = solid_png(10, 10);
    let result = process_image(&png, "image/x-png", &ResizeEnvelope::default());
    let (mime, _, _, _, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!(
        notes,
        ["[Image converted from image/x-png to image/png.]".to_string()].as_slice()
    );
    assert!(converted);
}

// parity: image-processing.test.ts:103-118 — native 2000x2000 defaults
// and the dimension note format, incl. toFixed(2) scale ("6.00").
#[test]
fn oversize_png_gets_exact_dimension_hint_at_default_envelope() {
    let result = process_image(
        &solid_png(12000, 24),
        "image/png",
        &ResizeEnvelope::default(),
    );
    let (mime, _, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!((w, h), (2000, 4));
    assert_eq!(
        notes,
        ["[Image: original 12000x24, displayed at 2000x4. Multiply coordinates by 6.00 to map to original image.]"
            .to_string()]
        .as_slice()
    );
    assert!(!converted);
}

// parity: image-processing.test.ts:120-131 sequential rounding through
// processImage; scale = originalWidth/displayedWidth = 301/60 -> "5.02".
#[test]
fn custom_envelope_dimensions_are_respected_with_sequential_rounding() {
    let envelope = ResizeEnvelope {
        max_width: 101,
        max_height: 100,
        ..Default::default()
    };
    let result = process_image(&solid_png(301, 503), "image/png", &envelope);
    let (_, _, w, h, notes, _) = expect_processed(&result);
    assert_eq!((w, h), (60, 100));
    assert_eq!(
        notes,
        ["[Image: original 301x503, displayed at 60x100. Multiply coordinates by 5.02 to map to original image.]"
            .to_string()]
        .as_slice()
    );
}

// parity: index.ts:48-53 hint order — conversion note before the
// dimension note when a BMP is both converted and resized.
#[test]
fn oversize_bmp_reports_conversion_hint_then_dimension_note() {
    let envelope = ResizeEnvelope {
        max_width: 100,
        max_height: 100,
        ..Default::default()
    };
    let result = process_image(&bmp_bytes(300, 200), "image/bmp", &envelope);
    let (mime, _, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!((w, h), (100, 67));
    assert_eq!(
        notes,
        [
            "[Image converted from image/bmp to image/png.]".to_string(),
            "[Image: original 300x200, displayed at 100x67. Multiply coordinates by 3.00 to map to original image.]"
                .to_string(),
        ]
        .as_slice()
    );
    assert!(converted);
}

// parity: image-processing.test.ts:193-209 — a 1-byte base64 cap admits
// nothing, even at 1x1, so processImage omits with the resize message.
#[test]
fn impossible_byte_cap_is_omitted_with_resize_message() {
    let envelope = ResizeEnvelope {
        max_bytes_base64: 1,
        ..Default::default()
    };
    let result = process_image(&solid_png(97, 95), "image/png", &envelope);
    assert_eq!(expect_omitted(&result), OMITTED_RESIZE_MESSAGE);
}

// parity: image-processing.test.ts:289-292 — autoResizeImages: false
// returns oversize bytes unchanged (here: no envelope at all).
#[test]
fn passthrough_returns_oversize_bytes_unchanged() {
    let png = solid_png(301, 503);
    let result = process_image_with_setting(&png, "image/png", &ResizeSetting::Passthrough);
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_eq!(bytes, png.as_slice());
    assert_eq!((w, h), (301, 503));
    assert!(notes.is_empty());
    assert!(!converted);
}

// parity: image-processing.test.ts:293-296 — the bypass still converts:
// BMP under autoResizeImages: false becomes PNG with the hint.
#[test]
fn passthrough_still_converts_bmp() {
    let bmp = bmp_bytes(2, 1);
    let result = process_image_with_setting(&bmp, "image/bmp", &ResizeSetting::Passthrough);
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/png");
    assert_ne!(bytes, bmp.as_slice());
    assert_eq!(sniff_mime(bytes), Some("image/png"));
    assert_eq!((w, h), (2, 1));
    assert_eq!(
        notes,
        ["[Image converted from image/bmp to image/png.]".to_string()].as_slice()
    );
    assert!(converted);
}

// parity: image-processing.test.ts:226-239 (processImage level) — an
// already-fit EXIF JPEG keeps its original bytes (EXIF included) while
// reported dimensions are the oriented ones, in both modes.
#[test]
fn exif_jpeg_fit_keeps_bytes_with_oriented_dimensions() {
    let jpeg = exif_jpeg(6); // 12x8 stored, orientation 6 -> 8x12 displayed
    let result = process_image(&jpeg, "image/jpeg", &ResizeEnvelope::default());
    let (mime, bytes, w, h, notes, converted) = expect_processed(&result);
    assert_eq!(mime, "image/jpeg");
    assert_eq!(bytes, jpeg.as_slice());
    assert_eq!((w, h), (8, 12));
    assert!(notes.is_empty());
    assert!(!converted);

    let result = process_image_with_setting(&jpeg, "image/jpeg", &ResizeSetting::Passthrough);
    let (_, bytes, w, h, _, _) = expect_processed(&result);
    assert_eq!(bytes, jpeg.as_slice());
    assert_eq!((w, h), (8, 12));
}
