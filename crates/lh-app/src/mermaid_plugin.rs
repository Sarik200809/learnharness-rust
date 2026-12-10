//! Hand-rolled GPUI mermaid `MarkdownPlugin` over `lh-ui-mermaid`
//! (Batch C4 step 2, route A primary + route C fallback —
//! `spec/spikes/mermaid-gpui.md` §8 ranking).
//!
//! Claim hook (verified in gpui-base 0.12.0 registry sources, not invented):
//! block plugins see every mdast node *before* the built-in match —
//! `format/markdown.rs:1384` calls `markdown_extensions.parse_block(&value, …)`
//! at the top of `ast_to_node`, ahead of the `Node::Code` arm at `:1443`.
//! So a block `MarkdownPlugin` claims fenced code by language: `parse`
//! matches `markdown_ast::Node::Code` with `lang == Some("mermaid")`
//! (exact, oracle `BUILTIN_MERMAID_LANGUAGE` parity,
//! `learnharness/components/md-blocks.tsx:243`), and returning `None` for
//! any other node leaves the built-in `CodeBlock` rendering untouched.
//! A mermaid fence is *always* claimed — errors and incomplete fences
//! become cards/skeletons (oracle `MermaidInline`,
//! `md-blocks.tsx:145-214`), never a raw code block.
//!
//! Routes:
//! - **A (primary):** `RenderedDiagram.draw_list_typed` is walked into a
//!   replay plan once at parse time; a `canvas` element builds real gpui
//!   `Path`s (`PathBuilder` 1:1 per spike §1) and shapes text with
//!   `TextSystem::shape_line` in prepaint (probe construction patterns from
//!   `/tmp/opencode/mermaid-gpui/probe/src/main.rs`, spike §2). Markers and
//!   surface-contrast overlays arrive pre-baked by the wrapper
//!   (`with_expand_markers(true)`, wrapper spike §9.2), so no marker placer
//!   lives here; any residual `startMarker`/`endMarker` indices are ignored.
//! - **C (fallback):** `RenderRoute::OutlinedSvg` (mindmap/block/sankey)
//!   rasterizes `outlined_svg` via resvg/usvg 0.49 to a transparent pixmap
//!   wrapped as `RenderImage` in the math-plugin cache shape (spike §6).
//!   Raster failure degrades to the error card.
//!
//! Fallback/error contract (oracle parity):
//! - `RenderOutcome::Error` → the `MermaidError` card
//!   (`components/mermaid-error.tsx:13-49`): title, message, source block.
//!   Retry (D105, discharged): construction sites inject a retry callback
//!   plus the view's per-source attempt counts (StageOpenCallback pattern,
//!   `stage.rs:453-458`); clicking Retry bumps the attempt for the diagram's
//!   source hash in app_view, and the plugin re-attempts the render bypassing
//!   the wrapper's outcome cache (fresh `lh_ui_mermaid::render`), at parse
//!   time for fresh mounts and at render time for already-parsed error nodes
//!   (gpui-base only re-parses on parser-revisionchange, `state.rs:411-428`).
//!   Oracle law: the attempt state bump re-runs the render memo
//!   (`md-blocks.tsx:149,155-158,176`). Without an injected callback the card
//!   keeps the inert interim shape (disabled Retry pill, source expanded —
//!   the oracle `displayOnly` branch, `mermaid-error.tsx:33-47`). With the
//!   callback the source starts collapsed behind "Show diagram source"
//!   (oracle `<details>`, `mermaid-error.tsx:37-44`) and the label toggles
//!   it via an injected disclosure callback keyed by the same source hash.
//! - Unclosed fence at parse time (streaming) or the wrapper's
//!   `IncompleteFence` gate → skeleton ring (oracle streaming shape,
//!   `md-blocks.tsx:168-174`: centered spinner, `aria-busy`). The ring is
//!   static here (no animation clock in plugin render).
//!
//! Documented replay limitations (spike §5, deviation D102):
//! - Clips have no GPUI primitive: `windowedPath` windows/cutouts, group
//!   `effects.clip`, path `clips`, and `edgeLayers` are painted unclipped.
//!   Math groups are pixel-identical (glyphs inside the clip bbox);
//!   ER cutouts may show shafts painting through.
//! - Group affine transforms apply per-point to paths; text applies the
//!   transform to the anchor point only (rotation of glyphs is skipped,
//!   the text itself is never dropped).
//! - Text extents are re-shaped by GPUI (prose-first font, spike §3), so
//!   widths can drift from merman's measurer inside fixed node boxes.

use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Mutex, OnceLock};

use gpui_kit::component::text::{markdown_ast, MarkdownNode, MarkdownParseContext, MarkdownPlugin};
use gpui_kit::component::{h_flex, v_flex};
use gpui_kit::*;
use lh_ui_mermaid::draw_list::{
    DrawColor, DrawFontFamily, DrawFontStyle, DrawItem, DrawLineCap, DrawLineJoin, DrawList,
    DrawPaint, DrawPath, DrawPathCommand, DrawTextAnchor, DrawTextBaseline, DrawTextStyle,
};
use lh_ui_mermaid::{
    render as render_uncached, MermaidCache, MermaidError, MermaidTheme, RenderContext,
    RenderOutcome, RenderRoute, RenderedDiagram,
};

use crate::stage::{StageOpenCallback, StageOpenRequest};
use crate::theme::{LhTheme, RADIUS_MD};

const MERMAID_NAME: &str = "lh-mermaid";

/// Capacity of the process-wide outlined-raster LRU (transparent pixmaps;
/// entries are the largest at diagram size × DPR, a few MB worst-case).
const RASTER_CAPACITY: usize = 64;

/// Largest raster dimension (px) admitted for the outlined route; anything
/// beyond degrades to the error card instead of allocating unboundedly.
const MAX_RASTER_DIM_PX: u32 = 16384;

/// Injection channel from the error card to the view (D105): plugin
/// `render` receives only `&mut App`, so app_view builds this from its
/// `WeakEntity` (StageOpenCallback pattern, `stage.rs:453-458`) and the
/// card's Retry button invokes it with the diagram's source hash
/// ([`source_hash`]). The view bumps its per-hash attempt count and
/// notifies; the next frame's plugin instance carries the new count.
/// parity: oracle `retry={() => setAttempt((a) => a + 1)}`
/// (`md-blocks.tsx:176`, `session-overlay.tsx:279`).
pub type MermaidRetryCallback = Arc<dyn Fn(u64, &mut App) + Send + Sync>;

/// Same injection channel for the error card's source disclosure
/// (oracle `<details>` summary, `mermaid-error.tsx:37-44`): invoked with
/// the diagram's source hash; the view toggles the hash in its
/// expanded-sources set and notifies.
pub type MermaidSourceToggleCallback = Arc<dyn Fn(u64, &mut App) + Send + Sync>;

/// Shared D105 state behind one slot: per-source-hash Retry attempt
/// counts plus expanded-source disclosures. The slot is an
/// `Arc<Mutex<…>>` registered once as a gpui [`Global`]
/// ([`MermaidRetryGlobal`]) by app construction and cloned into every
/// plugin snapshot/callback — plugin construction happens *during* the
/// view's render, when reading the view entity panics ("cannot read …
/// while it is already being updated"); globals are `App`-level data
/// and stay readable then (LhTheme precedent, `theme.rs:75-81`).
/// Poison-tolerant mutex like the plugin caches.
#[derive(Debug, Default)]
pub struct MermaidRetryState {
    pub attempts: HashMap<u64, u32>,
    pub expanded: HashSet<u64>,
}

/// The one process-wide retry slot (see [`MermaidRetryState`]).
pub type MermaidRetrySlot = Arc<Mutex<MermaidRetryState>>;

/// Fresh empty retry slot (app construction).
pub fn new_retry_slot() -> MermaidRetrySlot {
    Arc::new(Mutex::new(MermaidRetryState::default()))
}

/// gpui Global holding the process-wide [`MermaidRetrySlot`]. Installed
/// exactly once from `LearnHarnessApp::new` (never during render);
/// construction sites read it via [`MermaidRetryGlobal::slot`].
#[derive(Debug, Clone)]
pub struct MermaidRetryGlobal(pub MermaidRetrySlot);

impl Global for MermaidRetryGlobal {}

impl MermaidRetryGlobal {
    /// The registered slot, if app construction has installed it.
    pub fn slot(cx: &App) -> Option<MermaidRetrySlot> {
        cx.try_global::<Self>().map(|global| global.0.clone())
    }

    /// Register `slot` unless one is already installed (first app wins;
    /// later constructions share the registered slot so snapshots and
    /// bumps can never diverge).
    pub fn install(cx: &mut App, slot: MermaidRetrySlot) {
        if cx.try_global::<Self>().is_none() {
            cx.set_global(Self(slot));
        }
    }
}

fn retry_slot_lock(slot: &MermaidRetrySlot) -> std::sync::MutexGuard<'_, MermaidRetryState> {
    slot.lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// One Retry bump on the slot (oracle `setAttempt((a) => a + 1)`).
pub fn bump_retry_attempt(slot: &MermaidRetrySlot, hash: u64) {
    let mut state = retry_slot_lock(slot);
    *state.attempts.entry(hash).or_insert(0) += 1;
}

/// Flip one source's disclosure state on the slot.
pub fn toggle_retry_expanded(slot: &MermaidRetrySlot, hash: u64) {
    let mut state = retry_slot_lock(slot);
    if !state.expanded.remove(&hash) {
        state.expanded.insert(hash);
    }
}

/// Clone of the slot's attempt counts (plugin construction snapshot).
pub fn retry_attempts_snapshot(slot: &MermaidRetrySlot) -> HashMap<u64, u32> {
    retry_slot_lock(slot).attempts.clone()
}

/// Clone of the slot's expanded-source hashes (plugin snapshot).
pub fn retry_expanded_snapshot(slot: &MermaidRetrySlot) -> HashSet<u64> {
    retry_slot_lock(slot).expanded.clone()
}

/// Immutable theme snapshot feeding the plugin: prose font/size for holder
/// scaling and text shaping, the `lh-ui-mermaid` pele token snapshot for
/// the render seam, and card colors. Mirrors `MathThemeSnapshot`
/// (`math_plugin.rs`): a theme change builds a new snapshot `Arc`; caches
/// are keyed on the resulting values.
#[derive(Debug, Clone)]
pub struct MermaidThemeSnapshot {
    pub prose_size: f32,
    pub prose_font: SharedString,
    pub mono_font: SharedString,
    /// House `--pele-*` tokens for `lh-ui-mermaid::render`
    /// (`learnharness/app/globals.css:104-114`).
    pub mermaid_theme: MermaidTheme,
    pub fg: Hsla,
    pub muted: Hsla,
    pub border: Hsla,
    pub surface: Hsla,
    pub error: Hsla,
}

/// Shared caches behind every plugin instance. Process-wide on purpose:
/// plugins are rebuilt per `TextView` per frame, so per-instance caches
/// would never hit (math-plugin precedent, `math_plugin.rs:64-84`).
struct MermaidCaches {
    /// `lh-ui-mermaid` outcomes (wrapper LRU, keyed on prepared source +
    /// theme key).
    mermaid: MermaidCache,
    /// Outlined-route pixmaps keyed on SVG + theme + pixel/DPR bucket.
    raster: RasterCache,
    /// Fresh retry outcomes keyed on `(source, attempt)` (D105): the
    /// wrapper cache stores deterministic failures, so a Retry must
    /// bypass it (`render_uncached`) exactly once per (source, attempt)
    /// and memoize here so later frames reuse the re-attempt instead of
    /// re-rendering per frame. Keyed on the full source string (not the
    /// hash) so a hash collision can never alias two diagrams' retries.
    /// Poison-tolerant like the other caches. Unbounded by design: one
    /// entry per user Retry click on an error card.
    retry_results: Mutex<HashMap<(String, u32), Arc<MermaidNodeData>>>,
}

fn shared_caches() -> Arc<MermaidCaches> {
    static CACHES: OnceLock<Arc<MermaidCaches>> = OnceLock::new();
    CACHES
        .get_or_init(|| {
            Arc::new(MermaidCaches {
                mermaid: MermaidCache::with_default_capacity(),
                raster: RasterCache::new(RASTER_CAPACITY),
                retry_results: Mutex::new(HashMap::new()),
            })
        })
        .clone()
}

/// Build the mermaid plugin sharing one snapshot and the process-wide caches.
pub fn mermaid_plugin(snapshot: Arc<MermaidThemeSnapshot>) -> MermaidPlugin {
    MermaidPlugin {
        snapshot,
        caches: shared_caches(),
        stage_open: None,
        retry: None,
        retry_attempts: HashMap::new(),
        source_toggle: None,
        expanded_sources: HashSet::new(),
    }
}

