//! Resize ladder behavior.
//! parity: learnharness/tests/image-processing.test.ts:93-239 — spec 02.

use std::io::Cursor;

use image::{DynamicImage, ImageBuffer, Rgba};
use lh_media::{resize_in_process, ResizeOpts};

fn noisy_png(width: u32, height: u32) -> Vec<u8> {
    let mut buf = ImageBuffer::new(width, height);
    let mut state: u32 = 0x1234_5678;
    for pixel in buf.pixels_mut() {
        let mut rgba = [0u8; 4];
        for channel in rgba.iter_mut().take(3) {
            state = state.wrapping_mul(1664525).wrapping_add(1013904223);
            *channel = (state >> 24) as u8;
        }
        rgba[3] = 255;
        *pixel = Rgba(rgba);
    }
    let img = DynamicImage::ImageRgba8(buf);
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn solid_png(width: u32, height: u32) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
        width,
        height,
        Rgba([0x33, 0xaa, 0xdd, 255]),
    ));
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), image::ImageFormat::Png)
        .unwrap();
    out
}

fn b64_len(byte_len: usize) -> usize {
    byte_len.div_ceil(3) * 4
}

/// TS `encodings()` oracle (image-processing.test.ts:41-53): PNG then
/// JPEG at the given qualities, from the Lanczos3 resize — here the
/// `image` crate encoder is the oracle for our own encoder settings.
fn encodings(bytes: &[u8], width: u32, height: u32, qualities: &[u8]) -> Vec<(String, Vec<u8>)> {
    use image::ImageEncoder as _;
    let image = image::load_from_memory(bytes).unwrap();
    let resized = image.resize_exact(width, height, image::imageops::FilterType::Lanczos3);
    let mut out = Vec::new();
    let mut png = Vec::new();
    image::codecs::png::PngEncoder::new(&mut png)
        .write_image(
            resized.as_bytes(),
            resized.width(),
            resized.height(),
            resized.color().into(),
        )
        .unwrap();
    out.push(("image/png".to_string(), png));
    for &q in qualities {
        let mut jpeg = Vec::new();
        let rgb = resized.to_rgb8();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, q)
            .write_image(
                rgb.as_raw(),
                rgb.width(),
                rgb.height(),
                image::ExtendedColorType::Rgb8,
            )
            .unwrap();
        out.push(("image/jpeg".to_string(), jpeg));
    }
    out
}

// parity: image-processing.test.ts:93-101 — already-fit bytes unchanged.
#[test]
fn already_fit_bytes_are_returned_unchanged() {
    let bytes = solid_png(96, 96);
    let result = resize_in_process(&bytes, "image/png", &ResizeOpts::default()).unwrap();
    assert!(!result.was_resized);
    assert_eq!(result.bytes, bytes);
    assert_eq!(result.mime, "image/png");
    assert_eq!((result.width, result.height), (96, 96));
}

// parity: image-processing.test.ts:133-151 scaled down — the base64 cap
// is strict (<), so an exactly-at-cap input must re-encode.
#[test]
fn base64_cap_is_strict() {
    let bytes = noisy_png(96, 96);
    let cap = b64_len(bytes.len());
    let result = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert!(
        result.was_resized,
        "equality must not take the fit fast path"
    );
    assert_eq!(
        result.mime, "image/jpeg",
        "PNG re-encode is exactly at cap, JPEG fits"
    );
}

