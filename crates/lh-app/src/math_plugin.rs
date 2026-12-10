//! Hand-rolled GPUI math `MarkdownPlugin`s over `lh-ui-math` + `ratex-render`.
//!
//! Route B of `spec/spikes/math-gpui.md` (§Route B, baseline mapping): claim
//! mdast `InlineMath`/`Math` nodes, lay out with `lh-ui-math`, rasterize the
//! em `DisplayList` to a transparent PNG at cache-miss time, decode via the
//! `image` crate into a GPUI `RenderImage`, and paint inline formulas as
//! `InlineElement`s whose baseline is exactly `height_em × font_size`.
//! Display formulas render as blocks in a horizontal-scroll container.
//!
//! Fallback contract (oracle parity):
//! - `lh-ui-math` `Literal` outcomes return `None` from `parse`, leaving the
//!   node unclaimed so gpui-base renders the literal source text. Misses are
//!   never put in the raster cache (only `lh-ui-math`'s own outcome cache
//!   dedupes them).
//! - Any raster/geometry failure in `render_inline` returns `None` (plain-text
//!   fallback). The baseline guard refuses to emit a baseline gpui-base would
//!   silently discard (`inline_object.rs` validity: finite, `0 ≤ baseline ≤
//!   height`); we never clamp into validity, we fall back instead.
//!
//! Option labels: plugins are registered there too, but `InlineRenderContext`
//! carries no container width, so the oracle `calc(100%+0.4em)` cap cannot be
//! computed — interim is atomic wrap to the next line (also no scroll inside
//! the label), a wide single formula overflowing its row instead of clipping.
//! See the spike's suggested deviation line; no fake width plumbing here.

use std::collections::{HashMap, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::text::{
    markdown_ast, InlineElement, InlineRenderContext, MarkdownNode, MarkdownParseContext,
    MarkdownPlugin,
};
use gpui_kit::*;
use lh_ui_math::{DisplayMode, MathCache, RenderOutcome, RenderedMath};
use ratex_types::{Color, DisplayItem, DisplayList};

use crate::theme::LhTheme;

const INLINE_MATH_NAME: &str = "lh-inline-math";
const BLOCK_MATH_NAME: &str = "lh-block-math";

/// Capacity of the process-wide raster LRU (entries are small PNG-backed
/// images; wide formulas are the largest at a few hundred KB decoded).
const RASTER_CAPACITY: usize = 256;

/// Near-black threshold for the theme recolor: `lh-ui-math` lays out with the
/// default black (`Color::BLACK`), so every default glyph/stroke is exactly
/// black while author colors (`\textcolor{red}{…}`) are saturated and must
/// survive untouched (spike §Route B).
const NEAR_BLACK_EPSILON: f32 = 0.05;

/// Immutable theme snapshot feeding the plugins: the prose font size and the
/// foreground ink. A theme/appearance change builds a new snapshot `Arc`;
/// the raster cache is keyed on the resulting size/color values, so stale
/// entries are simply never hit again. Re-registering the extensions bumps
/// their revision without forcing a reparse (gpui-base compares parser
/// configuration, not renderer identity).
#[derive(Debug, Clone)]
pub struct MathThemeSnapshot {
    pub prose_size: f32,
    pub fg: Hsla,
}

/// Shared caches behind every plugin instance. Process-wide on purpose: the
/// plugins are rebuilt per `TextView` per frame, so per-instance caches would
/// never hit across frames and every formula would re-rasterize each frame.
struct MathCaches {
    /// `lh-ui-math` outcomes (em metrics + display list), incl. literals.
    math: MathCache,
    /// Decoded GPUI images keyed on the full render tuple.
    raster: RasterCache,
    /// Measured scroll-container widths per block-math node id, written by
    /// the measuring canvas in `BlockMathPlugin::render` (stage idiom) and
    /// read next frame by `block_math_width`. Poison-tolerant like the
    /// raster cache: a poisoned slot just recomputes next prepaint.
    block_widths: Mutex<HashMap<String, f32>>,
}

impl MathCaches {
    /// Last measured container width for one block-math node, if its
    /// measuring canvas has painted at least once.
    fn block_width(&self, key: &str) -> Option<f32> {
        self.block_widths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .get(key)
            .copied()
    }

    /// Record a freshly measured container width; true only when it
    /// changed — the repaint-loop guard (stage.rs `StageBounds::record`
    /// idiom): the measuring canvas defers a notify exclusively on
    /// `true`, so a stable width converges after one extra frame.
    /// Non-finite/non-positive reads never overwrite a good value.
    fn record_block_width(&self, key: &str, width: f32) -> bool {
        if !width.is_finite() || width <= 0.0 {
            return false;
        }
        let mut guard = self
            .block_widths
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.get(key) {
            Some(&old) if old == width => false,
            _ => {
                guard.insert(key.to_string(), width);
                true
            }
        }
    }
}

fn shared_caches() -> Arc<MathCaches> {
    static CACHES: OnceLock<Arc<MathCaches>> = OnceLock::new();
    CACHES
        .get_or_init(|| {
            Arc::new(MathCaches {
                math: MathCache::with_default_capacity(),
                raster: RasterCache::new(RASTER_CAPACITY),
                block_widths: Mutex::new(HashMap::new()),
            })
        })
        .clone()
}

/// Build the inline + block math plugins sharing one snapshot and the
/// process-wide caches.
pub fn math_plugins(snapshot: Arc<MathThemeSnapshot>) -> (InlineMathPlugin, BlockMathPlugin) {
    let caches = shared_caches();
    (
        InlineMathPlugin {
            snapshot: snapshot.clone(),
            caches: caches.clone(),
        },
        BlockMathPlugin { snapshot, caches },
    )
}

/// Build the plugins from the active [`LhTheme`] (prose size + text fg).
pub fn math_plugins_for_theme(theme: &LhTheme) -> (InlineMathPlugin, BlockMathPlugin) {
    math_plugins(Arc::new(MathThemeSnapshot {
        prose_size: theme.prose_size,
        fg: theme.text,
    }))
}

/// Claim one TeX span: run it through the `lh-ui-math` cache and keep the
/// `Arc<RenderedMath>` as node data. `Literal` ⇒ `None` (unclaimed node →
/// gpui-base literal-source fallback, oracle parity).
fn claim(tex: &str, mode: DisplayMode, caches: &MathCaches) -> Option<Arc<RenderedMath>> {
    match &*caches.math.render(tex, mode) {
        RenderOutcome::Rendered(rendered) => Some(Arc::new(rendered.clone())),
        RenderOutcome::Literal(_) => None,
    }
}

/// FNV-1a over the TeX source — deterministic across processes, unlike
/// `DefaultHasher` whose algorithm is explicitly unspecified.
fn tex_hash(tex: &str) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in tex.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Bucket a window scale factor to quarter steps so fractional-DPI displays
/// (1.25×, 1.5×, …) share rasters instead of minting one per sub-step.
/// Non-finite/non-positive scales fall back to 1.0.
fn dpr_bucket(scale_factor: f32) -> f32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return 1.0;
    }
    ((scale_factor * 4.0).round() / 4.0).clamp(0.25, 8.0)
}

