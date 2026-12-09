//! Model-envelope image processing: MIME normalization, conversion
//! hints, dimension notes and omission messages around the resize core.
//! TS: `src/agent/image-processing/index.ts` (`processImage`, :37-59),
//! `src/agent/image-processing/resize.ts` (`formatDimensionNote`, :61-65),
//! `src/agent/image-processing/types.ts` (:3-33),
//! `src/agent/image-processing/convert.mjs` (:21-25),
//! `src/agent/image-processing/resize-core.mjs` (:11-17 defaults).
//!
//! TS shape mapping (note: this codebase's `ProcessImageOptions` is
//! `{ autoResizeImages?: boolean, resizeOptions?: ModelImageResizeOptions }`
//! at `types.ts:20-23` — there is no `{ resize?: false | ... }` field):
//! - [`ResizeSetting::Enveloped`] mirrors `autoResizeImages: true`
//!   (the TS default when the option is absent) with `resizeOptions`
//!   mapped field-by-field (`maxWidth`/`maxHeight`/`maxBytes`/
//!   `jpegQuality`); `maxBytes` is a base64-length cap, hence
//!   [`ResizeEnvelope::max_bytes_base64`].
//! - [`ResizeSetting::Passthrough`] mirrors `autoResizeImages: false`:
//!   normalization/conversion and the conversion hint still happen, but
//!   no resize is attempted and no dimension note is produced
//!   (`index.ts:55-58`). In particular a BMP is *still* converted to PNG
//!   in passthrough mode (test at `image-processing.test.ts:293-296`),
//!   and corrupt bytes carrying a supported MIME pass through untouched
//!   (`image-processing.test.ts:288`).
//!
//! Divergences from TS (recorded, not silent):
//! - TS returns base64 `data`; this API returns raw `bytes`. Encoding is
//!   the caller's job (`crate::resize::b64_encode`).
//! - Re-encoded bytes come from the `image` crate rather than Photon;
//!   byte-level differences are the known encoder divergence D23 in
//!   `spec/parity-deviations.md`. The already-fit fast path in the resize
//!   core returns input bytes unchanged, so small images keep identical
//!   bytes cross-app.
//! - TS's passthrough result carries no dimensions. [`ProcessedImage::Processed`]
//!   reports header-derived (EXIF-oriented) dimensions there, falling back
//!   to a decode, and `0x0` for undecodable bytes — which passthrough,
//!   unlike the enveloped path, still returns as `Processed`.

use std::borrow::Cow;

use crate::resize::{convert_to_png, resize_in_process, ResizeOpts, ResizeOutcome};

/// TS: omitted message when normalization/conversion fails
/// (`index.ts:41`).
pub const OMITTED_CONVERSION_MESSAGE: &str =
    "[Image omitted: could not be converted to a supported inline image format.]";

/// TS: omitted message when the resize core cannot fit the image
/// (undecodable input, or nothing fits even at 1×1) (`index.ts:46`).
pub const OMITTED_RESIZE_MESSAGE: &str =
    "[Image omitted: could not be resized below the inline image size limit.]";

/// Caller-supplied model image limits — the envelope an image must fit.
/// TS: `ModelImageResizeOptions` (`types.ts:3-8`) merged over
/// `DEFAULT_OPTIONS` (`resize-core.mjs:12-17`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ResizeEnvelope {
    pub max_width: u32,
    pub max_height: u32,
    /// Base64 payload cap (strict `<` in the resize core).
    /// TS: `maxBytes`, default `4.5 * 1024 * 1024` (`resize-core.mjs:11`).
    pub max_bytes_base64: usize,
    pub jpeg_quality: u8,
}

impl Default for ResizeEnvelope {
    fn default() -> Self {
        Self {
            max_width: 2000,
            max_height: 2000,
            max_bytes_base64: 4_718_592,
            jpeg_quality: 80,
        }
    }
}

