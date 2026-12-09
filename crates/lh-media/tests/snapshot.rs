//! Snapshot normalization and the provider-safe PNG form.
//! parity: learnharness/tests/learner-image-snapshots.test.ts:95-134,
//! learnharness/src/agent/subagents/headless.ts:456-502 — spec 02/04.

use std::io::Cursor;

use image::{DynamicImage, ImageBuffer, Rgba};
use lh_media::{b64_decode, normalize_snapshot, provider_safe_png, sha256_hex, sniff_mime};

fn solid(width: u32, height: u32, format: image::ImageFormat) -> Vec<u8> {
    let img = DynamicImage::ImageRgba8(ImageBuffer::from_pixel(
        width,
        height,
        Rgba([200, 30, 30, 255]),
    ));
    let img = if format == image::ImageFormat::Jpeg {
        DynamicImage::ImageRgb8(img.to_rgb8())
    } else {
        img
    };
    let mut out = Vec::new();
    img.write_to(&mut Cursor::new(&mut out), format).unwrap();
    out
}

fn crc32(buf: &[u8]) -> u32 {
    let mut c: u32 = !0;
    for &byte in buf {
        c ^= u32::from(byte);
        for _ in 0..8 {
            c = if c & 1 != 0 {
                (c >> 1) ^ 0xedb8_8320
            } else {
                c >> 1
            };
        }
    }
    !c
}

fn chunk(kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(kind);
    out.extend_from_slice(data);
    let crc = crc32(&out[4..]);
    out.extend_from_slice(&crc.to_be_bytes());
    out
}

fn insert_chunk_after_ihdr(png: &[u8], kind: &[u8; 4], data: &[u8]) -> Vec<u8> {
    // signature(8) + IHDR chunk(25) = 33.
    let mut out = png[0..33].to_vec();
    out.extend_from_slice(&chunk(kind, data));
    out.extend_from_slice(&png[33..]);
    out
}

fn parse_chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>)> {
    let mut out = Vec::new();
    let mut off = 8usize;
    while off + 12 <= png.len() {
        let len = u32::from_be_bytes([png[off], png[off + 1], png[off + 2], png[off + 3]]) as usize;
        let mut kind = [0u8; 4];
        kind.copy_from_slice(&png[off + 4..off + 8]);
        out.push((kind, png[off + 8..off + 8 + len].to_vec()));
        off += 12 + len;
    }
    out
}

// parity: learner-image-snapshots.test.ts:95-105 — JPEG metadata is
// stripped before storage/identity (re-encode), so tagged and plain
// JPEGs of the same picture share a snapshot id.
#[test]
fn jpeg_metadata_stripped_before_identity() {
    let jpeg = solid(40, 30, image::ImageFormat::Jpeg);
    let marker = b"Exif\0\0synthetic-gps-private-metadata";
    let mut segment = Vec::new();
    segment.extend_from_slice(&[0xff, 0xe1]);
    segment.extend_from_slice(&((marker.len() + 2) as u16).to_be_bytes());
    segment.extend_from_slice(marker);
    let mut tagged = jpeg[0..2].to_vec();
    tagged.extend_from_slice(&segment);
    tagged.extend_from_slice(&jpeg[2..]);

    let plain = normalize_snapshot(&jpeg, "image/jpeg").unwrap();
    let tagged_snap = normalize_snapshot(&tagged, "image/jpeg").unwrap();
    assert_eq!(sha256_hex(&tagged_snap.bytes), sha256_hex(&plain.bytes));
    assert!(!tagged_snap.bytes.windows(marker.len()).any(|w| w == marker));
    assert_eq!(tagged_snap.mime, "image/png");
    assert_eq!((tagged_snap.width, tagged_snap.height), (40, 30));
    assert_eq!(
        b64_decode(&tagged_snap.data_base64).unwrap(),
        tagged_snap.bytes
    );
}