fn hsla_to_rgba_bytes(color: Hsla) -> [u8; 4] {
    let rgba: Rgba = color.into();
    [
        (rgba.r.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.g.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.b.clamp(0.0, 1.0) * 255.0).round() as u8,
        (rgba.a.clamp(0.0, 1.0) * 255.0).round() as u8,
    ]
}

/// Full raster cache key per spec 06 §3.3 item 1.3:
/// `(tex_hash, mode, font_size_tenths, fg_color_rgba, dpr_bucket)`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RasterKey {
    tex_hash: u64,
    mode: DisplayMode,
    font_size_tenths: u32,
    fg_rgba: u32,
    dpr_bucket_x100: u32,
}

fn raster_key(rendered: &RenderedMath, font_size: f32, fg: Hsla, dpr: f32) -> RasterKey {
    let [r, g, b, a] = hsla_to_rgba_bytes(fg);
    RasterKey {
        tex_hash: tex_hash(&rendered.tex),
        mode: rendered.display_mode,
        font_size_tenths: (font_size * 10.0).round().max(0.0) as u32,
        fg_rgba: (u32::from(r) << 24) | (u32::from(g) << 16) | (u32::from(b) << 8) | u32::from(a),
        dpr_bucket_x100: (dpr * 100.0).round().max(0.0) as u32,
    }
}

/// Bounded LRU over decoded `RenderImage`s. Poison-tolerant mutex: a panic
/// while holding it must not wedge every later formula.
struct RasterCache {
    inner: Mutex<RasterInner>,
}

struct RasterInner {
    capacity: usize,
    order: VecDeque<RasterKey>,
    entries: HashMap<RasterKey, Arc<RenderImage>>,
}