/// Build the plugin from the active [`LhTheme`] (`--pele-*` token mapping in
/// [`snapshot_from_theme`]).
pub fn mermaid_plugin_for_theme(theme: &LhTheme) -> MermaidPlugin {
    mermaid_plugin(Arc::new(snapshot_from_theme(theme)))
}

fn snapshot_from_theme(theme: &LhTheme) -> MermaidThemeSnapshot {
    MermaidThemeSnapshot {
        prose_size: finite_or(theme.prose_size, 16.0),
        prose_font: theme.prose_font.clone(),
        mono_font: theme.mono_font.clone(),
        // parity: learnharness/app/globals.css:104-114 — --pele-bg/-fg/
        // -muted/-line/-surface/-surface-alt/-border/-accent/-font/-mono.
        mermaid_theme: MermaidTheme {
            bg: hsla_to_hex(theme.background),
            fg: hsla_to_hex(theme.text),
            muted: hsla_to_hex(theme.text_muted),
            line: hsla_to_hex(theme.lh_line_strong),
            surface: hsla_to_hex(theme.surface),
            surface_alt: hsla_to_hex(theme.hover_surface),
            border: hsla_to_hex(theme.border),
            accent: hsla_to_hex(theme.lh_accent),
            font: theme.prose_font.to_string(),
            font_mono: theme.mono_font.to_string(),
            radius: format!("{RADIUS_MD}px"),
        },
        fg: theme.text,
        muted: theme.text_muted,
        border: theme.border,
        surface: theme.surface,
        error: theme.lh_error,
    }
}

fn finite_or(v: f32, fallback: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        v
    } else {
        fallback
    }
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

fn hsla_to_hex(color: Hsla) -> String {
    let [r, g, b, _a] = hsla_to_rgba_bytes(color);
    format!("#{r:02x}{g:02x}{b:02x}")
}

/// Stable identity of one diagram source for retry attempts and source
/// disclosure state (app_view keys both on this hash, D105). FNV-1a over
/// the exact fence body: identical sources share attempt/disclosure state
/// across mounts (oracle state is per mounted card, `md-blocks.tsx:149`;
/// shared-by-source is the documented simplification). Collision risk is
/// the usual 64-bit hash trade-off.
pub(crate) fn source_hash(source: &str) -> u64 {
    fnv1a(source.as_bytes())
}

/// FNV-1a over bytes — deterministic across processes (math-plugin tex_hash
/// precedent).
fn fnv1a(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for byte in bytes {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Bucket a window scale factor to quarter steps (`math_plugin.rs` precedent);
/// non-finite/non-positive scales fall back to 1.0.
fn dpr_bucket(scale_factor: f32) -> f32 {
    if !scale_factor.is_finite() || scale_factor <= 0.0 {
        return 1.0;
    }
    ((scale_factor * 4.0).round() / 4.0).clamp(0.25, 8.0)
}

/// Whether the fenced node source carries a closing fence line. `None`
/// (node source unavailable for this fragment) or an unrecognized shape
/// delegates to the wrapper's incomplete gate (`true` here = let the
/// wrapper decide); a recognized ``` / ~~~ opener with no closing line is
/// a still-streaming fence (oracle `useIsCodeFenceIncomplete`,
/// `md-blocks.tsx:151`).
fn fence_is_closed(node_source: Option<&str>) -> bool {
    let Some(src) = node_source else {
        return true;
    };
    let mut lines = src.lines();
    let Some(first) = lines.next() else {
        return true;
    };
    let trimmed = first.trim_start();
    let fence_char = if trimmed.starts_with("```") {
        '`'
    } else if trimmed.starts_with("~~~") {
        '~'
    } else {
        return true;
    };
    let run_len = trimmed.chars().take_while(|c| *c == fence_char).count();
    lines.any(|line| {
        let line = line.trim();
        line.len() >= run_len && line.chars().all(|c| c == fence_char)
    })
}

/// Node payload kinds: exactly the three oracle shapes (chart, error card,
/// streaming skeleton). The replay plan is built once at parse time for
/// the DrawList route.
enum MermaidNodeData {
    Rendered(Arc<RenderedDiagram>, Option<Arc<ReplayPlan>>),
    Error(Arc<MermaidError>),
    /// Still-streaming fence; the node text carries the source for copy.
    Incomplete,
}

/// Lower one wrapper outcome to node data (shared by the cached path and
/// the uncached retry path so both build identical replay plans).
fn node_data_from_outcome(outcome: &RenderOutcome) -> Arc<MermaidNodeData> {
    Arc::new(match outcome {
        RenderOutcome::Rendered(rendered) => {
            let diagram = Arc::new((**rendered).clone());
            let plan = match (&diagram.route, &diagram.draw_list_typed) {
                (RenderRoute::DrawList, Some(typed)) => Some(Arc::new(plan_draw_list(typed))),
                _ => None,
            };
            MermaidNodeData::Rendered(diagram, plan)
        }
        RenderOutcome::Error(e) => MermaidNodeData::Error(Arc::new(e.clone())),
        RenderOutcome::IncompleteFence { .. } => MermaidNodeData::Incomplete,
    })
}

/// One fresh retry attempt (D105): render `source` bypassing the wrapper
/// outcome cache (failures are cached there as deterministic — Retry must
/// actually re-run, oracle `md-blocks.tsx:153-158` memo re-execution),
/// memoized per `(source, attempt)` so repeated frames at the same
/// attempt reuse the result. Used at parse time (`claim_node` with
/// `attempt > 0`, fresh mounts) and at render time for already-parsed
/// error nodes (gpui-base retains the parsed tree across equivalent
/// plugin registrations, `state.rs:411-428`).
fn retry_node_data(
    caches: &MermaidCaches,
    snapshot: &MermaidThemeSnapshot,
    source: &str,
    attempt: u32,
) -> Arc<MermaidNodeData> {
    let key = (source.to_string(), attempt);
    if let Some(hit) = caches
        .retry_results
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .get(&key)
        .cloned()
    {
        return hit;
    }
    let outcome = render_uncached(source, &snapshot.mermaid_theme, &RenderContext::default());
    let data = node_data_from_outcome(&outcome);
    caches
        .retry_results
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(key, data.clone());
    data
}

/// Claim one mermaid fence body: run it (or not, when the fence is still
/// open) through the wrapper cache and keep the outcome as node data.
/// `attempt > 0` (a user Retry bumped this source's count in app_view)
/// routes through [`retry_node_data`] instead of the cache.
fn claim_node(
    source: &str,
    fence_closed: bool,
    snapshot: &MermaidThemeSnapshot,
    caches: &MermaidCaches,
    attempt: u32,
) -> Arc<MermaidNodeData> {
    if !fence_closed {
        return Arc::new(MermaidNodeData::Incomplete);
    }
    if attempt > 0 {
        return retry_node_data(caches, snapshot, source, attempt);
    }
    let outcome = caches
        .mermaid
        .render(source, &snapshot.mermaid_theme, &RenderContext::default());
    node_data_from_outcome(&outcome)
}

/// Fenced source for copy/markdown parity (node text carries the bare
/// chart source; markdown carries the fence, gpui-base `CodeBlock` shape).
fn fenced_markdown(source: &str) -> String {
    if source.ends_with('\n') || source.is_empty() {
        format!("```mermaid\n{source}```")
    } else {
        format!("```mermaid\n{source}\n```")
    }
}

// ─── Replay plan (typed DrawList → internal ops, spike §1/§2 probe shape) ───

/// Group affine (`DrawGroupTransform`): columns are the images of the unit
/// X/Y vectors; apply = col0·x + col1·y + translation (probe `Affine`).
#[derive(Debug, Clone, Copy, PartialEq)]
struct Affine {
    cols: [[f64; 2]; 2],
    trans: [f64; 2],
}

impl Affine {
    fn apply(&self, [x, y]: [f64; 2]) -> [f64; 2] {
        let [[xx, xy], [yx, yy]] = self.cols;
        [
            self.trans[0] + xx * x + yx * y,
            self.trans[1] + xy * x + yy * y,
        ]
    }

    /// Uniform scale approximation for stroke widths: `sqrt(|det|)`.
    fn scale(&self) -> f64 {
        let [[xx, xy], [yx, yy]] = self.cols;
        let det = (xx * yy - yx * xy).abs();
        if det.is_finite() && det > 0.0 {
            det.sqrt()
        } else {
            1.0
        }
    }
}

/// Internal path command (probe `Cmd`, spike §1 path-command table).
#[derive(Debug, Clone, Copy, PartialEq)]
enum Cmd {
    Move([f64; 2]),
    Line([f64; 2]),
    Quad([f64; 2], [f64; 2]),
    Cubic([f64; 2], [f64; 2], [f64; 2]),
    Arc {
        radii: [f64; 2],
        rotation_deg: f64,
        large_arc: bool,
        clockwise: bool,
        end: [f64; 2],
    },
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct ReplayStroke {
    color: Hsla,
    width: f64,
    dash: Option<[f64; 2]>,
    cap: DrawLineCap,
    join: DrawLineJoin,
}

#[derive(Debug, Clone, Copy, Default, PartialEq)]
struct ReplayPaint {
    fill: Option<Hsla>,
    stroke: Option<ReplayStroke>,
}

/// One planned paint op. `affine` is the owning group's transform, if any;
/// clips are deliberately not carried (D102: painted unclipped).
#[derive(Debug, Clone, PartialEq)]
enum PlannedOp {
    Path {
        cmds: Vec<Cmd>,
        paint: ReplayPaint,
        affine: Option<Affine>,
    },
    Text {
        text: String,
        position: [f64; 2],
        dy: f64,
        anchor: DrawTextAnchor,
        baseline: DrawTextBaseline,
        style: DrawTextStyle,
        opacity: f32,
        affine: Option<Affine>,
        /// `textLength` in diagram units; only single-run items carry it
        /// (see `plan_draw_list`).
        text_length: Option<f64>,
    },
}

/// A whole diagram lowered to ops, plus its viewport and canvas color.
/// `pub(crate)` so the pan/zoom stage (`crate::stage`) can hold a plan
/// and replay it at stage zoom via [`stage_replay_element`]; fields
/// stay module-private (construction stays in `plan_draw_list`).
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct ReplayPlan {
    /// `[x, y, width, height]` viewBox in diagram coordinates.
    view_box: [f64; 4],
    canvas: Option<Hsla>,
    ops: Vec<PlannedOp>,
}

/// DrawList color → gpui color: RGB channels are 0..=255 floats (rounded
/// to the 8-bit grid), alpha is 0..=1 (spike §1 Paint). Non-finite
/// channels degrade to 0 (RGB) / 1 (alpha) instead of propagating NaN
/// into paint; validated payloads never hit those arms.
fn draw_color_to_hsla(c: DrawColor) -> Hsla {
    fn channel255(v: f64) -> f32 {
        if v.is_finite() {
            (v.clamp(0.0, 255.0).round() / 255.0) as f32
        } else {
            0.0
        }
    }
    let alpha = if c.alpha.is_finite() {
        c.alpha.clamp(0.0, 1.0) as f32
    } else {
        1.0
    };
    Rgba {
        r: channel255(c.red),
        g: channel255(c.green),
        b: channel255(c.blue),
        a: alpha,
    }
    .into()
}

fn with_opacity(color: Hsla, opacity: f32) -> Hsla {
    let mul = if opacity.is_finite() {
        opacity.clamp(0.0, 1.0)
    } else {
        1.0
    };
    let mut rgba: Rgba = color.into();
    rgba.a *= mul;
    rgba.into()
}

fn paint_from_typed(paint: &DrawPaint, opacity: f32) -> ReplayPaint {
    ReplayPaint {
        fill: paint
            .fill
            .map(|c| with_opacity(draw_color_to_hsla(c), opacity)),
        stroke: paint.stroke.map(|s| ReplayStroke {
            color: with_opacity(draw_color_to_hsla(s.color), opacity),
            width: s.width,
            dash: s.dash,
            cap: s.line_cap,
            join: s.line_join,
        }),
    }
}

fn cmd_from_typed(cmd: &DrawPathCommand) -> Cmd {
    // Exhaustive on merman's closed enum (spike §1): a future op variant
    // is a compile error here, never a silently skipped adversarial op.
    // Payloads reach replay only after `DrawList::from_json` validation.
    match *cmd {
        DrawPathCommand::MoveTo { end } => Cmd::Move(end),
        DrawPathCommand::LineTo { end } => Cmd::Line(end),
        DrawPathCommand::QuadTo { control, end } => Cmd::Quad(control, end),
        DrawPathCommand::CubicTo {
            control1,
            control2,
            end,
        } => Cmd::Cubic(control1, control2, end),
        DrawPathCommand::ArcTo {
            radii,
            x_axis_rotation_deg,
            large_arc,
            clockwise,
            end,
        } => Cmd::Arc {
            radii,
            rotation_deg: x_axis_rotation_deg,
            large_arc,
            clockwise,
            end,
        },
        DrawPathCommand::Close => Cmd::Close,
    }
}

/// Rounded-rect contour (probe `rect_cmds`, spike §1 rect row).
fn rect_cmds(bounds: (f64, f64, f64, f64), radius: f64) -> Vec<Cmd> {
    let (x, y, w, h) = bounds;
    let r = radius.min(w / 2.0).min(h / 2.0);
    if r <= 0.0 {
        return vec![
            Cmd::Move([x, y]),
            Cmd::Line([x + w, y]),
            Cmd::Line([x + w, y + h]),
            Cmd::Line([x, y + h]),
            Cmd::Close,
        ];
    }
    vec![
        Cmd::Move([x + r, y]),
        Cmd::Line([x + w - r, y]),
        Cmd::Arc {
            radii: [r, r],
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x + w, y + r],
        },
        Cmd::Line([x + w, y + h - r]),
        Cmd::Arc {
            radii: [r, r],
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x + w - r, y + h],
        },
        Cmd::Line([x + r, y + h]),
        Cmd::Arc {
            radii: [r, r],
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x, y + h - r],
        },
        Cmd::Line([x, y + r]),
        Cmd::Arc {
            radii: [r, r],
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [x + r, y],
        },
        Cmd::Close,
    ]
}