/// Whether `processImage` resizes to a model envelope or passes the
/// normalized bytes through. See the module docs for the TS mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ResizeSetting {
    Enveloped(ResizeEnvelope),
    Passthrough,
}

impl Default for ResizeSetting {
    fn default() -> Self {
        Self::Enveloped(ResizeEnvelope::default())
    }
}

impl From<ResizeEnvelope> for ResizeSetting {
    fn from(envelope: ResizeEnvelope) -> Self {
        Self::Enveloped(envelope)
    }
}

/// Outcome of [`process_image`] / [`process_image_with_setting`].
/// TS: `ProcessImageResult` (`types.ts:25-33`), with raw bytes instead
/// of base64 `data` and `notes` for `hints`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProcessedImage {
    Processed {
        mime: String,
        bytes: Vec<u8>,
        /// Displayed (post-resize, EXIF-oriented) dimensions. In
        /// passthrough mode these are best-effort header dimensions
        /// (`0x0` when undecodable); see the module docs.
        width: u32,
        height: u32,
        /// TS `hints`, in order: conversion note first, then the
        /// dimension note (`index.ts:48-53`).
        notes: Vec<String>,
        /// True when normalization had to convert an unsupported MIME
        /// via PNG decode+encode (e.g. BMP → PNG), regardless of the
        /// final MIME a later resize may have chosen. A PNG→JPEG
        /// re-encode *during resize* is not a conversion and stays
        /// `false`, matching the TS conversion hint, which only
        /// describes the normalize step.
        was_converted: bool,
    },
    Omitted {
        message: String,
    },
}

/// TS: `baseMimeType` (`index.ts:9-11`) — strip parameters, trim, lowercase.
fn base_mime_type(mime_type: &str) -> String {
    mime_type
        .split(';')
        .next()
        .unwrap_or(mime_type)
        .trim()
        .to_lowercase()
}

/// TS: `normalizeSupportedImageMimeType` (`index.ts:13-22`).
/// `image/bmp` is deliberately absent: it is supported for sniffing but
/// must convert to PNG before inline use.
fn normalize_supported_mime(base: &str) -> Option<&'static str> {
    match base {
        "image/png" => Some("image/png"),
        "image/jpeg" | "image/jpg" => Some("image/jpeg"),
        "image/gif" => Some("image/gif"),
        "image/webp" => Some("image/webp"),
        _ => None,
    }
}

/// TS: `normalizeImage` (`index.ts:24-30`).
struct NormalizedImage<'a> {
    bytes: Cow<'a, [u8]>,
    mime: &'static str,
    /// `convertedFrom`: the (lowercased, parameter-stripped) original
    /// MIME, present only when the PNG conversion ran. May be empty
    /// when the caller passed an empty MIME — TS's hint suppresses
    /// that case (`index.ts:32-35`).
    converted_from: Option<String>,
}

fn normalize_image<'a>(bytes: &'a [u8], mime_type: &str) -> Option<NormalizedImage<'a>> {
    let base = base_mime_type(mime_type);
    if let Some(mime) = normalize_supported_mime(&base) {
        return Some(NormalizedImage {
            bytes: Cow::Borrowed(bytes),
            mime,
            converted_from: None,
        });
    }
    let png = convert_to_png(bytes)?;
    Some(NormalizedImage {
        bytes: Cow::Owned(png),
        mime: "image/png",
        converted_from: Some(base),
    })
}

/// TS: `conversionHint` (`index.ts:32-35`).
fn conversion_hint(from: Option<&str>, to: &str) -> Option<String> {
    let from = from?;
    if from.is_empty() || from == to {
        return None;
    }
    Some(format!("[Image converted from {from} to {to}.]"))
}

/// TS: `formatDimensionNote` (`resize.ts:61-65`). The scale derives
/// from widths only, even when the height ratio differs.
fn format_dimension_note(result: &ResizeOutcome) -> Option<String> {
    if !result.was_resized {
        return None;
    }
    let scale = f64::from(result.original_width) / f64::from(result.width);
    Some(format!(
        "[Image: original {}x{}, displayed at {}x{}. Multiply coordinates by {:.2} to map to original image.]",
        result.original_width, result.original_height, result.width, result.height, scale
    ))
}