// parity: image-processing.test.ts:120-131 — sequential rounding.
#[test]
fn sequential_width_then_height_rounding() {
    let result = resize_in_process(
        &solid_png(301, 503),
        "image/png",
        &ResizeOpts {
            max_width: 101,
            max_height: 100,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((result.width, result.height), (60, 100));

    let rounding = resize_in_process(
        &solid_png(50, 77),
        "image/png",
        &ResizeOpts {
            max_width: 10,
            max_height: 10,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((rounding.width, rounding.height), (7, 10));
}

// parity: image-processing.test.ts:153-161 — PNG wins first under cap.
#[test]
fn png_wins_first_when_it_fits() {
    let bytes = noisy_png(96, 96);
    let png96 = encodings(&bytes, 95, 95, &[])[0].clone();
    let cap = b64_len(png96.1.len()) + 1;
    let result = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_width: 95,
            max_bytes_base64: cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(result.mime, "image/png");
    assert_eq!((result.width, result.height), (95, 95));
    assert_eq!(result.bytes, png96.1);
}

// parity: image-processing.test.ts:163-191 — JPEG first-fit ladder
// [80, 85, 70, 55, 40], strict cap excludes equality.
#[test]
fn jpeg_quality_first_fit_ladder() {
    let bytes = noisy_png(96, 96);
    let candidates = encodings(&bytes, 96, 96, &[80, 85, 70, 55, 40]);
    let len = |i: usize| b64_len(candidates[i].1.len());
    assert!(len(0) > len(2), "noisy PNG larger than JPEG-85");

    // Cap just above JPEG-80: 80 is the first fit.
    let at80 = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: len(1) + 1,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(at80.bytes, candidates[1].1, "JPEG 80 wins");

    // Strict equality excludes 80; 85 is larger, so 70 wins.
    let at70 = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: len(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(at70.bytes, candidates[3].1, "JPEG 70 wins at strict 80 cap");
    assert_eq!((at70.width, at70.height), (96, 96));

    // Caller quality precedes the native steps: jpegQuality=85 with cap
    // just above its size wins over 80 (which is over that cap? no —
    // 80 is smaller...). TS override case: candidates[2] is JPEG-85
    // with cap len(85)+1 and quality 85 first, so 85 wins even though
    // 80 also fits. Mirror exactly.
    let override85 = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: len(2) + 1,
            jpeg_quality: 85,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        override85.bytes, candidates[2].1,
        "caller quality 85 precedes 80"
    );
}

// parity: image-processing.test.ts:193-209 — floor(0.75) shrink loop.
#[test]
fn shrink_loop_reduces_by_floor_three_quarters() {
    let bytes = noisy_png(97, 95);
    let full = encodings(&bytes, 97, 95, &[80, 85, 70, 55, 40]);
    let cap = full.iter().map(|(_, b)| b64_len(b.len())).min().unwrap();
    let next = encodings(&bytes, 72, 71, &[80, 85, 70, 55, 40]);
    let expected = next
        .iter()
        .find(|(_, b)| b64_len(b.len()) < cap)
        .expect("fixture fits at reduced size");
    let result = resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: cap,
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!((result.width, result.height), (72, 71));
    assert_eq!(result.mime, expected.0);
    assert_eq!(result.bytes, expected.1);

    assert!(resize_in_process(
        &bytes,
        "image/png",
        &ResizeOpts {
            max_bytes_base64: 1,
            ..Default::default()
        }
    )
    .is_none());
}

// parity: image-processing.test.ts:226-239 — EXIF-oriented dimensions
// govern resizing; fit fast path still returns original bytes.
#[test]
fn exif_orientation_governs_dimensions() {
    for orientation in [2u16, 5, 6, 8] {
        // Build via the mime_exif fixture shape: 12×8 JPEG + APP1.
        let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(12, 8, Rgba([10, 20, 30, 255])));
        let mut jpeg = Vec::new();
        {
            use image::ImageEncoder as _;
            let rgb = img.to_rgb8();
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpeg, 80)
                .write_image(
                    rgb.as_raw(),
                    rgb.width(),
                    rgb.height(),
                    image::ExtendedColorType::Rgb8,
                )
                .unwrap();
        }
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

        let untouched = resize_in_process(&bytes, "image/jpeg", &ResizeOpts::default()).unwrap();
        assert_eq!(untouched.bytes, bytes, "orientation {orientation} fit keep");
        let swapped = orientation >= 5;
        assert_eq!(
            (untouched.original_width, untouched.original_height),
            if swapped { (8, 12) } else { (12, 8) }
        );
        let resized = resize_in_process(
            &bytes,
            "image/jpeg",
            &ResizeOpts {
                max_width: 6,
                max_height: 6,
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(
            (resized.width, resized.height),
            if swapped { (4, 6) } else { (6, 4) },
            "orientation {orientation}"
        );
    }
}

#[test]
fn corrupt_input_returns_none() {
    assert!(resize_in_process(b"not an image", "image/png", &ResizeOpts::default()).is_none());
}
