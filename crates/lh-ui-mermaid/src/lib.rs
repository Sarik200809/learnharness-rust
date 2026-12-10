//! LearnHarness Mermaid rendering core: pure-Rust `merman` 0.12.0 behind a
//! thin, renderer-agnostic wrapper (Batch C4 step 1).
//!
//! Headless by design: no GPUI/`lh-app` types cross this boundary, and no
//! `lh-*` crate is depended on (the crate law for `lh-ui-mermaid` allows
//! `lh-core`/`lh-ui-math` at most; the `\rule` rewrite is a string-level
//! pre-render transform, so no `lh-ui-math` dependency is needed — see
//! `prepare` module docs). Downstream GPUI integration consumes the
//! DrawList JSON value (or the outlined-SVG string on the fallback route)
//! plus `view_box`/`holder_em`.
//!
//! Spike verdict: `spec/spikes/merman.md` — adopt `merman =0.12.0` with
//! features `all-diagrams, svg, layout-dagre, layout-cytoscape, math,
//! outlined-svg, draw-list, native-fonts, bundled-fonts` (no EPL-2.0
//! `layout-elk`); 63/71 corpus renders, 0 valid failures, 0 panics.
//!
//! Wrapper duties on top of merman (spike §Recommendation):
//! 1. Strip source `%%{init}%%` directives and frontmatter `config:`,
//!    then prepend synthesized classic frontmatter per family
//!    (flowchart dig recipe / sequence-class recipe / plain) — D93.
//! 2. Clamp `\rule` dimensions inside `$$…$$` spans to ≤25em by rewrite
//!    — D95.
//! 3. Null every DrawList group `interaction`; outlined output is
//!    link/image-free by construction and safety-scanned before exposure
//!    — D94 (`links:false`, `images:false`).
//! 4. Pin classic `themeVariables` from the house `--pele-*` token
//!    snapshot at `fontSize: 16`; cache key includes theme; holder cap
//!    `em = viewBoxWidth / 16` exposed on the outcome.
//! 5. Typed `IncompleteFence` outcome for partial fences (the Markdown
//!    layer's fence-closed gate is authoritative); parse failures map to
//!    the oracle `MermaidError` card shape — D96.
//! 6. One bundled-font outlined renderer built once (`OnceLock`); the
//!    DrawList route needs no font context.
//!
//! parity:
//! - `learnharness/components/mermaid-render.ts:43-57` — `fontSize: 16`,
//!   `images:false`, `links:false`, Temml `trust:false,
//!   throwOnError:true, maxSize:[25,300]` (the `\rule` rewrite + D94/D95).
//! - `learnharness/components/mermaid-render.ts:29` — invalid/blocked TeX
//!   falls back to literal `$$…$$` text inside the (still rendered)
//!   diagram; merman's math preparation does the same, pinned by tests.
//! - `learnharness/app/globals.css:104-114` — `--pele-*` token names
//!   mirrored by [`MermaidTheme`].
//! - `spec/06-ui-design.md` §2.10 (mermaid fence contracts), §3.3 item 2
//!   (merman recommendation + spike gates); `spec/07-architecture.md`
//!   §3.5 dependency law — only external `merman`/`serde`/`thiserror`.

pub mod cache;
pub mod error;
pub mod outcome;
pub mod prepare;
pub mod render;
pub mod theme;

/// Merman's typed DrawList schema module, re-exported through the facade
/// (spike `spec/spikes/mermaid-gpui.md` §9.1) so GPUI replay can match on
/// `draw_list::DrawItem` etc. without depending on `merman` directly.
pub use merman::draw_list;
pub use merman::draw_list::DrawList;

pub use cache::{CacheStats, MermaidCache};
pub use error::{DiagnosticSpan, MermaidError, MermaidErrorKind};
pub use outcome::{RenderOutcome, RenderRoute, RenderedDiagram, ViewBox};
pub use prepare::{
    check_incomplete, prepare, IncompleteReason, PreparedSource, Recipe, MAX_RULE_DIM_EM,
};
pub use render::render;
pub use theme::{MermaidTheme, RenderContext, FONT_SIZE_PX};
