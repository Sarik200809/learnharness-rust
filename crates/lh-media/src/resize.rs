//! In-process resize ladder and snapshot normalization.
//! TS: `src/agent/image-processing/resize-core.mjs`,
//! `src/agent/image-processing/convert.mjs`,
//! `src/agent/image-processing/learner-image-worker.mjs`,
//! `src/agent/tools/learner-image.ts:80-89`.

use base64::Engine as _;
use image::{DynamicImage, ImageEncoder};

use crate::exif::{apply_orientation, exif_orientation};

/// TS: `DEFAULT_MAX_BYTES` (`resize-core.mjs:11`) — 4.5 MiB of base64.
pub const DEFAULT_MAX_BYTES_BASE64: usize = 4_718_592;

/// Caller-supplied resize limits.
/// TS: `ModelImageResizeOptions` + `DEFAULT_OPTIONS`
/// (`resize-core.mjs:12-17`).
#[derive(Debug, Clone, Copy)]
pub struct ResizeOpts {
    pub max_width: u32,
    pub max_height: u32,
    pub max_bytes_base64: usize,
    pub jpeg_quality: u8,
}

impl Default for ResizeOpts {
    fn default() -> Self {
        Self {
            max_width: 2000,
            max_height: 2000,
            max_bytes_base64: DEFAULT_MAX_BYTES_BASE64,
            jpeg_quality: 80,
        }
    }
}

/// One resized (or already-fit) image.
/// TS: `ResizedImage` (`image-processing/types.ts:10-18`).
#[derive(Debug, Clone)]
pub struct ResizeOutcome {
    pub bytes: Vec<u8>,
    pub mime: String,
    pub width: u32,
    pub height: u32,
    pub original_width: u32,
    pub original_height: u32,
    pub was_resized: bool,
}

/// A normalized, metadata-free snapshot ready to store.
/// TS: the worker result + `ImageSnapshot` (`learner-image.ts:80-89`).
#[derive(Debug, Clone)]
pub struct SnapshotImage {
    pub mime: String,
    pub data_base64: String,
    pub width: u32,
    pub height: u32,
    pub bytes: Vec<u8>,
}

fn base64_len(byte_len: usize) -> usize {
    // TS encodeCandidate measures the base64 string length, which is
    // ceil(len/3)*4 (resize-core.mjs:19-24; input size at :41).
    byte_len.div_ceil(3) * 4
}

fn encode_png(image: &DynamicImage) -> Option<Vec<u8>> {
    let mut out = Vec::new();
    let encoder = image::codecs::png::PngEncoder::new(&mut out);
    encoder
        .write_image(
            image.as_bytes(),
            image.width(),
            image.height(),
            image.color().into(),
        )
        .ok()?;
    Some(out)
}

fn encode_jpeg(image: &DynamicImage, quality: u8) -> Option<Vec<u8>> {
    // Photon get_bytes_jpeg converts to RGB; the JPEG encoder has no
    // alpha channel (resize-core.mjs:83).
    let rgb = image.to_rgb8();
    let mut out = Vec::new();
    let encoder = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality);
    encoder
        .write_image(
            rgb.as_raw(),
            rgb.width(),
            rgb.height(),
            image::ExtendedColorType::Rgb8,
        )
        .ok()?;
    Some(out)
}

/// Decode image bytes with decompression-bomb limits (16384px per side,
/// 256 MiB max allocation) instead of the unbounded
/// `image::load_from_memory`. `image` 0.25's `Limits` is
/// `#[non_exhaustive]`, so it is built from `Default` + field mutation;
/// `ImageReader::limits` is a setter, applied before `decode`.
pub(crate) fn decode_image_limited(bytes: &[u8]) -> Option<DynamicImage> {
    let mut reader = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format()
        .ok()?;
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(16_384);
    limits.max_image_height = Some(16_384);
    limits.max_alloc = Some(256 * 1024 * 1024);
    reader.limits(limits);
    reader.decode().ok()
}

/// Encode any decoded image as PNG (metadata strip + orientation bake).
/// TS: `convertImageBytesToPng` (`convert.mjs:21-25`).
pub fn convert_to_png(bytes: &[u8]) -> Option<Vec<u8>> {
    let decoded = decode_image_limited(bytes)?;
    let oriented = apply_orientation(decoded, exif_orientation(bytes));
    encode_png(&oriented)
}

/// Resize to fit within the limits, mirroring `resizeImageInProcess`
/// (`resize-core.mjs:39-130`): already-fit inputs return their original
/// bytes; otherwise PNG-then-JPEG candidates are tried at the
/// sequential-rounding target size, shrinking by floor(0.75) per round.
/// `None` when the image cannot be decoded or cannot fit even at 1×1.
pub fn resize_in_process(bytes: &[u8], mime: &str, opts: &ResizeOpts) -> Option<ResizeOutcome> {
    let decoded = decode_image_limited(bytes)?;
    let image = apply_orientation(decoded, exif_orientation(bytes));
    resize_decoded(&image, bytes, mime, opts)
}