#[test]
fn png_text_chunk_stripped_on_normalize() {
    let png = solid(40, 30, image::ImageFormat::Png);
    let text: &[u8] = b"Comment\0synthetic-private-note";
    let with_text = insert_chunk_after_ihdr(&png, b"tEXt", text);
    // Source still decodes (the chunk is well-formed)…
    assert!(image::load_from_memory(&with_text).is_ok());
    let snap = normalize_snapshot(&with_text, "image/png").unwrap();
    assert_eq!(snap.mime, "image/png");
    assert_eq!((snap.width, snap.height), (40, 30));
    assert!(!snap.bytes.windows(4).any(|w| w == b"tEXt"));
    assert!(!snap.bytes.windows(text.len()).any(|w| w == text));
    assert_eq!(sniff_mime(&snap.bytes), Some("image/png"));
}

// parity: learner-image-snapshots.test.ts:121-134 — GIF and BMP sources
// normalize to PNG snapshots at source size.
#[test]
fn gif_and_bmp_sources_become_png_snapshots() {
    let gif = b64_decode("R0lGODlhAQABAIAAAAAAAP///yH5BAEAAAAALAAAAAABAAEAAAIBRAA7").unwrap();
    let tiny = normalize_snapshot(&gif, "image/gif").unwrap();
    assert_eq!((tiny.width, tiny.height), (1, 1));
    assert_eq!(tiny.mime, "image/png");

    let mut bmp = vec![0u8; 62];
    bmp[0..2].copy_from_slice(b"BM");
    bmp[2..6].copy_from_slice(&62u32.to_le_bytes());
    bmp[10..14].copy_from_slice(&54u32.to_le_bytes());
    bmp[14..18].copy_from_slice(&40u32.to_le_bytes());
    bmp[18..22].copy_from_slice(&2i32.to_le_bytes());
    bmp[22..26].copy_from_slice(&1i32.to_le_bytes());
    bmp[26..28].copy_from_slice(&1u16.to_le_bytes());
    bmp[28..30].copy_from_slice(&24u16.to_le_bytes());
    bmp[34..38].copy_from_slice(&8u32.to_le_bytes());
    bmp[54..60].copy_from_slice(&[0, 0, 255, 0, 255, 0]);
    let converted = normalize_snapshot(&bmp, "image/bmp").unwrap();
    assert_eq!((converted.width, converted.height), (2, 1));
    assert_eq!(converted.mime, "image/png");
}

#[test]
fn undecodable_input_is_an_error() {
    assert_eq!(
        normalize_snapshot(b"not an image", "image/png").unwrap_err(),
        "Could not decode image"
    );
}

// parity: headless.ts:456-482 — split IDATs merge into one chunk with
// the identical zlib stream; single-IDAT and non-PNG pass through.
#[test]
fn provider_safe_png_merges_split_idat() {
    let png = solid(16, 16, image::ImageFormat::Png);
    let parts = parse_chunks(&png);
    let idat_data: Vec<u8> = parts
        .iter()
        .filter(|(kind, _)| kind == b"IDAT")
        .flat_map(|(_, data)| data.clone())
        .collect();
    assert!(!idat_data.is_empty());
    let half = idat_data.len() / 2;

    // Rebuild with the IDAT stream split in two (Chrome shape).
    let mut split = png[0..8].to_vec();
    let mut emitted = false;
    for (kind, data) in &parts {
        if kind == b"IDAT" {
            if !emitted {
                split.extend_from_slice(&chunk(b"IDAT", &idat_data[..half]));
                split.extend_from_slice(&chunk(b"IDAT", &idat_data[half..]));
                emitted = true;
            }
        } else {
            split.extend_from_slice(&chunk(kind, data));
        }
    }
    let merged = provider_safe_png(&split);
    let merged_parts = parse_chunks(&merged);
    let idats: Vec<&Vec<u8>> = merged_parts
        .iter()
        .filter(|(kind, _)| kind == b"IDAT")
        .map(|(_, data)| data)
        .collect();
    assert_eq!(idats.len(), 1, "exactly one IDAT after merge");
    assert_eq!(
        idats[0].as_slice(),
        idat_data.as_slice(),
        "zlib stream byte-identical"
    );
    // Non-IDAT chunks keep their order around the merged IDAT.
    let kinds: Vec<&[u8; 4]> = merged_parts.iter().map(|(k, _)| k).collect();
    assert_eq!(kinds, vec![b"IHDR", b"IDAT", b"IEND"]);

    // Already-canonical and non-PNG inputs are untouched.
    assert_eq!(provider_safe_png(&png), png);
    assert_eq!(provider_safe_png(b"hello"), b"hello".to_vec());
}
