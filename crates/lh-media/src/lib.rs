//! Image handling for LearnHarness: magic-byte MIME sniffing,
//! header-only dimension caps, EXIF orientation, the Photon-ladder
//! resize, snapshot normalization and the provider-safe PNG form.
//!
//! Ports (behavior + error strings verbatim):
//! - `src/agent/image-processing/mime.mjs`
//! - `src/agent/tools/learner-image-dimensions.ts`
//! - `src/agent/image-processing/exif-orientation.mjs`
//! - `src/agent/image-processing/resize-core.mjs` / `convert.mjs`
//! - `src/agent/subagents/headless.ts` (`providerSafePng`)

pub mod dimensions;
pub mod exif;
pub mod mime;
pub mod png;
pub mod resize;

pub use dimensions::{
    check_image_dimensions, MAX_LEARNER_IMAGE_BYTES, MAX_LEARNER_IMAGE_PIXELS,
    MAX_LEARNER_IMAGE_SIDE,
};
pub use exif::{apply_orientation, exif_orientation};
pub use mime::{sniff_file_prefix, sniff_mime, IMAGE_TYPE_SNIFF_BYTES};
pub use png::provider_safe_png;
pub use resize::{
    b64_decode, b64_encode, convert_to_png, normalize_snapshot, resize_in_process, sha256_hex,
    ResizeOpts, ResizeOutcome, SnapshotImage, DEFAULT_MAX_BYTES_BASE64,
};