/// The resize ladder over an already-decoded, orientation-baked image.
/// `input_bytes` is the encoded form the already-fit fast path measures
/// (base64 size) and returns verbatim — for [`resize_in_process`] the
/// caller's bytes, for [`normalize_snapshot`] the freshly encoded PNG.
/// Taking the decoded image lets callers that already decoded once skip
/// a redundant encode→decode round trip.
fn resize_decoded(
    image: &DynamicImage,
    input_bytes: &[u8],
    mime: &str,
    opts: &ResizeOpts,
) -> Option<ResizeOutcome> {
    let input_base64_size = base64_len(input_bytes.len());
    let original_width = image.width();
    let original_height = image.height();

    // Check if already within all limits (dimensions AND encoded size).
    if original_width <= opts.max_width
        && original_height <= opts.max_height
        && input_base64_size < opts.max_bytes_base64
    {
        let format = mime.split('/').nth(1).unwrap_or("png");
        return Some(ResizeOutcome {
            bytes: input_bytes.to_vec(),
            mime: if mime.is_empty() {
                format!("image/{format}")
            } else {
                mime.to_string()
            },
            width: original_width,
            height: original_height,
            original_width,
            original_height,
            was_resized: false,
        });
    }

    // Initial dimensions: sequential width-then-height rounding
    // (resize-core.mjs:68-77) — NOT a one-step scale.
    let mut target_width = original_width;
    let mut target_height = original_height;
    if target_width > opts.max_width {
        target_height = ((f64::from(target_height) * f64::from(opts.max_width))
            / f64::from(target_width))
        .round() as u32;
        target_width = opts.max_width;
    }
    if target_height > opts.max_height {
        target_width = ((f64::from(target_width) * f64::from(opts.max_height))
            / f64::from(target_height))
        .round() as u32;
        target_height = opts.max_height;
    }
    if target_width == 0 || target_height == 0 {
        // Photon could not build a 0-sized image; TS's catch maps any
        // such failure to null (resize-core.mjs:122-124).
        return None;
    }

    // Quality steps deduped in insertion order (resize-core.mjs:91).
    let mut quality_steps: Vec<u8> = Vec::new();
    for q in [opts.jpeg_quality, 85, 70, 55, 40] {
        if !quality_steps.contains(&q) {
            quality_steps.push(q);
        }
    }

    let mut current_width = target_width;
    let mut current_height = target_height;
    loop {
        let resized = image.resize_exact(
            current_width,
            current_height,
            image::imageops::FilterType::Lanczos3,
        );
        // Candidates: PNG first, then JPEG qualities (first under cap wins).
        let mut candidates: Vec<(Vec<u8>, &'static str)> =
            Vec::with_capacity(1 + quality_steps.len());
        if let Some(png) = encode_png(&resized) {
            candidates.push((png, "image/png"));
        }
        for q in &quality_steps {
            if let Some(jpeg) = encode_jpeg(&resized, *q) {
                candidates.push((jpeg, "image/jpeg"));
            }
        }
        for (candidate_bytes, candidate_mime) in candidates {
            if base64_len(candidate_bytes.len()) < opts.max_bytes_base64 {
                return Some(ResizeOutcome {
                    mime: candidate_mime.to_string(),
                    bytes: candidate_bytes,
                    width: current_width,
                    height: current_height,
                    original_width,
                    original_height,
                    was_resized: true,
                });
            }
        }
        if current_width == 1 && current_height == 1 {
            break;
        }
        let next_width = if current_width == 1 {
            1
        } else {
            ((f64::from(current_width) * 0.75).floor() as u32).max(1)
        };
        let next_height = if current_height == 1 {
            1
        } else {
            ((f64::from(current_height) * 0.75).floor() as u32).max(1)
        };
        if next_width == current_width && next_height == current_height {
            break;
        }
        current_width = next_width;
        current_height = next_height;
    }
    None
}

/// Normalize source image bytes into a stored snapshot: decode + EXIF
/// bake + PNG re-encode (metadata strip), then the 1600×1600 / 1 MiB
/// resize ladder.
/// TS: `learner-image-worker.mjs:7-16` + `learnerImageFromBytes`
/// (`learner-image.ts:80-89`).
pub fn normalize_snapshot(bytes: &[u8], _mime: &str) -> Result<SnapshotImage, String> {
    // Decode + EXIF-bake once (the `convert_to_png` step), encode the
    // metadata-free PNG, then run the ladder over the already-decoded
    // image against those PNG bytes — no second decode of the PNG.
    // A PNG encode failure maps to the same error `convert_to_png`
    // produced before.
    let decoded =
        decode_image_limited(bytes).ok_or_else(|| "Could not decode image".to_string())?;
    let oriented = apply_orientation(decoded, exif_orientation(bytes));
    let png = encode_png(&oriented).ok_or_else(|| "Could not decode image".to_string())?;
    let opts = ResizeOpts {
        max_width: 1600,
        max_height: 1600,
        max_bytes_base64: 1024 * 1024,
        jpeg_quality: 80,
    };
    let stored = resize_decoded(&oriented, &png, "image/png", &opts)
        .ok_or_else(|| "Could not shrink image to an embeddable size".to_string())?;
    if stored.mime != "image/png" && stored.mime != "image/jpeg" {
        return Err("Unexpected stored image format".to_string());
    }
    Ok(SnapshotImage {
        data_base64: b64_encode(&stored.bytes),
        mime: stored.mime,
        width: stored.width,
        height: stored.height,
        bytes: stored.bytes,
    })
}

/// Standard base64 encoding (the stored snapshot payload form).
pub fn b64_encode(bytes: &[u8]) -> String {
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// Standard base64 decoding; `None` on malformed input.
pub fn b64_decode(data: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD.decode(data).ok()
}

/// Lowercase hex SHA-256 — the snapshot identity.
/// TS: `createHash("sha256")...digest("hex")` (`learner-image.ts:87`).
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest as _;
    let digest = sha2::Sha256::digest(bytes);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}