/// Ellipse contour as two arc halves (probe `ellipse_cmds`).
fn ellipse_cmds(center: [f64; 2], radii: [f64; 2]) -> Vec<Cmd> {
    let [cx, cy] = center;
    let [rx, _ry] = radii;
    vec![
        Cmd::Move([cx + rx, cy]),
        Cmd::Arc {
            radii,
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [cx - rx, cy],
        },
        Cmd::Arc {
            radii,
            rotation_deg: 0.0,
            large_arc: false,
            clockwise: true,
            end: [cx + rx, cy],
        },
        Cmd::Close,
    ]
}

fn polygon_cmds(points: &[[f64; 2]]) -> Vec<Cmd> {
    let mut cmds = Vec::with_capacity(points.len() + 1);
    for (i, p) in points.iter().enumerate() {
        cmds.push(if i == 0 { Cmd::Move(*p) } else { Cmd::Line(*p) });
    }
    cmds.push(Cmd::Close);
    cmds
}

/// Push a path-like op unless it can never paint (no fill and no stroke).
fn push_path_op(
    ops: &mut Vec<PlannedOp>,
    cmds: Vec<Cmd>,
    paint: ReplayPaint,
    affine: Option<Affine>,
) {
    if paint.fill.is_none() && paint.stroke.is_none() {
        return;
    }
    if cmds.is_empty() {
        return;
    }
    ops.push(PlannedOp::Path {
        cmds,
        paint,
        affine,
    });
}

/// Lower a typed DrawList to a replay plan (spike §1 item table 1:1).
/// Unknown kinds/ops cannot occur here: the typed enums are closed and
/// payloads were validated by `DrawList::from_json` at the wrapper seam —
/// adversarial JSON fails closed there as a typed error card instead of
/// reaching this walker (never panic either way).
fn plan_draw_list(dl: &DrawList) -> ReplayPlan {
    let vb = dl.viewport().view_box;
    let mut ops: Vec<PlannedOp> = Vec::new();
    for group in dl.groups() {
        let effects = group.effects;
        let opacity = effects
            .and_then(|e| e.opacity)
            .filter(|o| o.is_finite())
            .map(|o| o.clamp(0.0, 1.0) as f32)
            .unwrap_or(1.0);
        let affine = effects.and_then(|e| e.transform).map(|t| Affine {
            cols: t.columns,
            trans: t.translation,
        });
        // D102: group clip + path clips are not carried into ops.
        for item in &group.items {
            match item {
                DrawItem::Rect {
                    bounds,
                    radius,
                    paint,
                } => push_path_op(
                    &mut ops,
                    rect_cmds((bounds.x, bounds.y, bounds.width, bounds.height), *radius),
                    paint_from_typed(paint, opacity),
                    affine,
                ),
                DrawItem::Circle {
                    center,
                    radius,
                    paint,
                } => push_path_op(
                    &mut ops,
                    ellipse_cmds(*center, [*radius, *radius]),
                    paint_from_typed(paint, opacity),
                    affine,
                ),
                DrawItem::Ellipse {
                    center,
                    radii,
                    paint,
                } => push_path_op(
                    &mut ops,
                    ellipse_cmds(*center, *radii),
                    paint_from_typed(paint, opacity),
                    affine,
                ),
                DrawItem::Polygon { points, paint } => {
                    if points.len() >= 2 {
                        push_path_op(
                            &mut ops,
                            polygon_cmds(points),
                            paint_from_typed(paint, opacity),
                            affine,
                        );
                    }
                }
                DrawItem::Path(path) => push_typed_path(&mut ops, path, opacity, affine),
                DrawItem::WindowedPath { path, .. } => {
                    // D102: the window (frame/cutouts) is ignored — no GPUI
                    // clip/cutout primitive (spike §5). The shaft paints
                    // unclipped; baked marker paths arrive as their own
                    // items after expand_markers.
                    push_typed_path(&mut ops, path, opacity, affine);
                }
                DrawItem::Text(text) => {
                    if !text.text.is_empty() {
                        ops.push(PlannedOp::Text {
                            text: text.text.clone(),
                            position: text.position,
                            dy: text.dy,
                            anchor: text.anchor,
                            baseline: text.baseline,
                            style: text.style.clone(),
                            opacity,
                            affine,
                            text_length: None,
                        });
                    }
                }
                DrawItem::TextRuns(runs) => {
                    // `textLength` fits one text element; with several runs
                    // there is no single line to force, so it is dropped
                    // rather than applied per-run (documented in spike §1
                    // as unexercised in probes: always null there).
                    let text_length = if runs.runs.len() == 1 {
                        runs.text_length
                    } else {
                        None
                    };
                    for run in &runs.runs {
                        if !run.text.is_empty() {
                            ops.push(PlannedOp::Text {
                                text: run.text.clone(),
                                position: run.position,
                                dy: run.dy,
                                anchor: runs.anchor,
                                baseline: runs.baseline,
                                style: runs.style.clone(),
                                opacity,
                                affine,
                                text_length,
                            });
                        }
                    }
                }
            }
        }
    }
    ReplayPlan {
        view_box: [vb.x, vb.y, vb.width, vb.height],
        canvas: dl.viewport().canvas.map(draw_color_to_hsla),
        ops,
    }
}

fn push_typed_path(
    ops: &mut Vec<PlannedOp>,
    path: &DrawPath,
    opacity: f32,
    affine: Option<Affine>,
) {
    // start/end marker indices and path clips are ignored: markers are
    // baked by the wrapper (expand_markers) and clips have no GPUI
    // primitive (D102).
    let cmds: Vec<Cmd> = path.commands.iter().map(cmd_from_typed).collect();
    push_path_op(ops, cmds, paint_from_typed(&path.paint, opacity), affine);
}

// ─── Holder transform + text placement math (spike §3) ──────────────────────

/// Diagram → canvas mapping for one holder size: uniform scale (min of the
/// axis scales, so a layout-mismatched holder letterboxes instead of
/// distorting), centered in the canvas bounds.
#[derive(Debug, Clone, Copy, PartialEq)]
struct HolderTransform {
    scale: f32,
    origin_x: f32,
    origin_y: f32,
    vb_x: f64,
    vb_y: f64,
}

impl HolderTransform {
    fn from_bounds(view_box: [f64; 4], bounds: Bounds<Pixels>) -> Self {
        let [vb_x, vb_y, vb_w, vb_h] = view_box;
        let bw = f32::from(bounds.size.width);
        let bh = f32::from(bounds.size.height);
        let sx = if vb_w > 0.0 && bw > 0.0 {
            bw / vb_w as f32
        } else {
            0.0
        };
        let sy = if vb_h > 0.0 && bh > 0.0 {
            bh / vb_h as f32
        } else {
            0.0
        };
        let scale = sx.min(sy).max(0.0);
        let drawn_w = vb_w as f32 * scale;
        let drawn_h = vb_h as f32 * scale;
        Self {
            scale,
            origin_x: f32::from(bounds.origin.x) + (bw - drawn_w) / 2.0,
            origin_y: f32::from(bounds.origin.y) + (bh - drawn_h) / 2.0,
            vb_x,
            vb_y,
        }
    }

    fn len(&self, v: f64) -> f32 {
        (v * f64::from(self.scale)) as f32
    }

    fn map(&self, affine: &Option<Affine>, [x, y]: [f64; 2]) -> Point<Pixels> {
        let [x, y] = affine.map(|a| a.apply([x, y])).unwrap_or([x, y]);
        point(
            px(((x - self.vb_x) * f64::from(self.scale)) as f32 + self.origin_x),
            px(((y - self.vb_y) * f64::from(self.scale)) as f32 + self.origin_y),
        )
    }
}

/// Identity holder for eager/no-window path building in tests.
#[cfg(test)]
fn identity_transform() -> HolderTransform {
    HolderTransform {
        scale: 1.0,
        origin_x: 0.0,
        origin_y: 0.0,
        vb_x: 0.0,
        vb_y: 0.0,
    }
}

/// Horizontal anchor against the shaped width (spike §3): start → at the
/// anchor, middle → centered, end → ending at the anchor.
fn anchor_x(anchor: DrawTextAnchor, anchor_x: f32, text_width: f32) -> f32 {
    match anchor {
        DrawTextAnchor::Start => anchor_x,
        DrawTextAnchor::Middle => anchor_x - text_width / 2.0,
        DrawTextAnchor::End => anchor_x - text_width,
    }
}

/// Vertical placement (spike §3 decoded semantics): the anchor y
/// (position + dy) *is* the baseline for `alphabetic`; for
/// `central`/`middle` it is the center line, converted to a baseline by
/// `(ascent − descent) / 2` (±1–2px at 16px vs SVG's exact middle).
fn baseline_y(baseline: DrawTextBaseline, anchor_y: f32, ascent: f32, descent: f32) -> f32 {
    match baseline {
        DrawTextBaseline::Alphabetic => anchor_y,
        DrawTextBaseline::Central | DrawTextBaseline::Middle => anchor_y + (ascent - descent) / 2.0,
    }
}

/// Prose-first font mapping (spike §3): the snapshot prose family shapes
/// first (oracle measures with the live prose stack,
/// `mermaid-render.ts:120-131`), merman's named stack becomes fallbacks,
/// weight/style come from the item. Generic families have no gpui name
/// and are dropped — prose-first already covers the default stack.
fn font_for_style(style: &DrawTextStyle, prose_font: &str) -> Font {
    let named: Vec<String> = style
        .families
        .iter()
        .filter_map(|f| match f {
            DrawFontFamily::Named(name) => Some(name.clone()),
            DrawFontFamily::Generic(_) => None,
        })
        .collect();
    let family = if !prose_font.is_empty() {
        prose_font.to_string()
    } else {
        named
            .first()
            .cloned()
            .unwrap_or_else(|| ".SystemUIFont".to_string())
    };
    let fallbacks: Vec<String> = named
        .iter()
        .filter(|name| name.as_str() != family)
        .cloned()
        .collect();
    let mut font = font(family);
    if !fallbacks.is_empty() {
        font.fallbacks = Some(FontFallbacks::from_fonts(fallbacks));
    }
    font.weight = FontWeight(f32::from(style.weight.unwrap_or(400).clamp(1, 1000)));
    font.style = match style.style {
        DrawFontStyle::Italic | DrawFontStyle::Oblique => FontStyle::Italic,
        DrawFontStyle::Normal => FontStyle::Normal,
    };
    font
}

/// Holder cap in px: `holder_em × prose_size` (oracle divisor 16 lives in
/// `RenderedDiagram::holder_em`, `md-blocks.tsx:166,185`; the GPUI layer
/// multiplies by the prose size from the theme snapshot). Degenerate
/// inputs floor at 1px rather than NaN/inf reaching layout.
fn holder_cap_px(holder_em: f64, prose_size: f32) -> f32 {
    let prose = finite_or(prose_size, 16.0);
    let cap = (holder_em as f32) * prose;
    if cap.is_finite() && cap > 0.0 {
        cap.max(1.0)
    } else {
        1.0
    }
}

// ─── Path building (probe build_cmds/build_paint2, spike §1) ────────────────

