//! Image handling for LearnHarness: magic-byte MIME sniffing,
//! header-only dimension caps, EXIF orientation, the Photon-ladder
//! resize, snapshot normalization and the provider-safe PNG form.
//!
//! Ports (behavior + error strings verbatim):
//! - `src/agent/image-processing/mime.mjs`
//! - `src/agent/tools/learner-image-dimensions.ts`
//! - `src/agent/image-processing/exif-orientation.mjs`
//! - `src/agent/image-processing/resize-core.mjs` / `convert.mjs`
//! - `src/agent/image-processing/index.ts` (`processImage` envelope + hints)
//! - `src/agent/subagents/headless.ts` (`providerSafePng`)

pub mod dimensions;
pub mod exif;
pub mod mime;
pub mod pdf;
pub mod png;
pub mod process;
pub mod resize;
pub mod svg;

pub use dimensions::{
    check_image_dimensions, MAX_LEARNER_IMAGE_BYTES, MAX_LEARNER_IMAGE_PIXELS,
    MAX_LEARNER_IMAGE_SIDE,
};
pub use exif::{apply_orientation, exif_orientation};
pub use mime::{sniff_file_prefix, sniff_mime, IMAGE_TYPE_SNIFF_BYTES};
pub use pdf::{
    parse_page_spec, pdf_canvas_geometry, pdf_extract, pdf_info, pdf_page_count_bytes,
    pdf_search, probe_pdf, render_page_png, render_pdf_pages, spec_numbers, CanvasGeometry,
    PdfEngine, PdfInfo, PdfMarkdownPage, PdfPageInfo, PdfSearchHit, PdfiumEngine, PdfCrop,
    MAX_PDF_CANVAS_PIXELS, MAX_PDF_CANVAS_SIDE, MAX_PDF_FIGURE_BYTES, PDF_FIGURE_SIZE_ERROR,
};
pub use png::provider_safe_png;
pub use process::{
    process_image, process_image_with_setting, ProcessedImage, ResizeEnvelope, ResizeSetting,
    OMITTED_CONVERSION_MESSAGE, OMITTED_RESIZE_MESSAGE,
};
pub use resize::{
    b64_decode, b64_encode, convert_to_png, normalize_snapshot, resize_in_process, sha256_hex,
    ResizeOpts, ResizeOutcome, SnapshotImage, DEFAULT_MAX_BYTES_BASE64,
};
pub use svg::{
    annotation_placement_problem, embed_learner_image, render_svg, svg_image_source, svg_viewport,
    RenderSvgOptions, LEARNER_IMAGE_HREF,
};