/// Best-effort dimensions for the passthrough path, where TS never
/// decodes: header parse first (no pixel allocation, EXIF-checked for
/// the >= 5 swap), then a decode for headers the capped header parser
/// rejects (e.g. wider than the learner-image caps), else `0x0`.
fn passthrough_dimensions(bytes: &[u8], mime: &str) -> (u32, u32) {
    if let Ok((width, height)) = crate::dimensions::check_image_dimensions(bytes, mime) {
        return if crate::exif::exif_orientation(bytes) >= 5 {
            (height, width)
        } else {
            (width, height)
        };
    }
    if let Some(decoded) = crate::resize::decode_image_limited(bytes) {
        let oriented =
            crate::exif::apply_orientation(decoded, crate::exif::exif_orientation(bytes));
        return (oriented.width(), oriented.height());
    }
    (0, 0)
}

fn to_resize_opts(envelope: &ResizeEnvelope) -> ResizeOpts {
    ResizeOpts {
        max_width: envelope.max_width,
        max_height: envelope.max_height,
        max_bytes_base64: envelope.max_bytes_base64,
        jpeg_quality: envelope.jpeg_quality,
    }
}

/// Process `bytes` (with caller-declared/sniffed `sniffed_mime`) into a
/// model envelope: normalize the MIME (converting unsupported formats
/// such as BMP to PNG first), then run the shared resize core.
/// TS: `processImage` with `autoResizeImages` true (`index.ts:37-54`).
pub fn process_image(
    bytes: &[u8],
    sniffed_mime: &str,
    envelope: &ResizeEnvelope,
) -> ProcessedImage {
    process_image_with_setting(bytes, sniffed_mime, &ResizeSetting::Enveloped(*envelope))
}

/// [`process_image`] with an explicit [`ResizeSetting`]; the
/// [`ResizeSetting::Passthrough`] variant mirrors TS
/// `autoResizeImages: false`.
pub fn process_image_with_setting(
    bytes: &[u8],
    sniffed_mime: &str,
    setting: &ResizeSetting,
) -> ProcessedImage {
    let normalized = match normalize_image(bytes, sniffed_mime) {
        Some(normalized) => normalized,
        None => {
            return ProcessedImage::Omitted {
                message: OMITTED_CONVERSION_MESSAGE.to_string(),
            }
        }
    };
    let was_converted = normalized.converted_from.is_some();

    match setting {
        ResizeSetting::Enveloped(envelope) => {
            let resized = match resize_in_process(
                &normalized.bytes,
                normalized.mime,
                &to_resize_opts(envelope),
            ) {
                Some(resized) => resized,
                None => {
                    return ProcessedImage::Omitted {
                        message: OMITTED_RESIZE_MESSAGE.to_string(),
                    }
                }
            };
            let mut notes = Vec::new();
            if let Some(hint) = conversion_hint(normalized.converted_from.as_deref(), &resized.mime)
            {
                notes.push(hint);
            }
            if let Some(note) = format_dimension_note(&resized) {
                notes.push(note);
            }
            ProcessedImage::Processed {
                mime: resized.mime,
                bytes: resized.bytes,
                width: resized.width,
                height: resized.height,
                notes,
                was_converted,
            }
        }
        ResizeSetting::Passthrough => {
            let mut notes = Vec::new();
            if let Some(hint) =
                conversion_hint(normalized.converted_from.as_deref(), normalized.mime)
            {
                notes.push(hint);
            }
            let (width, height) = passthrough_dimensions(&normalized.bytes, normalized.mime);
            ProcessedImage::Processed {
                mime: normalized.mime.to_string(),
                bytes: normalized.bytes.into_owned(),
                width,
                height,
                notes,
                was_converted,
            }
        }
    }
}