fn build_cmds(b: &mut PathBuilder, cmds: &[Cmd], xf: &HolderTransform, affine: &Option<Affine>) {
    let affine_scale = affine.map(|a| a.scale()).unwrap_or(1.0);
    for c in cmds {
        match *c {
            Cmd::Move(p) => b.move_to(xf.map(affine, p)),
            Cmd::Line(p) => b.line_to(xf.map(affine, p)),
            Cmd::Quad(control, end) => b.curve_to(xf.map(affine, end), xf.map(affine, control)),
            Cmd::Cubic(c1, c2, end) => {
                b.cubic_bezier_to(xf.map(affine, end), xf.map(affine, c1), xf.map(affine, c2))
            }
            Cmd::Arc {
                radii,
                rotation_deg,
                large_arc,
                clockwise,
                end,
            } => b.arc_to(
                point(
                    px(xf.len(radii[0]) * affine_scale as f32),
                    px(xf.len(radii[1]) * affine_scale as f32),
                ),
                px(rotation_deg as f32),
                large_arc,
                clockwise,
                xf.map(affine, end),
            ),
            Cmd::Close => b.close(),
        }
    }
}

fn stroke_builder(stroke: &ReplayStroke, xf: &HolderTransform, affine_scale: f64) -> PathBuilder {
    let opts = StrokeOptions {
        line_width: xf.len(stroke.width) * affine_scale as f32,
        line_cap: match stroke.cap {
            DrawLineCap::Round => LineCap::Round,
            DrawLineCap::Square => LineCap::Square,
            DrawLineCap::Butt => LineCap::Butt,
        },
        line_join: match stroke.join {
            DrawLineJoin::Round => LineJoin::Round,
            DrawLineJoin::Bevel => LineJoin::Bevel,
            DrawLineJoin::Miter => LineJoin::Miter,
        },
        miter_limit: 4.0,
    };
    let mut b = PathBuilder::default().with_style(PathStyle::Stroke(opts));
    if let Some([d0, d1]) = stroke.dash {
        b = b.dash_array(&[
            px(xf.len(d0) * affine_scale as f32),
            px(xf.len(d1) * affine_scale as f32),
        ]);
    }
    b
}

/// Build up to two gpui `Path`s (fill-style + stroke-style) for one op —
/// fill and stroke are independent in the schema (spike §1 Paint).
fn build_paint(
    cmds: &[Cmd],
    paint: &ReplayPaint,
    xf: &HolderTransform,
    affine: &Option<Affine>,
) -> Vec<(Path, Hsla)> {
    let mut out = Vec::new();
    if let Some(fill) = paint.fill {
        let mut b = PathBuilder::fill();
        build_cmds(&mut b, cmds, xf, affine);
        if let Ok(p) = b.build() {
            out.push((p, fill));
        }
    }
    if let Some(stroke) = paint.stroke {
        let affine_scale = affine.map(|a| a.scale()).unwrap_or(1.0);
        let mut b = stroke_builder(&stroke, xf, affine_scale);
        build_cmds(&mut b, cmds, xf, affine);
        if let Ok(p) = b.build() {
            out.push((p, stroke.color));
        }
    }
    out
}

// ShapedLine dwarfs Path; boxing it per frame would cost more than the
// variant padding (ops vec is short-lived per prepaint).
#[allow(clippy::large_enum_variant)]
enum PaintOp {
    Path(Path, Hsla),
    Text(ShapedLine, Point<Pixels>, Pixels),
}

/// Per-item shaping inputs (grouped to keep the call site readable).
struct ShapeCtx<'a> {
    position: [f64; 2],
    dy: f64,
    anchor: DrawTextAnchor,
    baseline: DrawTextBaseline,
    style: &'a DrawTextStyle,
    opacity: f32,
    affine: &'a Option<Affine>,
    text_length: Option<f64>,
}

/// Shape one text item (all lines; schema items are single-line in probes,
/// split defensively with a size-advance per extra line — spike §5).
fn shape_text_ops(
    window: &mut Window,
    text: &str,
    ctx: &ShapeCtx<'_>,
    xf: &HolderTransform,
    prose_font: &str,
    out: &mut Vec<PaintOp>,
) {
    let ShapeCtx {
        position,
        dy,
        anchor,
        baseline,
        style,
        opacity,
        affine,
        text_length,
    } = *ctx;
    let font_size = (style.size * f64::from(xf.scale)) as f32;
    if !(font_size.is_finite() && font_size > 0.0) {
        return;
    }
    let run_font = font_for_style(style, prose_font);
    let run_color = with_opacity(draw_color_to_hsla(style.fill), opacity);
    for (line_idx, line_text) in text.split('\n').enumerate() {
        if line_text.is_empty() {
            continue;
        }
        // Group rotation is not applied to glyphs (spike §5): the affine
        // maps the anchor point only; the text itself is never dropped.
        let advance = line_idx as f64 * style.size;
        let anchor_disp = xf.map(affine, [position[0], position[1] + dy + advance]);
        // textLength → shape_line force_width (spike §3), first line only.
        let force_width = if line_idx == 0 {
            text_length
                .filter(|w| w.is_finite() && *w > 0.0)
                .map(|w| px((w * f64::from(xf.scale)) as f32))
        } else {
            None
        };
        let run = TextRun {
            len: line_text.len(),
            font: run_font.clone(),
            color: run_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shared: SharedString = line_text.to_string().into();
        let line = window
            .text_system()
            .shape_line(shared, px(font_size), &[run], force_width);
        let width = f32::from(line.width());
        let ascent = f32::from(line.ascent);
        let descent = f32::from(line.descent);
        let x = anchor_x(anchor, f32::from(anchor_disp.x), width);
        let base = baseline_y(baseline, f32::from(anchor_disp.y), ascent, descent);
        let line_height = px((ascent + descent).max(font_size));
        out.push(PaintOp::Text(
            line,
            point(px(x), px(base - ascent)),
            line_height,
        ));
    }
}

fn prepare_ops(
    plan: &ReplayPlan,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    prose_font: &str,
) -> Vec<PaintOp> {
    let xf = HolderTransform::from_bounds(plan.view_box, bounds);
    let mut ops = Vec::new();
    if let Some(canvas_color) = plan.canvas {
        let paint = ReplayPaint {
            fill: Some(canvas_color),
            stroke: None,
        };
        let cmds = rect_cmds(
            (
                plan.view_box[0],
                plan.view_box[1],
                plan.view_box[2],
                plan.view_box[3],
            ),
            0.0,
        );
        for (p, c) in build_paint(&cmds, &paint, &xf, &None) {
            ops.push(PaintOp::Path(p, c));
        }
    }
    for op in &plan.ops {
        match op {
            PlannedOp::Path {
                cmds,
                paint,
                affine,
            } => {
                for (p, c) in build_paint(cmds, paint, &xf, affine) {
                    ops.push(PaintOp::Path(p, c));
                }
            }
            PlannedOp::Text {
                text,
                position,
                dy,
                anchor,
                baseline,
                style,
                opacity,
                affine,
                text_length,
            } => shape_text_ops(
                window,
                text,
                &ShapeCtx {
                    position: *position,
                    dy: *dy,
                    anchor: *anchor,
                    baseline: *baseline,
                    style,
                    opacity: *opacity,
                    affine,
                    text_length: *text_length,
                },
                &xf,
                prose_font,
                &mut ops,
            ),
        }
    }
    ops
}

/// DrawList replay canvas shared by the inline block and the
/// pan/zoom stage (`crate::stage`, batch PZ). It builds the gpui
/// `Path`s and shaped text for `plan` into whatever bounds the
/// parent gives it: `HolderTransform::from_bounds` letterbox-centers
/// the viewBox at the min axis scale. The stage sizes its wrapper
/// to box × zoom at the view offset, which makes the replay scale
/// exactly zoom with no extra transform parameters — the same
/// extraction the inline route uses today, minus the holder cap.
pub(crate) fn stage_replay_element(plan: &Arc<ReplayPlan>, prose_font: SharedString) -> AnyElement {
    let plan_arc = plan.clone();
    canvas(
        move |bounds, window, _cx| prepare_ops(&plan_arc, bounds, window, &prose_font),
        move |_bounds, ops, window, cx| {
            for op in ops {
                match op {
                    PaintOp::Path(p, c) => window.paint_path(p, c),
                    PaintOp::Text(line, origin, line_height) => {
                        let _ = line.paint(origin, line_height, TextAlign::Left, None, window, cx);
                    }
                }
            }
        },
    )
    .w_full()
    .h_full()
    .into_any_element()
}

/// Build the stage-open request for a click on `plan`'s diagram:
/// `Some` only for a plan with a usable viewBox (the plugin's click
/// guard). parity: batch PZWIRE — oracle opens the focus overlay
/// from the mermaid block (`md-blocks.tsx:199-207` expand button;
/// `session-overlay.tsx:118-130` overlay props).
pub(crate) fn stage_open_request(
    plan: &Arc<ReplayPlan>,
    prose_font: SharedString,
) -> Option<StageOpenRequest> {
    StageOpenRequest::diagram(plan.clone(), prose_font)
}

/// Natural diagram size (viewBox w×h): the pan/zoom stage's `box`
/// in `lh_core::pan_zoom::Size` terms. A degenerate viewBox reports
/// `(0, 0)` so `fit_zoom_for` takes its guard instead of dividing
/// by zero dimensions the stage would then position at.
pub(crate) fn replay_box_size(plan: &ReplayPlan) -> (f64, f64) {
    let [_, _, w, h] = plan.view_box;
    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        (w, h)
    } else {
        (0.0, 0.0)
    }
}

// ─── Outlined-route raster (route C, spike §6) ─────────────────────────────

/// Full raster cache key: `(svg_hash, theme_key_hash, pixel_w, pixel_h,
/// dpr_bucket_x100)` — pixel dims already fold in the DPR bucket; both are
/// recorded so a bucket change can never alias an old raster.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
struct RasterKey {
    svg_hash: u64,
    theme_key_hash: u64,
    pixel_width: u32,
    pixel_height: u32,
    dpr_bucket_x100: u32,
}

fn raster_key(svg: &str, theme_key: &str, pixel_w: u32, pixel_h: u32, dpr: f32) -> RasterKey {
    RasterKey {
        svg_hash: fnv1a(svg.as_bytes()),
        theme_key_hash: fnv1a(theme_key.as_bytes()),
        pixel_width: pixel_w,
        pixel_height: pixel_h,
        dpr_bucket_x100: (dpr * 100.0).round().max(0.0) as u32,
    }
}