impl RasterCache {
    fn new(capacity: usize) -> Self {
        Self {
            inner: Mutex::new(RasterInner {
                capacity,
                order: VecDeque::new(),
                entries: HashMap::new(),
            }),
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RasterInner> {
        self.inner
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn get(&self, key: &RasterKey) -> Option<Arc<RenderImage>> {
        let mut guard = self.lock();
        let image = guard.entries.get(key)?.clone();
        if let Some(pos) = guard.order.iter().position(|k| k == key) {
            if let Some(entry) = guard.order.remove(pos) {
                guard.order.push_back(entry);
            }
        }
        Some(image)
    }

    fn insert(&self, key: RasterKey, image: Arc<RenderImage>) {
        let mut guard = self.lock();
        if guard.capacity == 0 {
            return;
        }
        if guard.entries.contains_key(&key) {
            guard.entries.insert(key, image);
            return;
        }
        while guard.entries.len() >= guard.capacity {
            match guard.order.pop_front() {
                Some(oldest) => {
                    guard.entries.remove(&oldest);
                }
                None => break,
            }
        }
        guard.order.push_back(key);
        guard.entries.insert(key, image);
    }
}

fn is_near_black(color: Color) -> bool {
    color.r < NEAR_BLACK_EPSILON && color.g < NEAR_BLACK_EPSILON && color.b < NEAR_BLACK_EPSILON
}

/// Recolor a cloned display list for the theme: near-black items (the
/// `lh-ui-math` default ink) take the foreground color; every other color —
/// `\textcolor`, `\colorbox`, highlight rects — is preserved verbatim. The
/// item's own alpha is scaled by the foreground alpha so translucent text
/// containers (e.g. the 55%-opacity verdict card) fade the math with the prose.
fn recolored(list: &DisplayList, fg: Hsla) -> DisplayList {
    let rgba: Rgba = fg.into();
    let mut out = list.clone();
    for item in &mut out.items {
        let color = match item {
            DisplayItem::GlyphPath { color, .. }
            | DisplayItem::Line { color, .. }
            | DisplayItem::Rect { color, .. }
            | DisplayItem::Path { color, .. } => color,
        };
        if is_near_black(*color) {
            *color = Color::new(rgba.r, rgba.g, rgba.b, color.a * rgba.a);
        }
    }
    out
}

/// Rasterize (or fetch) the formula image at `font_size` logical px/em and
/// the given already-bucketed DPR. Padding 0 + transparent background gives
/// the tight box the baseline mapping assumes. Misses are never cached.
fn raster_image(
    caches: &MathCaches,
    rendered: &RenderedMath,
    font_size: f32,
    fg: Hsla,
    dpr: f32,
) -> Option<Arc<RenderImage>> {
    let key = raster_key(rendered, font_size, fg, dpr);
    if let Some(hit) = caches.raster.get(&key) {
        return Some(hit);
    }
    let list = recolored(&rendered.display_list, fg);
    let options = ratex_render::RenderOptions {
        font_size,
        padding: 0.0,
        background_color: Color::new(0.0, 0.0, 0.0, 0.0),
        font_dir: String::new(),
        device_pixel_ratio: dpr,
    };
    let png = ratex_render::render_to_png(&list, &options).ok()?;
    let mut rgba = image::load_from_memory(&png).ok()?.into_rgba8();
    // GPUI `RenderImage` frames are BGRA; the `image` crate decodes RGBA.
    // (Same RGB↔BGR swap as gpui-pre's internal static-image decoder.)
    for pixel in rgba.chunks_exact_mut(4) {
        pixel.swap(0, 2);
    }
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    caches.raster.insert(key, image.clone());
    Some(image)
}

/// Logical (pre-DPR) geometry per the spike baseline mapping:
/// `ceil(em × fs × dpr) / dpr` for both axes, `baseline = height_em × fs`.
/// Returns `None` for any non-finite/zero dimension or a baseline outside
/// `[0, logical_h]` — callers fall back to plain text rather than emitting
/// an invalid baseline gpui-base would silently drop to a text fallback.
fn logical_geometry(rendered: &RenderedMath, font_size: f32, dpr: f32) -> Option<(f32, f32, f32)> {
    let metrics = rendered.metrics();
    if !font_size.is_finite() || font_size <= 0.0 || !dpr.is_finite() || dpr <= 0.0 {
        return None;
    }
    let (w, h, total) = (
        metrics.width_em,
        metrics.height_em,
        metrics.total_height_em(),
    );
    if !w.is_finite() || !h.is_finite() || !total.is_finite() || w <= 0.0 || total <= 0.0 || h < 0.0
    {
        return None;
    }
    let fs = f64::from(font_size);
    let dpr = f64::from(dpr);
    let logical_w = ((w * fs * dpr).ceil() / dpr) as f32;
    let logical_h = ((total * fs * dpr).ceil() / dpr) as f32;
    let baseline = (h * fs) as f32;
    if !logical_w.is_finite()
        || !logical_h.is_finite()
        || !baseline.is_finite()
        || logical_w <= 0.0
        || logical_h <= 0.0
        || baseline < 0.0
        || baseline > logical_h
    {
        return None;
    }
    Some((logical_w, logical_h, baseline))
}

/// Inline (`$…$`) math plugin. Claims `Node::InlineMath`; renders as a
/// baseline-aligned `InlineElement` (atomic wrap — never shrinks, per
/// gpui-base's MaxContent measurement).
#[derive(Clone)]
pub struct InlineMathPlugin {
    snapshot: Arc<MathThemeSnapshot>,
    caches: Arc<MathCaches>,
}

impl MarkdownPlugin for InlineMathPlugin {
    fn name(&self) -> &str {
        INLINE_MATH_NAME
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        _cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::InlineMath(math) = node else {
            return None;
        };
        let rendered = claim(&math.value, DisplayMode::Inline, &self.caches)?;
        // Copy/selection source keeps the `$tex$` delimiters (oracle
        // `data-tex` parity; gpui-base uses node text for copy).
        let source = format!("${}$", math.value);
        Some(
            MarkdownNode::new(INLINE_MATH_NAME, rendered)
                .text(source.clone())
                .markdown(source),
        )
    }

    fn render_inline(
        &self,
        node: &MarkdownNode,
        context: &InlineRenderContext,
        window: &mut Window,
        _cx: &mut App,
    ) -> Option<InlineElement> {
        let rendered = node.data::<Arc<RenderedMath>>()?;
        let ctx_size = f32::from(context.font_size());
        let font_size = if ctx_size.is_finite() && ctx_size > 0.0 {
            ctx_size
        } else {
            self.snapshot.prose_size
        };
        let fg = context.text_style().color;
        let dpr = dpr_bucket(window.scale_factor());
        let (logical_w, logical_h, baseline) = logical_geometry(rendered, font_size, dpr)?;
        let image = raster_image(&self.caches, rendered, font_size, fg, dpr)?;
        Some(
            InlineElement::new(img(image).w(px(logical_w)).h(px(logical_h)))
                .with_baseline(px(baseline)),
        )
    }
}

/// Natural-width decision for one block formula: the scroll content is
/// ALWAYS laid out at the formula's natural logical width — width overflow
/// scrolls, it never shrinks the raster (oracle `overflow-x:auto` on
/// `.katex-display`, `md-blocks.tsx:427`). `scrolls` is true when the
/// natural width exceeds the measured container width; an unmeasured or
/// invalid available width (first frame, before the measuring canvas has
/// painted) assumes scrollable — the safe default that can only over-offer
/// scrolling, never clip or shrink.
#[derive(Debug, Clone, Copy, PartialEq)]
struct BlockMathWidth {
    content_w: f32,
    scrolls: bool,
}

fn block_math_width(logical_w: f32, avail_w: Option<f32>) -> BlockMathWidth {
    let content_w = if logical_w.is_finite() && logical_w > 0.0 {
        logical_w
    } else {
        0.0
    };
    let scrolls = match avail_w {
        Some(avail) if avail.is_finite() && avail > 0.0 => content_w > avail,
        _ => true,
    };
    BlockMathWidth { content_w, scrolls }
}

/// TeX of a sole-child `$$…$$` paragraph, for display promotion in
/// `BlockMathPlugin::parse`: markdown-rs parses a SINGLE-LINE `$$…$$`
/// fence as `Paragraph > InlineMath`, not flow `Node::Math` (verified
/// against the `markdown` crate with gpui-base's own parse options,
/// 10 Dec 2026 — only the multi-line fence reaches `Node::Math`). Left
/// inline, gpui-base's inline flow fits the formula to the line width
/// (the VIS2 wide-formula shrink, `lh-vis2/shots/wide2-t14.png`); the
/// oracle (remark-math) treats single-line `$$…$$` as display math.
/// So a paragraph whose ONLY child is an `InlineMath` whose source
/// slice opens with `$$` is promoted to the block plugin and laid out
/// in display mode. Mixed paragraphs and true `$…$` inline math are
/// untouched (the inline plugin still owns them). `node_source` maps
/// an mdast node to its document slice (`MarkdownParseContext::
/// node_source` in production; a stub in tests).
fn sole_display_math_tex<'x, 's>(
    node: &'x markdown_ast::Node,
    node_source: impl Fn(&markdown_ast::Node) -> Option<&'s str>,
) -> Option<&'x str> {
    let markdown_ast::Node::Paragraph(paragraph) = node else {
        return None;
    };
    let [only] = paragraph.children.as_slice() else {
        return None;
    };
    let markdown_ast::Node::InlineMath(math) = only else {
        return None;
    };
    if !node_source(only)?.starts_with("$$") {
        return None;
    }
    Some(math.value.as_str())
}

/// Block (`$$…$$`) math plugin. Claims `Node::Math`; renders display-style
/// at natural size in an `overflow_x_scroll` row so wide formulas scroll
/// horizontally (oracle `overflow-x:auto`, `md-blocks.tsx:427`) instead of
/// shrinking to fit the column. The container carries a stable per-node id
/// (document source range) so GPUI retains its scroll offset across frames.
///
/// Layout mechanism (MATHWIDE — discharges D122's behavior half): the
/// raster sits in an inner wrapper `div` held at the natural logical width
/// (`w` + `min_w` + `flex_shrink_0`), not as a bare flex item of the
/// scroller. The previous shape — `img(...).w(px(logical_w)).flex_shrink_0()`
/// directly in the scroller — still shrank: the VIS2 capture (10 Dec 2026,
/// `lh-vis2/shots/wide2-t14.png`) showed the ultra-wide formula at ~60%
/// glyph height fitting the column, because the img's laid-out bounds were
/// squeezed to the scroll viewport and GPUI's default `ObjectFit::Contain`
/// paint (gpui-pre `img.rs`) scaled the glyphs into those bounds. A `div`
/// wrapper with definite + minimum width + shrink-0 is the proven h-scroll
/// content shape (gpui-component's scrollable tests size overflowing items
/// exactly this way), and the img paints with `ObjectFit::Fill` so the
/// raster fills the wrapper bounds exactly instead of being re-fitted.
/// Container width comes from a measuring canvas (stage.rs/home.rs idiom:
/// prepaint records bounds, change-only deferred notify, converges in one
/// extra frame) feeding `block_math_width`; first frame is unmeasured →
/// natural width in a scroll row, refinements only toggle scrollability.
///
/// Routing (MATHWIDE evidence, 10 Dec 2026): markdown-rs parses a
/// single-line `$$…$$` fence as `Paragraph > InlineMath`, NOT flow
/// `Node::Math` (only the multi-line fence reaches this plugin's `Math`
/// arm — verified with the `markdown` crate under gpui-base's parse
/// options, and by instrumented captures showing the VIS2 seed painting
/// through the inline route, never this one). Left inline, gpui-base's
/// inline flow fits the object to the line width — the actual shrink in
/// the VIS2 capture. `parse` therefore also promotes a sole-child `$$`
/// paragraph to this display claim (`sole_display_math_tex`), matching
/// oracle remark-math; true inline `$…$` and mixed paragraphs keep the
/// inline route untouched. Verified by VIS re-capture: wide formula at
/// natural glyph size with the tail beyond the column, scrollable (see
/// batch MATHWIDE report).
#[derive(Clone)]
pub struct BlockMathPlugin {
    snapshot: Arc<MathThemeSnapshot>,
    caches: Arc<MathCaches>,
}

impl MarkdownPlugin for BlockMathPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        BLOCK_MATH_NAME
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        // Multi-line `$$` fences arrive as flow `Node::Math`; single-line
        // `$$…$$` arrives as a sole-child paragraph (see
        // `sole_display_math_tex`) and is promoted to the same display
        // claim, restoring oracle remark-math parity for both shapes.
        let tex: &str = match node {
            markdown_ast::Node::Math(math) => &math.value,
            other => sole_display_math_tex(other, |n| cx.node_source(n))?,
        };
        let rendered = claim(tex, DisplayMode::Display, &self.caches)?;
        let source = format!("$${}$$", tex);
        Some(
            MarkdownNode::new(BLOCK_MATH_NAME, rendered)
                .text(source.clone())
                .markdown(source),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let rendered = node.data::<Arc<RenderedMath>>();
        let element_id = match (node.source_range(), rendered.as_ref()) {
            (Some(range), _) => format!("{BLOCK_MATH_NAME}-{}-{}", range.start, range.end),
            (None, Some(rendered)) => {
                format!("{BLOCK_MATH_NAME}-{:x}", tex_hash(&rendered.tex))
            }
            (None, None) => BLOCK_MATH_NAME.to_string(),
        };
        let rastered = rendered.and_then(|rendered| {
            let font_size = self.snapshot.prose_size;
            let dpr = dpr_bucket(window.scale_factor());
            let (logical_w, logical_h, _baseline) = logical_geometry(&rendered, font_size, dpr)?;
            let image = raster_image(&self.caches, &rendered, font_size, self.snapshot.fg, dpr)?;
            Some((image, logical_w, logical_h))
        });
        let width_key = element_id.clone();
        let mut container = div()
            .id(ElementId::Name(element_id.into()))
            .relative()
            .w_full();
        match rastered {
            Some((image, logical_w, logical_h)) => {
                let decision = block_math_width(logical_w, self.caches.block_width(&width_key));
                if decision.scrolls {
                    container = container.overflow_x_scroll();
                }
                // Measuring canvas over the container (stage.rs/home.rs
                // idiom): absolute inset-0, paints nothing, records the
                // container width into the shared slot and defers exactly
                // one notify per change to `on_next_frame`, so the width
                // decision above converges one frame after first paint
                // and never loops. The plugin has no view Context, so the
                // notify targets the current view's entity id.
                let measure_key = width_key.clone();
                let measure_caches = self.caches.clone();
                let measure_el = div()
                    .absolute()
                    .left(px(0.0))
                    .top(px(0.0))
                    .right(px(0.0))
                    .bottom(px(0.0))
                    .child(
                        canvas(
                            move |bounds, window, _cx| {
                                if measure_caches
                                    .record_block_width(&measure_key, f32::from(bounds.size.width))
                                {
                                    let view = window.current_view();
                                    window.on_next_frame(move |_, cx| cx.notify(view));
                                }
                            },
                            |_, _, _, _| {},
                        )
                        .w_full()
                        .h_full(),
                    );
                container
                    .child(
                        // Natural-width wrapper (see type docs): definite +
                        // minimum width and shrink-0 pin the content at
                        // `content_w` inside the scroll viewport; a bare
                        // img flex item was squeezed to the viewport.
                        div()
                            .w(px(decision.content_w))
                            .min_w(px(decision.content_w))
                            .h(px(logical_h))
                            .flex_shrink_0()
                            .child(
                                img(image)
                                    .w(px(decision.content_w))
                                    .h(px(logical_h))
                                    .flex_shrink_0()
                                    .object_fit(ObjectFit::Fill),
                            ),
                    )
                    .child(measure_el)
                    .into_any_element()
            }
            None => container
                .child(node.as_text().to_string())
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would pull the `gpui_kit::*` glob
    // (incl. GPUI's `#[test]` macro) into scope and shadow the std test macro.
    use super::{
        block_math_width, claim, dpr_bucket, logical_geometry, raster_key, recolored,
        sole_display_math_tex, tex_hash, BlockMathWidth, MathCaches, RasterCache,
    };
    use gpui_kit::component::text::markdown_ast;
    use gpui_kit::{Hsla, Rgba};
    use lh_ui_math::{DisplayList, DisplayMode, MathCache, RenderOutcome, RenderedMath};
    use ratex_types::{Color, DisplayItem};

    fn rendered(tex: &str, mode: DisplayMode) -> RenderedMath {
        match lh_ui_math::render(tex, mode) {
            RenderOutcome::Rendered(r) => r,
            RenderOutcome::Literal(_) => panic!("test tex must render: {tex}"),
        }
    }

    #[test]
    fn dpr_bucket_quantizes_and_guards() {
        assert_eq!(dpr_bucket(1.0), 1.0);
        assert_eq!(dpr_bucket(2.0), 2.0);
        assert_eq!(dpr_bucket(1.25), 1.25);
        assert_eq!(dpr_bucket(1.33), 1.25);
        assert_eq!(dpr_bucket(1.5), 1.5);
        assert_eq!(dpr_bucket(0.0), 1.0);
        assert_eq!(dpr_bucket(-1.0), 1.0);
        assert_eq!(dpr_bucket(f32::NAN), 1.0);
        assert_eq!(dpr_bucket(f32::INFINITY), 1.0);
    }

    #[test]
    fn tex_hash_is_stable_and_distinct() {
        assert_eq!(tex_hash("x"), tex_hash("x"));
        assert_ne!(tex_hash("x"), tex_hash("y"));
        assert_ne!(tex_hash("\\frac{a}{b}"), tex_hash("\\frac{a}{c}"));
    }

    #[test]
    fn logical_geometry_matches_spike_numbers() {
        // parity: spec/spikes/math-gpui.md §Numbers — inline \frac{a}{b}
        // at 16px: 9.8×11.1×5.5 logical, baseline = height 11.1.
        let frac = rendered("\\frac{a}{b}", DisplayMode::Inline);
        let (w, h, baseline) = logical_geometry(&frac, 16.0, 1.0).expect("valid geometry");
        assert_eq!(w, 10.0); // ceil(0.610×16)
        assert_eq!(h, 17.0); // ceil(1.040×16)
        assert!((baseline - frac.height_em() as f32 * 16.0).abs() < 1e-4);
        assert!(baseline <= h);
    }

    #[test]
    fn logical_geometry_rejects_invalid_dims() {
        let frac = rendered("\\frac{a}{b}", DisplayMode::Inline);
        assert!(logical_geometry(&frac, f32::NAN, 1.0).is_none());
        assert!(logical_geometry(&frac, 0.0, 1.0).is_none());
        assert!(logical_geometry(&frac, 16.0, 0.0).is_none());
        assert!(logical_geometry(&frac, 16.0, f32::INFINITY).is_none());
        // Negative depth ⇒ baseline above the box: must fall back, not emit.
        let mut bogus = frac.clone();
        bogus.display_list.depth = -bogus.display_list.height * 0.5;
        assert!(logical_geometry(&bogus, 16.0, 1.0).is_none());
        // Zero-width box.
        let mut empty = frac.clone();
        empty.display_list.width = 0.0;
        assert!(logical_geometry(&empty, 16.0, 1.0).is_none());
    }

    #[test]
    fn recolor_maps_near_black_and_preserves_author_colors() {
        // parity: spec/spikes/math-gpui.md §Route B — near-black → theme fg,
        // \textcolor{red} survives (the ratex-gpui grayscale bug avoided).
        let red = Color::rgb(1.0, 0.0, 0.0);
        let list = DisplayList {
            items: vec![
                DisplayItem::GlyphPath {
                    x: 0.0,
                    y: 0.0,
                    scale: 1.0,
                    font: "f".into(),
                    char_code: 65,
                    color: Color::BLACK,
                },
                DisplayItem::GlyphPath {
                    x: 0.0,
                    y: 0.0,
                    scale: 1.0,
                    font: "f".into(),
                    char_code: 66,
                    color: red,
                },
                DisplayItem::Line {
                    x: 0.0,
                    y: 0.0,
                    width: 1.0,
                    thickness: 0.04,
                    color: Color::new(0.01, 0.01, 0.01, 1.0),
                    dashed: false,
                },
            ],
            width: 1.0,
            height: 1.0,
            depth: 0.0,
        };
        let fg: Hsla = Rgba {
            r: 0.9,
            g: 0.85,
            b: 0.8,
            a: 1.0,
        }
        .into();
        let out = recolored(&list, fg);
        let colors: Vec<Color> = out
            .items
            .iter()
            .map(|item| match item {
                DisplayItem::GlyphPath { color, .. }
                | DisplayItem::Line { color, .. }
                | DisplayItem::Rect { color, .. }
                | DisplayItem::Path { color, .. } => *color,
            })
            .collect();
        // Default black glyph → theme fg (quantized through Hsla→Rgba is
        // exact for these round-trip values within float noise).
        assert!((colors[0].r - 0.9).abs() < 0.01 && (colors[0].g - 0.85).abs() < 0.01);
        // Author red untouched.
        assert_eq!(colors[1], red);
        // Near-black line (fraction bar) also mapped.
        assert!((colors[2].r - 0.9).abs() < 0.01);
    }

    #[test]
    fn raster_key_distinguishes_size_color_and_mode() {
        let inline = rendered("x", DisplayMode::Inline);
        let display = rendered("x", DisplayMode::Display);
        let fg: Hsla = Rgba {
            r: 0.1,
            g: 0.1,
            b: 0.1,
            a: 1.0,
        }
        .into();
        let other_fg: Hsla = Rgba {
            r: 0.9,
            g: 0.9,
            b: 0.9,
            a: 1.0,
        }
        .into();
        let base = raster_key(&inline, 16.0, fg, 1.0);
        assert_eq!(base, raster_key(&inline, 16.0, fg, 1.0));
        assert_ne!(base, raster_key(&inline, 24.0, fg, 1.0));
        assert_ne!(base, raster_key(&inline, 16.0, other_fg, 1.0));
        assert_ne!(base, raster_key(&inline, 16.0, fg, 2.0));
        assert_ne!(base, raster_key(&display, 16.0, fg, 1.0));
    }

    #[test]
    fn claim_returns_none_for_literal_tex() {
        // parity: spec/spikes/math.md — \includegraphics parse-rejects →
        // Literal → unclaimed node → gpui-base literal fallback.
        let caches = MathCaches {
            math: MathCache::new(8),
            raster: RasterCache::new(8),
            block_widths: std::sync::Mutex::new(std::collections::HashMap::new()),
        };
        assert!(claim("\\includegraphics{x.png}", DisplayMode::Inline, &caches).is_none());
        assert!(claim("x+1", DisplayMode::Inline, &caches).is_some());
    }

    #[test]
    fn block_math_width_never_shrinks_below_natural() {
        // parity: VIS2 capture 10 Dec 2026 (lh-vis2/shots/wide2-t14.png) —
        // the ultra-wide block shrank to ~60% glyph height to fit the
        // column; the fix lays content out at natural width and scrolls.
        // Oracle: learnharness md-blocks.tsx:427 — `.katex-display` in an
        // overflow-x:auto region at natural size.
        // Wider than the column: natural width kept, scroll on.
        assert_eq!(
            block_math_width(2000.0, Some(1200.0)),
            BlockMathWidth {
                content_w: 2000.0,
                scrolls: true
            }
        );
        // Fits: natural width kept, no scroll needed.
        assert_eq!(
            block_math_width(300.0, Some(1200.0)),
            BlockMathWidth {
                content_w: 300.0,
                scrolls: false
            }
        );
        // Exact fit: no scroll.
        assert!(!block_math_width(1200.0, Some(1200.0)).scrolls);
        // Unmeasured first frame (measuring canvas has not painted):
        // natural width, scroll assumed on — never shrink or clip.
        assert_eq!(
            block_math_width(2000.0, None),
            BlockMathWidth {
                content_w: 2000.0,
                scrolls: true
            }
        );
        // Invalid available widths are treated as unmeasured.
        assert!(block_math_width(2000.0, Some(f32::NAN)).scrolls);
        assert!(block_math_width(2000.0, Some(0.0)).scrolls);
        assert!(block_math_width(2000.0, Some(-5.0)).scrolls);
        // Invalid natural widths are guarded to zero (callers already
        // reject these via `logical_geometry`; the decision stays total).
        assert_eq!(block_math_width(f32::NAN, Some(100.0)).content_w, 0.0);
        assert_eq!(block_math_width(0.0, Some(100.0)).content_w, 0.0);
        assert_eq!(block_math_width(-1.0, Some(100.0)).content_w, 0.0);
    }

    #[test]
    fn block_width_slot_records_changes_only() {
        // parity: stage.rs `StageBounds::record` convergence idiom — the
        // measuring canvas notifies exclusively on change, so a stable
        // container width settles after one extra frame.
        let caches = MathCaches {
            math: MathCache::new(8),
            raster: RasterCache::new(8),
            block_widths: std::sync::Mutex::new(std::collections::HashMap::new()),
        };
        assert_eq!(caches.block_width("n1"), None);
        assert!(caches.record_block_width("n1", 1200.0));
        assert_eq!(caches.block_width("n1"), Some(1200.0));
        // Same width again: no change, no notify storm.
        assert!(!caches.record_block_width("n1", 1200.0));
        // Resize: change recorded.
        assert!(caches.record_block_width("n1", 900.0));
        assert_eq!(caches.block_width("n1"), Some(900.0));
        // Invalid reads never overwrite a good value.
        assert!(!caches.record_block_width("n1", 0.0));
        assert!(!caches.record_block_width("n1", f32::NAN));
        assert_eq!(caches.block_width("n1"), Some(900.0));
        // Keys are per-node.
        assert_eq!(caches.block_width("n2"), None);
        assert!(caches.record_block_width("n2", 900.0));
    }

    #[test]
    fn sole_display_math_promotes_only_single_line_display_fences() {
        // parity: markdown-rs (gpui-base parse options, verified 10 Dec
        // 2026) parses single-line `$$…$$` as Paragraph > InlineMath and
        // multi-line fences as flow Node::Math; remark-math treats both
        // as display. Only the sole-child `$$`-sourced paragraph promotes.
        fn inline_math(value: &str) -> markdown_ast::Node {
            markdown_ast::Node::InlineMath(markdown_ast::InlineMath {
                value: value.into(),
                position: None,
            })
        }
        fn paragraph(children: Vec<markdown_ast::Node>) -> markdown_ast::Node {
            markdown_ast::Node::Paragraph(markdown_ast::Paragraph {
                children,
                position: None,
            })
        }
        let display = paragraph(vec![inline_math("x^2")]);
        assert_eq!(
            sole_display_math_tex(&display, |_| Some("$$x^2$$")),
            Some("x^2")
        );
        // True inline math ($…$) stays inline.
        let inline = paragraph(vec![inline_math("x^2")]);
        assert_eq!(sole_display_math_tex(&inline, |_| Some("$x^2$")), None);
        // No source slice (positionless node): no promotion.
        assert_eq!(sole_display_math_tex(&display, |_| None), None);
        // Mixed paragraph (math + prose): no promotion.
        let mixed = paragraph(vec![
            inline_math("x^2"),
            markdown_ast::Node::Text(markdown_ast::Text {
                value: " and more".into(),
                position: None,
            }),
        ]);
        assert_eq!(sole_display_math_tex(&mixed, |_| Some("$$x^2$$")), None);
        // Sole non-math child, empty paragraph, and non-paragraph roots.
        let text_only = paragraph(vec![markdown_ast::Node::Text(markdown_ast::Text {
            value: "$$x^2$$".into(),
            position: None,
        })]);
        assert_eq!(sole_display_math_tex(&text_only, |_| Some("$$x^2$$")), None);
        assert_eq!(
            sole_display_math_tex(&paragraph(vec![]), |_| Some("$$x^2$$")),
            None
        );
        let flow = markdown_ast::Node::Math(markdown_ast::Math {
            value: "x^2".into(),
            meta: None,
            position: None,
        });
        assert_eq!(sole_display_math_tex(&flow, |_| Some("$$x^2$$")), None);
    }
}
