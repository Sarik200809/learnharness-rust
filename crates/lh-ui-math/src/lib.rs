//! LearnHarness math rendering core: RaTeX 0.1.16 parse+layout behind a
//! thin, renderer-agnostic wrapper.
//!
//! Headless by design (Batch C2 step 1): no GPUI/`lh-app` types cross this
//! boundary. Downstream GPUI integration consumes the em-metric
//! [`DisplayList`] (re-exported from `ratex-types`) and the
//! [`RenderOutcome::Literal`] fallback shape.
//!
//! Spike verdict: `spec/spikes/math.md` — RaTeX integrates as-is
//! (149/149 valid corpus cases render, 0 security-bearing invalid renders,
//! median 7.3µs vs the spec 06 §3.3 <2ms gate).
//!
//! Wrapper duties on top of RaTeX:
//! 1. Typed errors, never panics on adversarial input
//!    ([`render`] falls back to [`RenderOutcome::Literal`]; [`try_render`]
//!    returns the [`MathError`]).
//! 2. Literal fallback contract: [`LiteralMath::tex`] is the exact source
//!    (oracle `data-tex` parity) and [`LiteralMath::fallback_text`] is the
//!    `$…$`/`$$…$$` literal the UI paints.
//! 3. Size clamp (deviation D91): post-layout reject width or
//!    height+depth > [`MAX_BOX_DIM_EM`]em. See `render` module docs for why
//!    post-layout beats a `\rule` pre-scan.
//! 4. Security posture (D90/D92): `\includegraphics` parse-rejected →
//!    Literal; `\href` renders label-only (no URL carrier exists in
//!    `DisplayItem`); `\htmlClass`/`\htmlStyle`/`\htmlId`/`\url` drop
//!    attributes by construction.
//! 5. Bounded LRU cache ([`MathCache`]) keyed `(tex, display_mode)` —
//!    renderer-agnostic em metrics exclude font-size/color/scale from the
//!    key (spec 06 §3.3 item 1.3 full tuple is a downstream GPUI concern).
//! 6. Baseline metrics API: [`FormulaMetrics`] / [`RenderedMath::metrics`]
//!    expose width/height/depth in em separately per formula.
//!
//! parity:
//! - `learnharness/components/transcript-math.ts:5,46` — KaTeX plugin with
//!   source retained as `data-tex`; this crate retains the exact source on
//!   both outcome variants.
//! - `learnharness/components/mermaid-render.ts:29,50-57` — invalid TeX →
//!   literal `$$…$$`; Temml `trust:false, throwOnError:true,
//!   maxSize:[25,300]` ceiling mirrored by the D91 clamp.
//! - `learnharness/tests/katex-security.test.ts:15,18` — no `href`/`src`/
//!   anchor/script may be emitted for blocked `\href` input; structurally
//!   guaranteed here by the `DisplayItem` variant set.
//! - `spec/06-ui-design.md` §2.10 (Markdown rendering), §3.2 (`lh-ui-math`
//!   row), §3.3 item 1; `spec/07-architecture.md` §3.5 dependency law —
//!   this crate depends on no `lh-*` crate (only external `ratex-*` +
//!   `thiserror`), satisfying the UI-crate law trivially.

pub mod cache;
pub mod error;
pub mod outcome;
pub mod render;

pub use cache::{CacheStats, MathCache};
pub use error::MathError;
pub use outcome::{DisplayMode, FormulaMetrics, LiteralMath, RenderOutcome, RenderedMath};
pub use render::{render, try_render, MAX_BOX_DIM_EM};

/// The renderer-agnostic display list (em coordinates), re-exported so
/// downstream GPUI code consumes one canonical type from this crate.
/// parity: `spec/spikes/math.md` §Security verdict — `DisplayItem`
/// (`ratex-types-0.1.16/src/display_item.rs:19-56`) has exactly four
/// variants and no link/image/foreign-object carrier.
pub use ratex_types::DisplayList;