/// Bounded LRU over decoded outlined `RenderImage`s (math `RasterCache`
/// shape; poison-tolerant mutex).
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
        if let Some(existing) = guard.entries.get_mut(&key) {
            *existing = image;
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

/// Rasterize (or fetch) the outlined SVG at `cap_px × dpr_bucket` device
/// pixels. Transparent pixmap, no PNG round-trip (spike §6, deliberately
/// unlike `lh-media::render_svg`'s white/provider-safe path). Misses are
/// never cached. Returns `None` on any parse/geometry failure — the
/// caller degrades to the error card.
fn raster_image(
    caches: &MermaidCaches,
    svg: &str,
    view_box: [f64; 4],
    cap_px: f32,
    dpr: f32,
    theme_key: &str,
) -> Option<Arc<RenderImage>> {
    let [vb_x, vb_y, vb_w, vb_h] = view_box;
    if !(vb_w.is_finite() && vb_h.is_finite() && vb_w > 0.0 && vb_h > 0.0) {
        return None;
    }
    if !(cap_px.is_finite() && cap_px > 0.0 && dpr.is_finite() && dpr > 0.0) {
        return None;
    }
    let pixel_w = ((cap_px * dpr).ceil() as u32).clamp(1, MAX_RASTER_DIM_PX);
    let exact_h = (f64::from(pixel_w) * vb_h / vb_w).ceil();
    if !exact_h.is_finite() || exact_h > f64::from(MAX_RASTER_DIM_PX) {
        return None;
    }
    let pixel_h = (exact_h as u32).clamp(1, MAX_RASTER_DIM_PX);
    let key = raster_key(svg, theme_key, pixel_w, pixel_h, dpr);
    if let Some(hit) = caches.raster.get(&key) {
        return Some(hit);
    }
    let tree = usvg::Tree::from_str(svg, &usvg::Options::default()).ok()?;
    let mut pixmap = resvg::tiny_skia::Pixmap::new(pixel_w, pixel_h)?;
    let sx = f64::from(pixel_w) / vb_w;
    let sy = f64::from(pixel_h) / vb_h;
    // device = (user - vb_origin) * scale, as one explicit matrix.
    let transform = resvg::tiny_skia::Transform::from_row(
        sx as f32,
        0.0,
        0.0,
        sy as f32,
        (-vb_x * sx) as f32,
        (-vb_y * sy) as f32,
    );
    resvg::render(&tree, transform, &mut pixmap.as_mut());
    let mut rgba = image::RgbaImage::from_raw(pixel_w, pixel_h, pixmap.data().to_vec())?;
    // GPUI `RenderImage` frames are BGRA; tiny-skia data is RGBA
    // (premultiplied — same sub-pixel AA delta the math plugin notes).
    for pixel in rgba.as_chunks_mut::<4>().0 {
        pixel.swap(0, 2);
    }
    let image = Arc::new(RenderImage::new(vec![image::Frame::new(rgba)]));
    caches.raster.insert(key, image.clone());
    Some(image)
}

// ─── Cards (oracle mermaid-error.tsx / md-blocks.tsx streaming shape) ──────

/// Oracle `MermaidError` card shape (`mermaid-error.tsx:20-48`): title,
/// mono message, source block, Retry. Column/button behavior per the two
/// oracle branches (D105):
/// - Interactive (`retry` injected — every transcript/question construction
///   site): the source sits collapsed behind the "Show diagram source"
///   summary (`mermaid-error.tsx:37-44`) until the injected toggle expands
///   it, and Retry is a live button invoking `retry(hash)` (oracle
///   `onClick={retry}`, `:45-47`; the view bumps the attempt, which
///   re-runs the render — `md-blocks.tsx:176`).
/// - Inert (no callback injected; tests/pre-wiring): the pre-D105 interim
///   shape — source always expanded (oracle `displayOnly` branch,
///   `mermaid-error.tsx:33-36`) and Retry a disabled pill (no handler, no
///   pointer cursor). No fake affordance.
///
/// `expanded` is the view's disclosure state for this source hash;
/// without a toggle callback the source always shows (nothing can
/// collapse it). Internal-gap cards (wrapper/plugin inconsistencies)
/// share this shape and wiring.
fn error_card(
    snapshot: &MermaidThemeSnapshot,
    source: &str,
    message: &str,
    element_id: &str,
    retry: Option<MermaidRetryCallback>,
    source_toggle: Option<MermaidSourceToggleCallback>,
    expanded: bool,
) -> AnyElement {
    let hash = source_hash(source);
    let show_source = expanded || source_toggle.is_none();
    let mut card = v_flex()
        .w_full()
        .my_4()
        .rounded(px(12.0))
        .border_1()
        .border_color(snapshot.error.opacity(0.4))
        .bg(snapshot.error.opacity(0.05))
        .p_4()
        .gap_1()
        .child(
            div()
                .font_family(snapshot.prose_font.clone())
                .text_size(px(14.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(snapshot.error)
                .child("Diagram failed to render"),
        )
        .child(
            div()
                .font_family(snapshot.mono_font.clone())
                .text_size(px(12.0))
                .text_color(snapshot.muted)
                .child(message.to_string()),
        );
    // Source disclosure summary (oracle `<details><summary>`, :37-40).
    let mut summary = div()
        .id(ElementId::Name(
            format!("{element_id}-src-toggle").into(),
        ))
        .mt_2()
        .font_family(snapshot.prose_font.clone())
        .text_size(px(12.0))
        .text_color(snapshot.muted);
    if let Some(toggle) = &source_toggle {
        let toggle = toggle.clone();
        summary = summary.cursor_pointer().on_click(move |event, _, cx| {
            if event.standard_click() {
                toggle(hash, cx);
            }
        });
    }
    card = card.child(summary.child("Show diagram source"));
    if show_source {
        card = card.child(
            div()
                .w_full()
                .rounded(px(8.0))
                .bg(snapshot.surface)
                .p_3()
                .font_family(snapshot.mono_font.clone())
                .text_size(px(12.0))
                .text_color(snapshot.fg)
                .child(source.to_string()),
        );
    }
    // Retry pill (oracle `Button` outline sm, :45-47): live only with an
    // injected callback; inert (dimmed, no handler/cursor) otherwise.
    let mut pill = div()
        .id(ElementId::Name(format!("{element_id}-retry").into()))
        .rounded(px(6.0))
        .border_1()
        .border_color(snapshot.border)
        .bg(snapshot.surface)
        .px_3()
        .py_1p5()
        .font_family(snapshot.prose_font.clone())
        .text_size(px(12.5))
        .text_color(snapshot.fg);
    if let Some(retry) = &retry {
        let retry = retry.clone();
        pill = pill.cursor_pointer().on_click(move |event, _, cx| {
            if event.standard_click() {
                retry(hash, cx);
            }
        });
    } else {
        pill = pill.opacity(0.45);
    }
    card.child(h_flex().mt_3().child(pill.child("Retry")))
        .into_any_element()
}

/// Streaming skeleton (oracle `md-blocks.tsx:168-174`): centered ring in a
/// padded row. Static — no animation clock is available in plugin render.
fn skeleton_element(snapshot: &MermaidThemeSnapshot) -> AnyElement {
    div()
        .w_full()
        .my_4()
        .flex()
        .justify_center()
        .p_4()
        .child(
            div()
                .size(px(16.0))
                .rounded_full()
                .border_2()
                .border_color(snapshot.muted.opacity(0.5)),
        )
        .into_any_element()
}

// ─── Plugin ─────────────────────────────────────────────────────────────────

/// Mermaid block plugin. Claims `Node::Code` fences with `lang == "mermaid"`
/// only; every other node passes through to gpui-base untouched.
#[derive(Clone)]
pub struct MermaidPlugin {
    snapshot: Arc<MermaidThemeSnapshot>,
    caches: Arc<MermaidCaches>,
    /// PZWIRE: injected by transcript/question construction sites
    /// (from the view's WeakEntity) so a diagram click can open the
    /// pan/zoom stage despite `render` seeing only `&mut App`
    /// (deviation D105 seam). `None` = pre-wiring behavior: the
    /// diagram renders exactly as before, with no click target.
    stage_open: Option<StageOpenCallback>,
    /// D105: injected retry callback (same WeakEntity pattern). `None` =
    /// inert Retry pill (pre-wiring behavior).
    retry: Option<MermaidRetryCallback>,
    /// D105: snapshot of the view's per-source-hash attempt counts at
    /// construction time. `attempt_for(source) > 0` routes the claim —
    /// and the render of an already-parsed error node — through the
    /// uncached retry path at that attempt.
    retry_attempts: HashMap<u64, u32>,
    /// D105: injected source-disclosure toggle (oracle `<details>`).
    /// `None` = source always expanded.
    source_toggle: Option<MermaidSourceToggleCallback>,
    /// D105: snapshot of the view's expanded-source hashes at
    /// construction time (see `retry_attempts`).
    expanded_sources: HashSet<u64>,
}

impl MermaidPlugin {
    /// Attach the stage-open callback (builder; construction sites
    /// chain it onto `mermaid_plugin_for_theme`). parity: batch
    /// PZWIRE — oracle `openMermaid` context
    /// (`session-overlay.tsx:42-46`, `md-blocks.tsx:204`).
    pub fn with_stage_open(mut self, callback: StageOpenCallback) -> Self {
        self.stage_open = Some(callback);
        self
    }

    /// Attach the error-card Retry callback plus the view's current
    /// attempt-count snapshot (builder; construction sites chain it
    /// after `with_stage_open`). parity: D105 — oracle
    /// `retry={() => setAttempt((a) => a + 1)}` (`md-blocks.tsx:176`);
    /// the callback receives the diagram's [`source_hash`].
    pub fn with_retry(
        mut self,
        callback: MermaidRetryCallback,
        attempts: HashMap<u64, u32>,
    ) -> Self {
        self.retry = Some(callback);
        self.retry_attempts = attempts;
        self
    }

    /// Attach the error-card source-disclosure toggle plus the view's
    /// current expanded-source snapshot (builder; construction sites
    /// chain it after `with_retry`). parity: D105 — oracle `<details>`
    /// disclosure (`mermaid-error.tsx:37-44`).
    pub fn with_source_toggle(
        mut self,
        callback: MermaidSourceToggleCallback,
        expanded: HashSet<u64>,
    ) -> Self {
        self.source_toggle = Some(callback);
        self.expanded_sources = expanded;
        self
    }

    /// Current Retry attempt for one diagram source (0 = never retried).
    fn attempt_for(&self, source: &str) -> u32 {
        self.retry_attempts
            .get(&source_hash(source))
            .copied()
            .unwrap_or(0)
    }

    /// Whether the view currently shows this source expanded.
    fn is_source_expanded(&self, source: &str) -> bool {
        self.expanded_sources.contains(&source_hash(source))
    }

    /// Error card with this instance's D105 wiring (retry + disclosure).
    fn error_card(&self, source: &str, message: &str, element_id: &str) -> AnyElement {
        error_card(
            &self.snapshot,
            source,
            message,
            element_id,
            self.retry.clone(),
            self.source_toggle.clone(),
            self.is_source_expanded(source),
        )
    }
}

impl MermaidPlugin {
    fn rendered_element(
        &self,
        diagram: &RenderedDiagram,
        plan: Option<&Arc<ReplayPlan>>,
        element_id: String,
        window: &mut Window,
    ) -> AnyElement {
        let scroll = div()
            .id(ElementId::Name(element_id.clone().into()))
            .w_full()
            .overflow_x_scroll();
        match diagram.route {
            RenderRoute::DrawList => {
                let Some(plan) = plan else {
                    // Wrapper guarantees typed+plan together on this route;
                    // a gap here is an internal inconsistency, shown as an
                    // honest error card rather than a blank hole.
                    return self.error_card(
                        &diagram.source,
                        "draw-list payload unavailable",
                        &element_id,
                    );
                };
                let [vb_x, vb_y, vb_w, vb_h] = plan.view_box;
                let _ = (vb_x, vb_y);
                if !(vb_w.is_finite() && vb_h.is_finite() && vb_w > 0.0 && vb_h > 0.0) {
                    return self.error_card(
                        &diagram.source,
                        "draw-list payload carries no usable viewBox",
                        &element_id,
                    );
                }
                let cap = holder_cap_px(diagram.holder_em(), self.snapshot.prose_size);
                let aspect = (vb_w / vb_h) as f32;
                let canvas_el = stage_replay_element(plan, self.snapshot.prose_font.clone());
                let inner = scroll
                    .child(
                        div()
                            .w_full()
                            .max_w(px(cap))
                            .aspect_ratio(aspect)
                            .child(canvas_el),
                    )
                    .into_any_element();
                // PZWIRE: diagram click opens the pan/zoom stage —
                // only with an injected callback AND a valid plan
                // box (both checked above / in `stage_open_request`).
                // No callback => `inner` returned untouched, exactly
                // the pre-wiring element. Oracle opens via a hover
                // expand button (`md-blocks.tsx:199-207`); whole-block
                // click is the PZWIRE-directed GPUI equivalent
                // (deviation candidate for the orchestrator).
                // OutlinedSvg route never reaches here (no plan) and
                // stays inert.
                match (
                    &self.stage_open,
                    stage_open_request(plan, self.snapshot.prose_font.clone()),
                ) {
                    (Some(callback), Some(request)) => {
                        let callback = callback.clone();
                        div()
                            .id(ElementId::Name(format!("{element_id}-stage-open").into()))
                            .cursor_pointer()
                            .on_click(move |event, _, cx| {
                                if event.standard_click() {
                                    callback(request.clone(), cx);
                                }
                            })
                            .child(inner)
                            .into_any_element()
                    }
                    _ => inner,
                }
            }
            RenderRoute::OutlinedSvg => {
                let Some(svg) = diagram.outlined_svg.as_deref() else {
                    return self.error_card(
                        &diagram.source,
                        "outlined-svg payload unavailable",
                        &element_id,
                    );
                };
                let vb = diagram.view_box;
                let view_box = [vb.x, vb.y, vb.width, vb.height];
                if !(vb.width.is_finite()
                    && vb.height.is_finite()
                    && vb.width > 0.0
                    && vb.height > 0.0)
                {
                    return self.error_card(
                        &diagram.source,
                        "outlined-svg payload carries no usable viewBox",
                        &element_id,
                    );
                }
                let cap = holder_cap_px(diagram.holder_em(), self.snapshot.prose_size);
                let dpr = dpr_bucket(window.scale_factor());
                let theme_key = self.snapshot.mermaid_theme.cache_key();
                match raster_image(&self.caches, svg, view_box, cap, dpr, &theme_key) {
                    Some(image) => {
                        let aspect = (vb.width / vb.height) as f32;
                        scroll
                            .child(
                                div()
                                    .w_full()
                                    .max_w(px(cap))
                                    .aspect_ratio(aspect)
                                    .child(img(image).w_full().h_full()),
                            )
                            .into_any_element()
                    }
                    None => self.error_card(
                        &diagram.source,
                        "diagram failed to rasterize",
                        &element_id,
                    ),
                }
            }
        }
    }
}

impl MarkdownPlugin for MermaidPlugin {
    fn is_block(&self) -> bool {
        true
    }

    fn name(&self) -> &str {
        MERMAID_NAME
    }

    fn parse(
        &self,
        node: &markdown_ast::Node,
        cx: &MarkdownParseContext<'_>,
    ) -> Option<MarkdownNode> {
        let markdown_ast::Node::Code(code) = node else {
            return None;
        };
        // Exact match, oracle parity (md-blocks.tsx:243): only a literal
        // `mermaid` fence is a chart; anything else stays a code block.
        if code.lang.as_deref() != Some("mermaid") {
            return None;
        }
        let closed = fence_is_closed(cx.node_source(node));
        // D105: a retried source claims through the uncached retry path at
        // its current attempt (fresh mounts / reparses after a bump).
        let data = claim_node(
            &code.value,
            closed,
            &self.snapshot,
            &self.caches,
            self.attempt_for(&code.value),
        );
        Some(
            MarkdownNode::new(MERMAID_NAME, data)
                .text(code.value.clone())
                .markdown(fenced_markdown(&code.value)),
        )
    }

    fn render(&self, node: &MarkdownNode, window: &mut Window, _cx: &mut App) -> impl IntoElement {
        let element_id = match node.source_range() {
            Some(range) => format!("{MERMAID_NAME}-{}-{}", range.start, range.end),
            None => format!("{MERMAID_NAME}-{:x}", fnv1a(node.as_text().as_bytes())),
        };
        match node.data::<Arc<MermaidNodeData>>() {
            Some(data) => match &**data {
                MermaidNodeData::Rendered(diagram, plan) => {
                    self.rendered_element(diagram, plan.as_ref(), element_id, window)
                }
                MermaidNodeData::Error(e) => {
                    // D105 render-time re-attempt: gpui-base retains the
                    // parsed tree across equivalent plugin registrations
                    // (state.rs:411-428), so a Retry bump on an already-
                    // parsed node never re-runs `parse`. Re-attempt here,
                    // once per (source, attempt), via the memoized
                    // uncached path; a success paints the diagram, a
                    // fresh failure repaints the card with the new
                    // message. parity: oracle attempt bump re-executes
                    // the render memo (md-blocks.tsx:153-158,176).
                    let attempt = self.attempt_for(&e.source);
                    if attempt == 0 {
                        self.error_card(&e.source, &e.message, &element_id)
                    } else {
                        match &*retry_node_data(&self.caches, &self.snapshot, &e.source, attempt) {
                            MermaidNodeData::Rendered(diagram, plan) => self.rendered_element(
                                diagram,
                                plan.as_ref(),
                                element_id,
                                window,
                            ),
                            MermaidNodeData::Error(e2) => {
                                self.error_card(&e2.source, &e2.message, &element_id)
                            }
                            MermaidNodeData::Incomplete => skeleton_element(&self.snapshot),
                        }
                    }
                }
                MermaidNodeData::Incomplete => skeleton_element(&self.snapshot),
            },
            None => div()
                .id(ElementId::Name(element_id.into()))
                .w_full()
                .child(node.as_text().to_string())
                .into_any_element(),
        }
    }
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would pull the `gpui_kit::*`
    // glob (incl. GPUI's `#[test]` macro) into scope and shadow std's.
    use super::{
        anchor_x, baseline_y, build_paint, claim_node, dpr_bucket, draw_color_to_hsla,
        fence_is_closed, fnv1a, font_for_style, holder_cap_px, hsla_to_hex, identity_transform,
        bump_retry_attempt, mermaid_plugin, new_retry_slot, plan_draw_list, raster_key,
        replay_box_size, retry_attempts_snapshot, retry_expanded_snapshot, retry_node_data,
        source_hash, toggle_retry_expanded, Affine, Cmd, MermaidCaches, MermaidNodeData,
        MermaidThemeSnapshot, PlannedOp, RasterCache,
    };
    use gpui_kit::{FontStyle, FontWeight, Hsla, Rgba};
    use lh_ui_mermaid::draw_list::{
        DrawColor, DrawFontStyle, DrawList, DrawTextAnchor, DrawTextBaseline, DrawTextStyle,
    };
    use lh_ui_mermaid::MermaidCache;
    use serde_json::json;

    fn caches() -> MermaidCaches {
        MermaidCaches {
            mermaid: MermaidCache::new(8),
            raster: RasterCache::new(8),
            retry_results: std::sync::Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// One fixture group exercising every DrawItem kind (probe corpus
    /// shapes, spike §1), plus a second group carrying group effects.
    fn every_kind_fixture() -> serde_json::Value {
        json!({
            "schemaVersion": 1,
            "family": "flowchart",
            "viewport": {
                "viewBox": {"x": -10.0, "y": -5.0, "width": 400.0, "height": 200.0},
                "width": 400.0, "height": 200.0,
                "canvas": {"red": 255.0, "green": 255.0, "blue": 255.0, "alpha": 1.0}
            },
            "metadata": {"title": null, "description": null},
            "markers": [],
            "groups": [
                {"id": null, "role": "node", "effects": null, "interaction": null, "items": [
                    {"kind": "rect", "bounds": {"x": 0.0, "y": 0.0, "width": 100.0, "height": 40.0}, "radius": 5.0,
                     "paint": {"fill": {"red": 68.0, "green": 85.0, "blue": 102.0, "alpha": 1.0},
                               "stroke": {"color": {"red": 0.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}, "width": 2.0, "dash": null}}},
                    {"kind": "circle", "center": [150.0, 20.0], "radius": 12.5,
                     "paint": {"fill": {"red": 255.0, "green": 0.0, "blue": 0.0, "alpha": 0.5}, "stroke": null}},
                    {"kind": "ellipse", "center": [220.0, 20.0], "radii": [30.0, 10.0],
                     "paint": {"fill": null, "stroke": {"color": {"red": 10.0, "green": 20.0, "blue": 30.0, "alpha": 1.0}, "width": 1.5, "dash": [4.0, 2.0], "lineCap": "round", "lineJoin": "bevel"}}},
                    {"kind": "polygon", "points": [[260.0, 0.0], [290.0, 40.0], [230.0, 40.0]],
                     "paint": {"fill": {"red": 1.0, "green": 2.0, "blue": 3.0, "alpha": 1.0},
                               "stroke": {"color": {"red": 4.0, "green": 5.0, "blue": 6.0, "alpha": 1.0}, "width": 1.0, "dash": null}}},
                    {"kind": "path",
                     "commands": [
                        {"op": "moveTo", "end": [0.0, 80.0]},
                        {"op": "lineTo", "end": [50.0, 80.0]},
                        {"op": "quadTo", "control": [60.0, 90.0], "end": [70.0, 80.0]},
                        {"op": "cubicTo", "control1": [80.0, 70.0], "control2": [90.0, 90.0], "end": [100.0, 80.0]},
                        {"op": "arcTo", "radii": [10.0, 10.0], "xAxisRotationDeg": 30.0, "largeArc": true, "clockwise": false, "end": [120.0, 80.0]},
                        {"op": "close"}],
                     "paint": {"fill": null, "stroke": {"color": {"red": 7.0, "green": 8.0, "blue": 9.0, "alpha": 1.0}, "width": 2.0, "dash": null}},
                     "startMarker": null, "endMarker": null},
                    {"kind": "windowedPath",
                     "path": {"commands": [{"op": "moveTo", "end": [0.0, 120.0]}, {"op": "lineTo", "end": [80.0, 120.0]}],
                              "paint": {"fill": {"red": 9.0, "green": 9.0, "blue": 9.0, "alpha": 1.0}, "stroke": null},
                              "startMarker": null, "endMarker": null},
                     "window": {"frame": {"min": [0.0, 110.0], "max": [80.0, 130.0]}, "cutouts": [], "separateMarkers": false}},
                    {"kind": "text", "text": "Start", "position": [50.0, 83.0], "dy": 14.0,
                     "anchor": "middle", "baseline": "alphabetic",
                     "style": {"families": [{"kind": "named", "name": "Recursive Variable"}, {"kind": "generic", "name": "sans-serif"}],
                               "size": 14.0, "weight": 700, "style": "italic",
                               "fill": {"red": 17.0, "green": 17.0, "blue": 17.0, "alpha": 1.0}},
                     "reservedBounds": null},
                    {"kind": "textRuns",
                     "runs": [{"text": "Hello", "position": [105.0, 32.5], "dy": 0.0},
                              {"text": "World", "position": [105.0, 52.5], "dy": 0.0}],
                     "anchor": "middle", "baseline": "central",
                     "style": {"families": [{"kind": "named", "name": "trebuchet ms"}],
                               "size": 16.0, "style": "normal",
                               "fill": {"red": 0.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}},
                     "textLength": null, "reservedBounds": null}
                ]},
                {"id": null, "role": "node",
                 "effects": {"transform": {"columns": [[2.0, 0.0], [0.0, 3.0]], "translation": [10.0, 20.0]},
                             "opacity": 0.5,
                             "clip": {"x": 0.0, "y": 0.0, "width": 50.0, "height": 50.0}},
                 "interaction": null, "items": [
                    {"kind": "rect", "bounds": {"x": 1.0, "y": 1.0, "width": 10.0, "height": 10.0}, "radius": 0.0,
                     "paint": {"fill": {"red": 255.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}, "stroke": null}},
                    {"kind": "text", "text": "fx", "position": [5.0, 6.0], "dy": 0.0,
                     "anchor": "start", "baseline": "alphabetic",
                     "style": {"families": [], "size": 12.0, "style": "normal",
                               "fill": {"red": 0.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}},
                     "reservedBounds": null}
                ]}
            ],
            "edgeLayers": {"clips": [], "paths": []}
        })
    }

    fn typed_fixture() -> DrawList {
        DrawList::from_json(&every_kind_fixture().to_string()).expect("fixture validates")
    }

    #[test]
    fn color_conversion_rounds_255_floats_and_clamps() {
        // parity: spec/spikes/mermaid-gpui.md §1 — RGB 0..=255 floats,
        // alpha 0..=1; e.g. styled fill {68,85,102} = #445566.
        let c = draw_color_to_hsla(DrawColor {
            red: 68.0,
            green: 85.0,
            blue: 102.0,
            alpha: 1.0,
        });
        let rgba: Rgba = c.into();
        assert!((rgba.r - 68.0 / 255.0).abs() < 1e-6);
        assert!((rgba.g - 85.0 / 255.0).abs() < 1e-6);
        assert!((rgba.b - 102.0 / 255.0).abs() < 1e-6);
        assert_eq!(rgba.a, 1.0);
        // Rounding to the 8-bit grid: 254.6 → 255, 127.5 → 128, 0.4 → 0.
        let rounded = draw_color_to_hsla(DrawColor {
            red: 254.6,
            green: 127.5,
            blue: 0.4,
            alpha: 0.5,
        });
        let rgba: Rgba = rounded.into();
        assert_eq!(rgba.r, 1.0);
        assert!((rgba.g - 128.0 / 255.0).abs() < 1e-6);
        assert_eq!(rgba.b, 0.0);
        assert_eq!(rgba.a, 0.5);
        // Out-of-range clamps; NaN degrades instead of propagating.
        let wild = draw_color_to_hsla(DrawColor {
            red: 300.0,
            green: -4.0,
            blue: f64::NAN,
            alpha: 2.0,
        });
        let rgba: Rgba = wild.into();
        assert_eq!((rgba.r, rgba.g, rgba.b, rgba.a), (1.0, 0.0, 0.0, 1.0));
    }

    #[test]
    fn anchor_and_baseline_math_matches_spike_decoding() {
        // parity: spec/spikes/mermaid-gpui.md §3 — start/middle/end
        // against shaped width; alphabetic anchor_y is the baseline,
        // central/middle anchor_y is the center line.
        assert_eq!(anchor_x(DrawTextAnchor::Start, 100.0, 40.0), 100.0);
        assert_eq!(anchor_x(DrawTextAnchor::Middle, 100.0, 40.0), 80.0);
        assert_eq!(anchor_x(DrawTextAnchor::End, 100.0, 40.0), 60.0);
        assert_eq!(
            baseline_y(DrawTextBaseline::Alphabetic, 97.0, 12.0, 3.0),
            97.0
        );
        // central: 32.5 + (ascent-descent)/2 = 32.5 + 4.5.
        assert_eq!(baseline_y(DrawTextBaseline::Central, 32.5, 12.0, 3.0), 37.0);
        assert_eq!(baseline_y(DrawTextBaseline::Middle, 96.0, 12.0, 3.0), 100.5);
    }

    // parity: batch PZ — the stage box is the plan viewBox size;
    // degenerate viewBoxes report (0, 0) for fit_zoom_for's guard.
    #[test]
    fn replay_box_size_reports_viewbox_size() {
        let plan = plan_draw_list(&typed_fixture());
        assert_eq!(replay_box_size(&plan), (400.0, 200.0));
        let mut degenerate = plan.clone();
        degenerate.view_box = [0.0, 0.0, 0.0, 200.0];
        assert_eq!(replay_box_size(&degenerate), (0.0, 0.0));
    }

    // parity: batch PZWIRE — the plugin click guard: a valid plan
    // yields a stage-open request carrying the viewBox size as the
    // stage box; a degenerate plan yields None (no click target, no
    // stage). The click dispatch itself is GPUI `on_click` (no
    // headless window harness exists in lh-app tests to drive it).
    // Oracle: `session-overlay.tsx:161` box + `:118-130` overlay.
    #[test]
    fn stage_open_request_carries_box_and_rejects_degenerate() {
        use std::sync::Arc;

        use super::stage_open_request;
        use crate::stage::{StageContent, StageOpen};
        use lh_core::pan_zoom::Size;

        let plan = Arc::new(plan_draw_list(&typed_fixture()));
        let font: gpui_kit::SharedString = "Inter".into();
        let request = stage_open_request(&plan, font.clone())
            .expect("valid viewBox must produce a stage request");
        assert_eq!(request.box_size, Size { w: 400.0, h: 200.0 });
        match &request.content {
            StageContent::Diagram {
                plan: p,
                prose_font,
            } => {
                assert_eq!(replay_box_size(p), (400.0, 200.0));
                assert_eq!(&**prose_font, "Inter");
            }
        }

        let mut degenerate = (*plan).clone();
        degenerate.view_box = [0.0, 0.0, 0.0, 200.0];
        assert!(stage_open_request(&Arc::new(degenerate), font.clone()).is_none());

        // Open-state transition: valid request opens an unsettled
        // stage at the request box; measured bounds then fit it
        // (ResizeObserver -> refit, session-overlay.tsx:175-180).
        let mut open = StageOpen::from_request(request).expect("valid request opens");
        assert_eq!(open.viewport.box_size(), Size { w: 400.0, h: 200.0 });
        assert!(!open.viewport.settled());
        {
            let mut slot = open.bounds.lock().unwrap();
            assert!(slot.record(10.0, 20.0, 400.0, 300.0));
        }
        assert!(open.sync_size());
        assert!(open.viewport.settled());
        assert!(open.viewport.at_floor());
        assert!(!open.sync_size());

        // Degenerate request bypassing the constructor is refused.
        let bad = crate::stage::StageOpenRequest {
            content: StageContent::Diagram {
                plan: plan.clone(),
                prose_font: font,
            },
            box_size: Size { w: 0.0, h: 200.0 },
        };
        assert!(StageOpen::from_request(bad).is_none());
    }

    #[test]
    fn plan_covers_every_item_kind_and_builds_paths() {
        // parity: spec/spikes/mermaid-gpui.md §1 item table + §2 probe
        // (eager PathBuilder::build over the parsed payload, no window).
        let plan = plan_draw_list(&typed_fixture());
        assert_eq!(plan.view_box, [-10.0, -5.0, 400.0, 200.0]);
        assert!(plan.canvas.is_some());
        // 6 path-like ops (rect, circle, ellipse, polygon, path,
        // windowedPath) + 1 text + 2 textRuns runs + 1 fx rect + 1 fx text.
        let path_ops = plan
            .ops
            .iter()
            .filter(|op| matches!(op, PlannedOp::Path { .. }))
            .count();
        let text_ops = plan
            .ops
            .iter()
            .filter(|op| matches!(op, PlannedOp::Text { .. }))
            .count();
        assert_eq!(path_ops, 7, "ops: {:?}", plan.ops.len());
        assert_eq!(text_ops, 4);
        // windowedPath paints its shaft (window ignored, D102).
        let xf = identity_transform();
        let mut built = 0usize;
        for op in &plan.ops {
            if let PlannedOp::Path {
                cmds,
                paint,
                affine,
            } = op
            {
                built += build_paint(cmds, paint, &xf, affine).len();
            }
        }
        // rect fill+stroke=2, circle fill=1, ellipse stroke=1,
        // polygon fill+stroke=2, path stroke=1, windowed fill=1, fx rect fill=1.
        assert_eq!(built, 9);
        // Path commands survive 1:1 including arc/cubic (spike §1 census).
        let path_cmds: Vec<&Cmd> = plan
            .ops
            .iter()
            .filter_map(|op| match op {
                PlannedOp::Path { cmds, .. } => Some(cmds),
                _ => None,
            })
            .flat_map(|cmds| cmds.iter())
            .collect();
        assert!(path_cmds.iter().any(|c| matches!(c, Cmd::Cubic(..))));
        assert!(path_cmds.iter().any(|c| matches!(c, Cmd::Arc { .. })));
        assert!(path_cmds.iter().any(|c| matches!(c, Cmd::Quad(..))));
        assert!(path_cmds.iter().any(|c| matches!(c, Cmd::Close)));
    }

    #[test]
    fn group_transform_and_opacity_reach_plan() {
        // parity: spike §1 effects {transform, opacity, clip} + §5 —
        // transform applies per-point, opacity multiplies paint alpha,
        // clip is dropped (D102).
        let plan = plan_draw_list(&typed_fixture());
        let fx = plan.ops.last().expect("fx text op last");
        let PlannedOp::Text {
            affine, opacity, ..
        } = fx
        else {
            panic!("expected text op");
        };
        let affine = affine.expect("group affine carried");
        assert_eq!(affine.apply([1.0, 1.0]), [12.0, 23.0]);
        assert_eq!(*opacity, 0.5, "second group opacity effect carried to text");
        let fx_rect = plan
            .ops
            .iter()
            .rev()
            .find_map(|op| match op {
                PlannedOp::Path { paint, affine, .. } if affine.is_some() => Some(paint),
                _ => None,
            })
            .expect("fx rect op");
        let fill: Rgba = fx_rect.fill.expect("fx fill").into();
        assert_eq!(fill.a, 0.5, "group opacity 0.5 multiplies alpha");
        assert_eq!(fill.r, 1.0);
        let _ = caches(); // caches construct without a window (sanity)
    }

    #[test]
    fn adversarial_payloads_skip_or_reject_without_panicking() {
        // parity: spike §5 risks + §9.1 — unknown item kinds are rejected
        // fail-closed by DrawList::from_json validation (typed error card
        // upstream), never a panic; reachable no-paint/empty-text ops are
        // skipped by the planner.
        let mut bad = every_kind_fixture();
        bad["groups"][0]["items"]
            .as_array_mut()
            .expect("items array")
            .push(json!({"kind": "mysteryKind", "paint": null}));
        assert!(
            DrawList::from_json(&bad.to_string()).is_err(),
            "unknown kind must fail from_json validation"
        );
        // No-paint path + empty text inside a *valid* payload: planner skips both.
        let mut sparse = every_kind_fixture();
        sparse["groups"][0]["items"] = json!([
            {"kind": "path",
             "commands": [{"op": "moveTo", "end": [0.0, 0.0]}, {"op": "lineTo", "end": [10.0, 0.0]}],
             "paint": {"fill": null, "stroke": null},
             "startMarker": null, "endMarker": null},
            {"kind": "text", "text": "", "position": [0.0, 0.0], "dy": 0.0,
             "anchor": "start", "baseline": "alphabetic",
             "style": {"families": [], "size": 12.0, "style": "normal",
                       "fill": {"red": 0.0, "green": 0.0, "blue": 0.0, "alpha": 1.0}},
             "reservedBounds": null}
        ]);
        sparse["groups"][1]["items"] = json!([]);
        let plan = plan_draw_list(&DrawList::from_json(&sparse.to_string()).expect("valid"));
        assert!(
            plan.ops.is_empty(),
            "no-paint/empty ops skipped: {:?}",
            plan.ops
        );
    }

    #[test]
    fn font_mapping_is_prose_first_with_item_weight_and_style() {
        // parity: spike §3 — prose family first, named stack as fallbacks,
        // weight/style from the item (700 italic in the fixture).
        let plan = plan_draw_list(&typed_fixture());
        let text_op = plan.ops.iter().find_map(|op| match op {
            PlannedOp::Text { style, .. } => Some(style),
            _ => None,
        });
        let style: &DrawTextStyle = text_op.expect("text style present");
        let f = font_for_style(style, "Test Prose");
        assert_eq!(f.family.as_ref(), "Test Prose");
        assert_eq!(f.weight, FontWeight(700.0));
        assert_eq!(f.style, FontStyle::Italic);
        assert!(f.fallbacks.is_some(), "named stack retained as fallbacks");
        // Generic-only stack + empty prose falls back to the system font.
        let generic_only = DrawTextStyle {
            families: vec![],
            size: 12.0,
            weight: None,
            style: DrawFontStyle::Normal,
            fill: DrawColor {
                red: 0.0,
                green: 0.0,
                blue: 0.0,
                alpha: 1.0,
            },
        };
        let f = font_for_style(&generic_only, "");
        assert_eq!(f.family.as_ref(), ".SystemUIFont");
        assert_eq!(f.weight, FontWeight(400.0));
        assert_eq!(f.style, FontStyle::Normal);
    }

    #[test]
    fn fence_closed_detection() {
        assert!(fence_is_closed(Some("```mermaid\nA --> B\n```")));
        assert!(fence_is_closed(Some("~~~mermaid\nA --> B\n~~~")));
        assert!(!fence_is_closed(Some("```mermaid\nA --> B")));
        assert!(!fence_is_closed(Some("```\npartial")));
        // Unknown shapes / unavailable source delegate to the wrapper gate.
        assert!(fence_is_closed(Some("not a fence")));
        assert!(fence_is_closed(None));
        assert!(fence_is_closed(Some("")));
    }

    #[test]
    fn holder_cap_and_hex_and_buckets() {
        // parity: spike §2 — flowchart vb 897.44/16 = 56.09em holder.
        assert!((holder_cap_px(56.09, 16.0) - 897.44).abs() < 0.1);
        assert_eq!(holder_cap_px(0.0, 16.0), 1.0);
        assert_eq!(holder_cap_px(f64::NAN, 16.0), 1.0);
        assert_eq!(holder_cap_px(20.0, f32::NAN), 320.0); // prose falls back to 16
        let white: Hsla = Rgba {
            r: 1.0,
            g: 1.0,
            b: 1.0,
            a: 1.0,
        }
        .into();
        assert_eq!(hsla_to_hex(white), "#ffffff");
        let slate = draw_color_to_hsla(DrawColor {
            red: 68.0,
            green: 85.0,
            blue: 102.0,
            alpha: 1.0,
        });
        assert_eq!(hsla_to_hex(slate), "#445566");
        assert_eq!(dpr_bucket(1.33), 1.25);
        assert_eq!(dpr_bucket(f32::NAN), 1.0);
        assert_eq!(fnv1a(b"x"), fnv1a(b"x"));
        assert_ne!(fnv1a(b"x"), fnv1a(b"y"));
        // Raster key distinguishes svg/theme/pixels/dpr (spike §6).
        let base = raster_key("<svg/>", "theme-a", 100, 50, 1.0);
        assert_eq!(base, raster_key("<svg/>", "theme-a", 100, 50, 1.0));
        assert_ne!(base, raster_key("<svg>x</svg>", "theme-a", 100, 50, 1.0));
        assert_ne!(base, raster_key("<svg/>", "theme-b", 100, 50, 1.0));
        assert_ne!(base, raster_key("<svg/>", "theme-a", 200, 100, 2.0));
    }

    #[test]
    fn affine_scale_and_identity() {
        let scaled = Affine {
            cols: [[2.0, 0.0], [0.0, 3.0]],
            trans: [10.0, 20.0],
        };
        assert!((scaled.scale() - 6.0f64.sqrt()).abs() < 1e-9);
        let rot = Affine {
            cols: [[0.0, 1.0], [-1.0, 0.0]],
            trans: [0.0, 0.0],
        };
        assert_eq!(rot.scale(), 1.0);
        assert_eq!(rot.apply([1.0, 0.0]), [0.0, 1.0]);
    }

    fn test_snapshot() -> std::sync::Arc<MermaidThemeSnapshot> {
        let ink: Hsla = Rgba {
            r: 0.1,
            g: 0.1,
            b: 0.1,
            a: 1.0,
        }
        .into();
        std::sync::Arc::new(MermaidThemeSnapshot {
            prose_size: 16.0,
            prose_font: "Inter".into(),
            mono_font: "monospace".into(),
            mermaid_theme: lh_ui_mermaid::MermaidTheme::default(),
            fg: ink,
            muted: ink,
            border: ink,
            surface: ink,
            error: ink,
        })
    }

    // parity: D105 — oracle Retry bumps the attempt and re-executes the
    // render (md-blocks.tsx:149,153-158,176); the wrapper cache stores
    // deterministic failures (cache.rs:11-13), so a retry must bypass it
    // and memoize once per (source, attempt). The click dispatch itself
    // is GPUI `on_click` (no headless window harness in lh-app tests —
    // stage_open_request precedent above), so the bypass/memoize/lookup
    // mechanics are pinned here instead.
    #[test]
    fn retry_bypasses_wrapper_cache_and_memoizes_per_attempt() {
        use std::sync::Arc;

        let snapshot = test_snapshot();
        let caches = caches();
        let bad = "not a diagram @@@\nA --> B";
        let good = "flowchart LR\nA --> B";

        // Attempt 0: normal cached path stores the deterministic failure.
        let first = claim_node(bad, true, &snapshot, &caches, 0);
        assert!(
            matches!(&*first, MermaidNodeData::Error(_)),
            "bad source must error at attempt 0"
        );
        assert_eq!(caches.mermaid.len(), 1, "attempt 0 caches the outcome");

        // Attempt 1: fresh uncached re-render; the wrapper cache is
        // neither read for the verdict (same Arc would come back) nor
        // written (len unchanged), and the result memoizes per attempt.
        let retry1 = retry_node_data(&caches, &snapshot, bad, 1);
        assert!(matches!(&*retry1, MermaidNodeData::Error(_)));
        assert_eq!(
            caches.mermaid.len(),
            1,
            "retry must bypass the wrapper cache entirely"
        );
        let retry1_again = retry_node_data(&caches, &snapshot, bad, 1);
        assert!(
            Arc::ptr_eq(&retry1, &retry1_again),
            "same (source, attempt) reuses the memoized re-render"
        );
        let retry2 = retry_node_data(&caches, &snapshot, bad, 2);
        assert!(
            !Arc::ptr_eq(&retry1, &retry2),
            "a new attempt re-renders fresh"
        );

        // Parse-time claim at attempt > 0 lands on the same retry path.
        let claimed = claim_node(bad, true, &snapshot, &caches, 1);
        assert!(Arc::ptr_eq(&claimed, &retry1));
        // A good source renders through the retry path too.
        let rendered = claim_node(good, true, &snapshot, &caches, 1);
        assert!(
            matches!(&*rendered, MermaidNodeData::Rendered(..)),
            "good source must render at attempt 1"
        );
        // Source-hash identity: stable, and distinct across sources.
        assert_eq!(source_hash(bad), source_hash(bad));
        assert_ne!(source_hash(bad), source_hash(good));
    }

    #[test]
    fn retry_snapshot_lookup_keys_attempts_and_expansion_by_source() {
        use std::collections::{HashMap, HashSet};
        use std::sync::Arc;

        let retried = "flowchart LR\nbad ^^^\nA --> B";
        let expanded = "flowchart LR\nA --> B";
        let retry_cb: super::MermaidRetryCallback = Arc::new(|_, _| {});
        let toggle_cb: super::MermaidSourceToggleCallback = Arc::new(|_, _| {});
        let plugin = mermaid_plugin(test_snapshot())
            .with_retry(retry_cb, HashMap::from([(source_hash(retried), 3)]))
            .with_source_toggle(toggle_cb, HashSet::from([source_hash(expanded)]));
        assert_eq!(plugin.attempt_for(retried), 3);
        assert_eq!(plugin.attempt_for(expanded), 0, "untouched source: no retry");
        assert!(plugin.is_source_expanded(expanded));
        assert!(!plugin.is_source_expanded(retried));
        assert!(plugin.retry.is_some(), "Retry enabled only with a callback");
    }

    // parity: D105 render-safety fix — snapshots/bumps go through the
    // shared slot (registered as a gpui Global), never a view-entity
    // read during render. Pin the slot mechanics the getters and click
    // callbacks compose: bump counts per hash, toggle flips membership,
    // snapshots clone exactly what a later plugin instance would see.
    #[test]
    fn retry_slot_bump_toggle_snapshot_roundtrip() {
        use std::collections::{HashMap, HashSet};

        let slot = new_retry_slot();
        let a = source_hash("flowchart LR\nA --> B");
        let b = source_hash("flowchart LR\nC --> D");
        assert!(retry_attempts_snapshot(&slot).is_empty());
        assert!(retry_expanded_snapshot(&slot).is_empty());

        bump_retry_attempt(&slot, a);
        bump_retry_attempt(&slot, a);
        bump_retry_attempt(&slot, b);
        assert_eq!(
            retry_attempts_snapshot(&slot),
            HashMap::from([(a, 2), (b, 1)]),
            "attempts accumulate per source hash (oracle setAttempt)"
        );

        toggle_retry_expanded(&slot, a);
        assert_eq!(retry_expanded_snapshot(&slot), HashSet::from([a]));
        toggle_retry_expanded(&slot, a);
        assert!(
            retry_expanded_snapshot(&slot).is_empty(),
            "second toggle collapses again (oracle <details>)"
        );
        // Attempts are untouched by disclosure toggles.
        assert_eq!(retry_attempts_snapshot(&slot).len(), 2);
    }

    /// Measured replay-exposure census (D100/D102/D106 re-check): counts
    /// over the in-tree corpus battery (contract.rs sources + spike
    /// shapes: TeX, CJK, ER, gantt, pie, outlined families) of the
    /// DrawList features GPUI replay cannot honor exactly — `textLength`
    /// on multi-run items (D106 force-width is single-run only), clips
    /// of every kind (D102: no clip-path primitive), and rotated/sheared
    /// group transforms carrying text (D106 anchor-only). D100 proxy:
    /// text items with a layout `reserved_bounds` (the fixed boxes GPUI
    /// re-shapes into). Rotation = a transform column with a nonzero
    /// off-diagonal (pure axis-aligned scale/translate is exact).
    #[derive(Debug, Default, PartialEq, Eq)]
    struct ExposureCounts {
        diagrams: usize,
        draw_list_diagrams: usize,
        outlined_diagrams: usize,
        error_diagrams: usize,
        text_items: usize,
        text_with_reserved_bounds: usize,
        text_length_items: usize,
        text_length_multi_run: usize,
        diagrams_with_text_length: usize,
        group_clips: usize,
        path_clip_items: usize,
        windowed_items: usize,
        edge_layer_clip_slots: usize,
        edge_layer_rows: usize,
        diagrams_with_clips: usize,
        transformed_groups: usize,
        transformed_groups_with_text: usize,
        transformed_text_groups_scaled: usize,
        rotated_groups: usize,
        rotated_groups_with_text: usize,
        diagrams_with_rotated_groups: usize,
    }

    fn exposure_counts(dl: &DrawList, counts: &mut ExposureCounts) {
        use lh_ui_mermaid::draw_list::DrawItem;

        counts.draw_list_diagrams += 1;
        let mut has_text_length = false;
        let mut has_clip = false;
        let mut has_rotated = false;
        for group in dl.groups() {
            let effects = group.effects;
            if effects.and_then(|e| e.clip).is_some() {
                counts.group_clips += 1;
                has_clip = true;
            }
            let group_has_text = group
                .items
                .iter()
                .any(|i| matches!(i, DrawItem::Text(_) | DrawItem::TextRuns(_)));
            if let Some(t) = effects.and_then(|e| e.transform) {
                counts.transformed_groups += 1;
                if group_has_text {
                    counts.transformed_groups_with_text += 1;
                    // Replay maps the anchor per-point but shapes glyphs at
                    // `style.size × holder scale` — a group column length
                    // other than 1 would scale the oracle's glyphs.
                    let [[xx, xy], [yx, yy]] = t.columns;
                    let len0 = (xx * xx + xy * xy).sqrt();
                    let len1 = (yx * yx + yy * yy).sqrt();
                    if (len0 - 1.0).abs() > 1e-9 || (len1 - 1.0).abs() > 1e-9 {
                        counts.transformed_text_groups_scaled += 1;
                    }
                }
                let [[_, xy], [yx, _]] = t.columns;
                if xy != 0.0 || yx != 0.0 {
                    counts.rotated_groups += 1;
                    has_rotated = true;
                    if group_has_text {
                        counts.rotated_groups_with_text += 1;
                    }
                }
            }
            for item in &group.items {
                match item {
                    DrawItem::Text(text) => {
                        counts.text_items += 1;
                        if text.reserved_bounds.is_some() {
                            counts.text_with_reserved_bounds += 1;
                        }
                    }
                    DrawItem::TextRuns(runs) => {
                        counts.text_items += 1;
                        if runs.reserved_bounds.is_some() {
                            counts.text_with_reserved_bounds += 1;
                        }
                        if runs.text_length.is_some() {
                            counts.text_length_items += 1;
                            has_text_length = true;
                            if runs.runs.len() > 1 {
                                counts.text_length_multi_run += 1;
                            }
                        }
                    }
                    DrawItem::Path(path) => {
                        if !path.clips.is_empty() {
                            counts.path_clip_items += 1;
                            has_clip = true;
                        }
                    }
                    DrawItem::WindowedPath { path, .. } => {
                        counts.windowed_items += 1;
                        has_clip = true;
                        if !path.clips.is_empty() {
                            counts.path_clip_items += 1;
                        }
                    }
                    _ => {}
                }
            }
        }
        let layers = dl.edge_layers();
        counts.edge_layer_clip_slots += layers.clips.iter().filter(|c| c.is_some()).count();
        counts.edge_layer_rows += layers.paths.iter().map(Vec::len).sum::<usize>();
        if !layers.clips.is_empty() || !layers.paths.is_empty() {
            has_clip = true;
        }
        if has_text_length {
            counts.diagrams_with_text_length += 1;
        }
        if has_clip {
            counts.diagrams_with_clips += 1;
        }
        if has_rotated {
            counts.diagrams_with_rotated_groups += 1;
        }
    }

    // parity: D100/D102/D106 exposure over the in-tree corpus (contract.rs
    // sources; spec/spikes/mermaid-gpui.md §3/§5 probe census was
    // 2 math clips / 0 windowed / textLength null / transforms null over
    // 3 payloads). Numbers pinned when measured — a jump here means the
    // corresponding deviation grew and must be re-worded.
    #[test]
    fn corpus_exposure_counts() {
        use lh_ui_mermaid::{RenderContext, RenderOutcome, RenderRoute};

        let battery: &[(&str, &str)] = &[
            ("flowchart-lr", "flowchart LR\nA[Start] --> B[Done]\nB --> C{Cond}\nC --> D[End]"),
            ("flowchart-td-vis", "flowchart TD\n    A[Start] --> B{Math ok?}\n    B -->|yes| C[Render block]\n    B -->|no| D[Fallback text]\n    C --> E[Done]"),
            ("sequence", "sequenceDiagram\nAlice->>Bob: Hello\nBob-->>Alice: Hi"),
            ("class", "classDiagram\nclass Animal\nAnimal : +int age\nclass Dog\nAnimal <|-- Dog"),
            ("state", "stateDiagram-v2\n[*] --> Still\nStill --> [*]"),
            ("er", "erDiagram\nCUSTOMER ||--o{ ORDER : places\nORDER ||--|{ ITEM : contains"),
            ("tex", "flowchart LR\nA[\"$$\\frac{a}{b}$$\"] --> B"),
            ("cjk", "flowchart LR\nA[\"漢字漢字 🎉 emoji\"] --> B"),
            ("gantt", "gantt\ntitle A\n    dateFormat YYYY-MM-DD\n    section S\n    Task a1, 2024-01-01, 30d"),
            ("pie", "pie title Pets\n    \"Dogs\" : 386\n    \"Cats\" : 85"),
            ("mindmap", "mindmap\n  root((mind))\n    A\n    B"),
            ("block", "block-beta\ncolumns 2\nA B\nC D"),
            ("sankey", "sankey-beta\nA,B,10\nB,C,5"),
        ];
        let theme = lh_ui_mermaid::MermaidTheme::default();
        let ctx = RenderContext::default();
        let mut counts = ExposureCounts::default();
        for (name, source) in battery {
            counts.diagrams += 1;
            match lh_ui_mermaid::render(source, &theme, &ctx) {
                RenderOutcome::Rendered(r) => match (&r.route, &r.draw_list_typed) {
                    (RenderRoute::DrawList, Some(dl)) => exposure_counts(dl, &mut counts),
                    _ => counts.outlined_diagrams += 1,
                },
                RenderOutcome::Error(_) => {
                    counts.error_diagrams += 1;
                    println!("exposure battery: {name} errored");
                }
                RenderOutcome::IncompleteFence { .. } => {
                    counts.error_diagrams += 1;
                    println!("exposure battery: {name} incomplete");
                }
            }
        }
        println!("exposure counts: {counts:?}");
        assert_eq!(
            counts,
            ExposureCounts {
                diagrams: 13,
                draw_list_diagrams: 9,
                outlined_diagrams: 3,
                error_diagrams: 1,
                text_items: 34,
                text_with_reserved_bounds: 25,
                text_length_items: 0,
                text_length_multi_run: 0,
                diagrams_with_text_length: 0,
                group_clips: 1,
                path_clip_items: 22,
                windowed_items: 5,
                edge_layer_clip_slots: 0,
                edge_layer_rows: 0,
                diagrams_with_clips: 8,
                transformed_groups: 11,
                transformed_groups_with_text: 6,
                transformed_text_groups_scaled: 0,
                rotated_groups: 0,
                rotated_groups_with_text: 0,
                diagrams_with_rotated_groups: 0,
            },
            "D100/D102/D106 exposure census drifted — re-measure and re-word deviations"
        );
    }
}
