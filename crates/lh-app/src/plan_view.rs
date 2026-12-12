//! Plan DAG GPUI rendering: the paint plan built over the bit-exact
//! `lh_core::plan_layout` geometry, replayed on a GPUI `canvas` in the
//! mermaid-plugin idiom (`PathBuilder` paths + `TextSystem::shape_line`
//! text, `crates/lh-app/src/mermaid_plugin.rs`).
//!
//! Oracle: `components/plan-block.tsx` (`PlanDiagram` :307-504, inline
//! `PlanBlock` :515-547, popup `PlanPopup` :592-831) over
//! `components/plan-layout.ts` (`blockLayout`, `edgePathD`, arrowhead
//! geometry). Spec: 06 §3.3 #3.
//!
//! Measure law: the oracle production (browser) path re-measures with
//! the real font after mount (`usePlanLayout`, `plan-block.tsx:190-246`:
//! `chartMeasure` lays out the first/server render at :205, the probe
//! measure replaces it at :214/:243). The GPUI analog is
//! [`GpuiLabelMeasure`] over `WindowTextSystem::shape_line` at the
//! label size/weight of the oracle probe (`text-xs font-medium`,
//! `plan-block.tsx:58-59`); `CHART_MEASURE` remains the deterministic
//! stand-in for tests (spec 06 §3.3 #3, `plan-layout.ts:78-109`).
//!
//! Inline vs popup styling is the oracle's own split: the in-chat
//! block is monochrome (`PlanBlock` passes `monochrome`,
//! `plan-block.tsx:541`; `MONO_BOX`/`MONO_TEXT` :297-298, no glow
//! :449), while the popup carries the status language (visited /
//! current / upcoming boxes + text and the current-node glow,
//! :277-292, :408-413, :472-486).

use std::collections::HashMap;
use std::sync::{Arc, OnceLock};

use gpui_kit::*;
use lh_core::pan_zoom::Size;
use lh_core::plan::{PlanEdge, PlanNode, PlanNodeStatus};
use lh_core::plan_layout::{
    block_layout, LabelMeasure, LayoutPoint, NodeBox, PlanLayout, ARROW_HEAD, GLOW_MARGIN,
    GLOW_REACH, GRAPH_PAD, HEAD_SCALE, POPUP_PAD, STROKE_W,
};
use lh_server::{PlanBlockView, SessionView, ViewItem};

use crate::stage::{bounds_snapshot, new_bounds_slot, StageBoundsSlot, StageViewport};
use crate::theme::{LhTheme, TEXT_XS};

// ─── Status tokens ────────────────────────────────────────────────────────────

/// One theme ink a plan paint item resolves through [`LhTheme`] at
/// element-build time. Pure so the status mapping is testable without
/// a window or theme.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Ink {
    /// `fill-background/50` (24% check: oracle `BOX.visited/current`).
    Background50,
    /// `fill-card` (oracle upcoming box + the monochrome box).
    Card,
    /// `stroke-border` / dim arrow fill (oracle upcoming + dim edges).
    Border,
    /// `stroke-line-strong` / `fill-line-strong` (status text visited/current).
    LineStrong,
    /// `fill-foreground` (monochrome text).
    Foreground,
    /// `fill-muted-foreground/80` (upcoming text).
    MutedForeground80,
}

/// Resolve an [`Ink`] token against the live theme. Oracle classes:
/// `plan-block.tsx:277-298` (`BOX`, `TEXT`, `MONO_BOX`, `MONO_TEXT`).
pub fn ink_color(lh: &LhTheme, ink: Ink) -> Hsla {
    match ink {
        Ink::Background50 => lh.background.opacity(0.5),
        Ink::Card => lh.surface,
        Ink::Border => lh.border,
        Ink::LineStrong => lh.lh_line_strong,
        Ink::Foreground => lh.text,
        Ink::MutedForeground80 => lh.text_muted.opacity(0.8),
    }
}

/// Parse a frozen snapshot status string. Unknown values fall back to
/// upcoming, exactly like the oracle's `statusMap.get(id) ?? "upcoming"`
/// (`plan-block.tsx:518`).
/// parity: learnharness/components/plan-block.tsx:518 — spec 06 §3.3 #3
pub fn plan_node_status(raw: &str) -> PlanNodeStatus {
    match raw {
        "current" => PlanNodeStatus::Current,
        "visited" => PlanNodeStatus::Visited,
        _ => PlanNodeStatus::Upcoming,
    }
}

/// The box fill / stroke, text ink and text weight for one status.
/// TS: `BOX`/`TEXT`/`MONO_BOX`/`MONO_TEXT` in
/// `components/plan-block.tsx:277-298` (current is the only medium
/// weight, :290 — the probe measures at medium so boxes fit every
/// status, :53-59).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct NodeTokens {
    pub fill: Ink,
    pub stroke: Ink,
    pub text: Ink,
    pub medium: bool,
}

pub fn node_tokens(status: PlanNodeStatus, monochrome: bool) -> NodeTokens {
    if monochrome {
        return NodeTokens {
            fill: Ink::Card,
            stroke: Ink::LineStrong,
            text: Ink::Foreground,
            medium: false,
        };
    }
    match status {
        PlanNodeStatus::Visited | PlanNodeStatus::Current => NodeTokens {
            fill: Ink::Background50,
            stroke: Ink::LineStrong,
            text: Ink::LineStrong,
            medium: status == PlanNodeStatus::Current,
        },
        PlanNodeStatus::Upcoming => NodeTokens {
            fill: Ink::Card,
            stroke: Ink::Border,
            text: Ink::MutedForeground80,
            medium: false,
        },
    }
}

/// An edge is dim only when NOT monochrome and either end is upcoming
/// (both ends must be covered for the strong ink).
/// parity: learnharness/components/plan-block.tsx:434-436 — spec 06 §3.3 #3
pub fn edge_dim(from: PlanNodeStatus, to: PlanNodeStatus, monochrome: bool) -> bool {
    !monochrome && (from == PlanNodeStatus::Upcoming || to == PlanNodeStatus::Upcoming)
}

// ─── Path parsing (edge_path_d + ARROW_HEAD) ─────────────────────────────────

/// One segment of an SVG path string in layout coordinates. The
/// `edge_path_d` output alphabet is `M`/`L`/`C` (d3 `curveBasis`,
/// `plan-layout.ts:318-321`); the baked arrowhead glyph adds `Z`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum PathSeg {
    MoveTo(LayoutPoint),
    LineTo(LayoutPoint),
    Cubic {
        c1: LayoutPoint,
        c2: LayoutPoint,
        end: LayoutPoint,
    },
    Close,
}

#[derive(Debug, Clone, Copy, PartialEq)]
enum PathTok {
    Cmd(char),
    Num(f64),
}

fn tokenize_path(d: &str) -> Vec<PathTok> {
    let chars: Vec<char> = d.chars().collect();
    let mut toks = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if ch.is_ascii_alphabetic() {
            toks.push(PathTok::Cmd(ch));
            i += 1;
            continue;
        }
        if ch == '-' || ch.is_ascii_digit() || ch == '.' {
            let start = i;
            if ch == '-' {
                i += 1;
            }
            let mut seen_dot = false;
            while i < chars.len() {
                let c = chars[i];
                if c.is_ascii_digit() {
                    i += 1;
                } else if c == '.' && !seen_dot {
                    seen_dot = true;
                    i += 1;
                } else {
                    break;
                }
            }
            if i > start {
                let text: String = chars[start..i].iter().collect();
                if let Ok(n) = text.parse::<f64>() {
                    toks.push(PathTok::Num(n));
                }
            }
            continue;
        }
        i += 1; // separators: ',', whitespace
    }
    toks
}

/// Deterministic parse of an `M`/`L`/`C`/`Z` path string into segments.
/// Implicit repeats follow SVG rules (a second coordinate pair after
/// `M` is a line; repeated groups after `C`/`L` repeat the command).
/// Malformed or truncated tails stop the parse — callers treat a
/// partial segment list as "draw what parsed", never panic.
pub fn parse_path_d(d: &str) -> Vec<PathSeg> {
    let toks = tokenize_path(d);
    let take = |toks: &[PathTok], i: &mut usize, n: usize| -> Option<Vec<f64>> {
        let mut out = Vec::with_capacity(n);
        for _ in 0..n {
            match toks.get(*i) {
                Some(PathTok::Num(v)) => {
                    out.push(*v);
                    *i += 1;
                }
                _ => return None,
            }
        }
        Some(out)
    };
    let pt = |v: &[f64]| LayoutPoint { x: v[0], y: v[1] };

    let mut segs = Vec::new();
    let mut i = 0;
    let mut cmd: Option<char> = None;
    let mut moved = false;
    'outer: while i < toks.len() {
        if let PathTok::Cmd(c) = toks[i] {
            cmd = Some(c);
            i += 1;
            if c == 'Z' || c == 'z' {
                segs.push(PathSeg::Close);
                continue;
            }
        }
        match cmd {
            Some('M') | Some('m') => {
                let Some(v) = take(&toks, &mut i, 2) else {
                    break 'outer;
                };
                if moved {
                    segs.push(PathSeg::LineTo(pt(&v)));
                } else {
                    segs.push(PathSeg::MoveTo(pt(&v)));
                    moved = true;
                }
            }
            Some('L') | Some('l') => {
                let Some(v) = take(&toks, &mut i, 2) else {
                    break 'outer;
                };
                segs.push(PathSeg::LineTo(pt(&v)));
            }
            Some('C') | Some('c') => {
                let Some(v) = take(&toks, &mut i, 6) else {
                    break 'outer;
                };
                segs.push(PathSeg::Cubic {
                    c1: pt(&v[0..2]),
                    c2: pt(&v[2..4]),
                    end: pt(&v[4..6]),
                });
            }
            _ => break 'outer,
        }
    }
    segs
}

/// The current point after walking segments (the subpath start after a
/// `Close`), plus the end tangent direction for arrowhead placement.
fn end_geometry(segs: &[PathSeg]) -> (Option<LayoutPoint>, Option<LayoutPoint>) {
    let mut cur: Option<LayoutPoint> = None;
    let mut subpath_start: Option<LayoutPoint> = None;
    let mut tangent_from: Option<LayoutPoint> = None;
    for seg in segs {
        match *seg {
            PathSeg::MoveTo(p) => {
                cur = Some(p);
                subpath_start = Some(p);
                tangent_from = None;
            }
            PathSeg::LineTo(p) => {
                tangent_from = cur;
                cur = Some(p);
            }
            PathSeg::Cubic { c2, end, .. } => {
                tangent_from = Some(c2);
                cur = Some(end);
            }
            PathSeg::Close => {
                tangent_from = cur;
                cur = subpath_start;
            }
        }
    }
    (cur, tangent_from)
}

/// Entry angle (radians, screen coords with y down) of the final
/// segment — SVG `orient="auto"` on the arrowhead marker
/// (`plan-block.tsx:380-393`). A zero-length final segment falls back
/// to 0°, the SVG behavior the oracle documents at
/// `plan-layout.ts:401-404`.
pub fn end_tangent_angle(segs: &[PathSeg]) -> f64 {
    let (Some(end), Some(from)) = end_geometry(segs) else {
        return 0.0;
    };
    let dx = end.x - from.x;
    let dy = end.y - from.y;
    if dx == 0.0 && dy == 0.0 {
        0.0
    } else {
        dy.atan2(dx)
    }
}

/// The baked arrowhead glyph parsed once (oracle `ARROW_HEAD`,
/// `plan-block.tsx:267`).
fn arrow_glyph() -> &'static [PathSeg] {
    static GLYPH: OnceLock<Vec<PathSeg>> = OnceLock::new();
    GLYPH.get_or_init(|| parse_path_d(ARROW_HEAD))
}

/// Transform the glyph onto an edge end: the marker ref point
/// (27.2, 52) sits at the path endpoint (the notch mouth), scaled by
/// `HEAD_SCALE` and rotated to the entry angle, so the tip
/// (50.2, 52) lands `HEAD_TIP_OVERHANG` past the endpoint along the
/// approach — the oracle marker geometry (`plan-block.tsx:382-392`,
/// `plan-layout.ts:294-301`).
fn place_arrowhead(glyph: &[PathSeg], origin: LayoutPoint, angle: f64) -> Vec<PathSeg> {
    // marker refX/refY (plan-block.tsx:383-384).
    const REF_X: f64 = 27.2;
    const REF_Y: f64 = 52.0;
    let (sin, cos) = angle.sin_cos();
    let map = |p: LayoutPoint| {
        let dx = (p.x - REF_X) * HEAD_SCALE;
        let dy = (p.y - REF_Y) * HEAD_SCALE;
        LayoutPoint {
            x: origin.x + cos * dx - sin * dy,
            y: origin.y + sin * dx + cos * dy,
        }
    };
    glyph
        .iter()
        .map(|seg| match *seg {
            PathSeg::MoveTo(p) => PathSeg::MoveTo(map(p)),
            PathSeg::LineTo(p) => PathSeg::LineTo(map(p)),
            PathSeg::Cubic { c1, c2, end } => PathSeg::Cubic {
                c1: map(c1),
                c2: map(c2),
                end: map(end),
            },
            PathSeg::Close => PathSeg::Close,
        })
        .collect()
}

// ─── The paint plan ───────────────────────────────────────────────────────────

/// One node as the views hand it over: identity, title, frozen or
/// derived status.
#[derive(Debug, Clone, PartialEq)]
pub struct PlanNodeInput {
    pub id: String,
    pub title: String,
    pub status: PlanNodeStatus,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanPaintNode {
    pub id: String,
    pub bx: NodeBox,
    pub lines: Vec<String>,
    pub tokens: NodeTokens,
    pub glow: bool,
}

#[derive(Debug, Clone, PartialEq)]
pub struct PlanPaintEdge {
    pub from: String,
    pub to: String,
    pub segments: Vec<PathSeg>,
    pub arrow: Vec<PathSeg>,
    pub dim: bool,
}

/// Everything the canvas replay needs, in layout coordinates: node
/// boxes + wrapped lines, parsed edge cubics, placed arrowheads, and
/// the padded viewBox. Built from `lh_core::plan_layout::block_layout`
/// plus the exact per-edge `edge_path_d` strings the oracle renderer
/// builds (`plan-block.tsx:440`).
#[derive(Debug, Clone, PartialEq)]
pub struct PlanPaint {
    pub nodes: Vec<PlanPaintNode>,
    pub edges: Vec<PlanPaintEdge>,
    /// `[x, y, w, h]` including the surface pad, mirroring the oracle
    /// viewBox (`plan-block.tsx:353-364`).
    pub view_box: [f64; 4],
    /// Padded ink box (`layout.width/height + 2*pad`): the popup pan/
    /// zoom fit box (oracle `:624-627` with `POPUP_PAD`).
    pub box_w: f64,
    pub box_h: f64,
    pub font_size: f64,
    pub line_h: f64,
}

impl PlanPaint {
    /// Inline holder aspect (viewBox w/h) for the `aspect_ratio`
    /// wrapper; `None` for a degenerate box.
    pub fn aspect(&self) -> Option<f32> {
        let [_, _, w, h] = self.view_box;
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            Some((w / h) as f32)
        } else {
            None
        }
    }

    /// The inline holder height in px at the [`Self::inline_cap_px`]
    /// width (`cap / aspect`): the inline wrapper takes this as an
    /// explicit px height so the canvas child receives definite
    /// bounds on the first frame. An `aspect_ratio`-derived height is
    /// not definite for a percentage-height child in GPUI flex
    /// layout (the canvas then prepaints at zero height and
    /// `prepare_ops` returns empty — VIS wave-9 blank inline DAG);
    /// the stage/popup wrappers already size explicitly in px
    /// (`stage.rs` box × zoom, popup `w(px(..)).h(px(..))`).
    pub fn inline_holder_height_px(&self, text_cap: f32) -> f32 {
        let cap = self.inline_cap_px(text_cap);
        self.aspect()
            .map(|aspect| (cap / aspect).max(1.0))
            .unwrap_or(cap)
    }

    /// The inline width cap in px: the diagram fills the column but
    /// labels never scale past the text cap (oracle `textCap`,
    /// `plan-block.tsx:371`: `maxWidth = vbW * textCap / fontSize`).
    pub fn inline_cap_px(&self, text_cap: f32) -> f32 {
        let vb_w = self.view_box[2];
        let cap = if text_cap.is_finite() && text_cap > 0.0 && self.font_size > 0.0 {
            (vb_w * f64::from(text_cap) / self.font_size) as f32
        } else {
            vb_w as f32
        };
        if cap.is_finite() && cap > 0.0 {
            cap.max(1.0)
        } else {
            1.0
        }
    }
}

/// Build the paint plan for one surface. `pad` is the surface's
/// viewBox pad (`GRAPH_PAD` inline, `POPUP_PAD` popup — oracle
/// `plan-block.tsx:251,573`). Dangling edges draw nothing and nodes
/// without a laid-out box are skipped (oracle `plan-block.tsx:420-421`):
/// this never panics, including on cyclic or empty input (dagre lays
/// cycles out by breaking them; `block_layout` never fails).
pub fn build_plan_paint<M: LabelMeasure>(
    nodes: &[PlanNodeInput],
    edges: &[PlanEdge],
    measure: &M,
    monochrome: bool,
    glow_id: Option<&str>,
    pad: f64,
) -> PlanPaint {
    let core_nodes: Vec<PlanNode> = nodes
        .iter()
        .map(|n| PlanNode {
            id: n.id.clone(),
            title: n.title.clone(),
            summary: None,
        })
        .collect();
    let layout: PlanLayout = block_layout(&core_nodes, edges, measure);

    let status_of = |id: &str| -> PlanNodeStatus {
        nodes
            .iter()
            .find(|n| n.id == id)
            .map(|n| n.status)
            .unwrap_or(PlanNodeStatus::Upcoming)
    };

    let paint_nodes: Vec<PlanPaintNode> = nodes
        .iter()
        .filter_map(|n| {
            let bx = layout.node_box(&n.id).ok()?;
            let status = n.status;
            Some(PlanPaintNode {
                id: n.id.clone(),
                bx,
                lines: layout
                    .lines
                    .get(&n.id)
                    .cloned()
                    .unwrap_or_else(|| vec![n.title.clone()]),
                tokens: node_tokens(status, monochrome),
                glow: !monochrome && glow_id == Some(n.id.as_str()),
            })
        })
        .collect();

    let glyph = arrow_glyph();
    let mut paint_edges = Vec::new();
    for e in edges {
        let Ok(d) = layout.edge_path(&e.from, &e.to) else {
            continue; // dangling endpoints draw nothing (oracle :418-421)
        };
        let segments = parse_path_d(&d);
        if segments.is_empty() {
            continue;
        }
        let (end, _) = end_geometry(&segments);
        let Some(origin) = end else { continue };
        let angle = end_tangent_angle(&segments);
        paint_edges.push(PlanPaintEdge {
            from: e.from.clone(),
            to: e.to.clone(),
            arrow: place_arrowhead(glyph, origin, angle),
            segments,
            dim: edge_dim(status_of(&e.from), status_of(&e.to), monochrome),
        });
    }

    let w = layout.width.max(1.0);
    let h = layout.height.max(1.0);
    PlanPaint {
        nodes: paint_nodes,
        edges: paint_edges,
        view_box: [
            layout.origin_x - pad,
            layout.origin_y - pad,
            w + 2.0 * pad,
            h + 2.0 * pad,
        ],
        box_w: layout.width + 2.0 * pad,
        box_h: layout.height + 2.0 * pad,
        font_size: layout.font_size,
        line_h: layout.line_h,
    }
}

/// Inputs for the inline in-chat block from its frozen snapshot
/// (oracle `PlanBlock` data, `plan-block.tsx:515-547`).
pub fn inputs_from_block(block: &PlanBlockView) -> (Vec<PlanNodeInput>, Vec<PlanEdge>) {
    let nodes = block
        .nodes
        .iter()
        .map(|n| PlanNodeInput {
            id: n.id.clone(),
            title: n.title.clone(),
            status: plan_node_status(&n.status),
        })
        .collect();
    let edges = block
        .edges
        .iter()
        .map(|(from, to)| PlanEdge {
            from: from.clone(),
            to: to.clone(),
        })
        .collect();
    (nodes, edges)
}

/// Inputs for the live popup. The session view's tuple plan carries
/// no statuses (lh-server `view.rs:180-184` — the tuple shape cannot
/// express them yet, and it exposes no message stream for the
/// oracle's live derivation at `plan-block.tsx:594-598`), so statuses
/// and the glow id come from the latest frozen plan block in the
/// transcript by node id, unknown ids upcoming (oracle :518
/// fallback). Recorded as a deviation candidate in the wave report.
pub struct PopupPlanInputs {
    pub nodes: Vec<PlanNodeInput>,
    pub edges: Vec<PlanEdge>,
    pub glow_id: Option<String>,
}

pub fn popup_plan_inputs(view: &SessionView) -> PopupPlanInputs {
    let mut status_by_id: HashMap<String, PlanNodeStatus> = HashMap::new();
    let mut glow_id: Option<String> = None;
    if let Some(block) = view.items.iter().rev().find_map(|item| match item {
        ViewItem::Plan { block } => Some(block),
        _ => None,
    }) {
        for n in &block.nodes {
            status_by_id.insert(n.id.clone(), plan_node_status(&n.status));
        }
        glow_id = block.current.clone();
    }
    let nodes: Vec<PlanNodeInput> = view
        .plan_nodes
        .iter()
        .map(|(id, title)| PlanNodeInput {
            id: id.clone(),
            title: title.clone(),
            status: status_by_id
                .get(id)
                .copied()
                .unwrap_or(PlanNodeStatus::Upcoming),
        })
        .collect();
    if let Some(g) = &glow_id {
        if !nodes.iter().any(|n| &n.id == g) {
            glow_id = None;
        }
    }
    let edges = view
        .plan_edges
        .iter()
        .map(|(from, to)| PlanEdge {
            from: from.clone(),
            to: to.clone(),
        })
        .collect();
    PopupPlanInputs {
        nodes,
        edges,
        glow_id,
    }
}

// ─── GPUI real-font measure ───────────────────────────────────────────────────

/// The production measure: the browser probe's GPUI analog. Words
/// wrap greedily at the same `MAX_LINE_EM` cap `block_layout` passes
/// (`plan-layout.ts:196`); widths come from `shape_line` in the live
/// prose font at the label weight (`font-medium`, the heaviest any
/// status draws, `plan-block.tsx:53-59`). Words never split
/// (`plan-layout.ts:22`).
pub struct GpuiLabelMeasure {
    system: WindowTextSystem,
    font: Font,
    font_size: f64,
}

impl GpuiLabelMeasure {
    /// Build from the app text system (the window-less analog of the
    /// oracle's hidden probe SVG; spec 06 §3.3 #3 names
    /// `TextSystem::shape_line` for this measure).
    pub fn new(cx: &App, prose_font: &str) -> Self {
        let mut font = font(prose_font.to_string());
        font.weight = FontWeight::MEDIUM;
        Self {
            system: WindowTextSystem::new(cx.text_system().clone()),
            font,
            font_size: f64::from(TEXT_XS),
        }
    }

    fn shaped_width(&self, line: &str) -> f64 {
        if line.is_empty() {
            return 0.0;
        }
        // shape_line panics on newlines in debug builds; wrapped lines
        // never carry one, but stay defensive for direct width() calls.
        let clean: String = line
            .chars()
            .map(|c| if c == '\n' { ' ' } else { c })
            .collect();
        let run = TextRun {
            len: clean.len(),
            font: self.font.clone(),
            color: transparent_black(),
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let shaped = self
            .system
            .shape_line(clean.into(), px(self.font_size as f32), &[run], None);
        f64::from(f32::from(shaped.width()))
    }
}

impl LabelMeasure for GpuiLabelMeasure {
    fn lines(&self, title: &str, max_width: f64) -> Vec<String> {
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return vec![String::new()];
        }
        let mut lines: Vec<String> = Vec::new();
        for word in trimmed.split_whitespace() {
            let fits = lines
                .last()
                .is_some_and(|last| self.shaped_width(&format!("{last} {word}")) <= max_width);
            if fits {
                let joined = format!("{} {word}", lines.last().unwrap_or(&String::new()));
                if let Some(last) = lines.last_mut() {
                    *last = joined;
                }
            } else {
                lines.push(word.to_string());
            }
        }
        lines
    }

    fn width(&self, line: &str) -> f64 {
        self.shaped_width(line)
    }

    fn font_size(&self) -> f64 {
        self.font_size
    }
}

// ─── Popup card sizing (definite-height contract) ────────────────────────────

/// Popup card width in px (transcript.rs shell). The card's height
/// must be **definite** (`PLAN_POPUP_CARD_H`), not merely capped:
/// the body/viewport are `flex_1` chains whose only children are
/// absolutely positioned, so inside an auto-height card they collapse
/// to zero height — the measuring canvas then reports h=0,
/// `StageViewport::on_resize` never fits, `settled` stays false and
/// the settled-opacity gate hides the DAG forever (proven by VIS3
/// pointer-injection capture, 2026-12-11: header-only ~80px card).
pub const PLAN_POPUP_CARD_W: f32 = 640.0;
/// Popup card height in px (the pre-existing `max-h 560` shell size,
/// now also the definite height; capped by `max_h_full` against the
/// backdrop on short windows).
pub const PLAN_POPUP_CARD_H: f32 = 560.0;
/// Popup header row height in px (transcript.rs shell).
pub const PLAN_POPUP_HEADER_H: f32 = 52.0;
/// Popup body padding in px on every side (`p_3` in transcript.rs).
pub const PLAN_POPUP_BODY_PAD: f32 = 12.0;

/// Nominal definite viewport size inside the fixed card: card minus
/// header row and body padding on both axes. Borders (1px card +
/// viewport) are absorbed by the flex chain; the measuring canvas
/// remains the runtime source of truth for the fit — this budget
/// only pins that the definite-size arithmetic is positive and
/// consistent with the shell constants.
pub fn popup_viewport_nominal_px() -> (f32, f32) {
    (
        PLAN_POPUP_CARD_W - 2.0 * PLAN_POPUP_BODY_PAD,
        PLAN_POPUP_CARD_H - PLAN_POPUP_HEADER_H - 2.0 * PLAN_POPUP_BODY_PAD,
    )
}

// ─── Popup stage state ────────────────────────────────────────────────────────

/// Live popup pan/zoom state owned by app_view (oracle `PlanPopup`
/// state, `plan-block.tsx:606-708`). The viewport machine is the
/// shared [`StageViewport`] — the oracle popup law and the session
/// overlay law are the same harvested semantics (fit floor, wheel
/// `exp(-dy*0.0015)`, step ×/÷1.25, `ZOOM_MAX=4` inside
/// `lh_core::pan_zoom`), so only the shell differs and is rendered
/// in `transcript.rs` with the oracle popup's own header strings.
pub struct PlanStage {
    pub viewport: StageViewport,
    pub bounds: StageBoundsSlot,
}

impl PlanStage {
    pub fn new(box_size: Size) -> Self {
        Self {
            viewport: StageViewport::new(box_size),
            bounds: new_bounds_slot(),
        }
    }

    /// Feed the latest measured size into the viewport (ResizeObserver
    /// → refit unless user-adjusted, `plan-block.tsx:641-650`).
    /// Returns true when a new nonzero size was applied. Mirrors
    /// `StageOpen::sync_size` (`stage.rs`).
    pub fn sync_size(&mut self) -> bool {
        let b = bounds_snapshot(&self.bounds);
        if b.w > 0.0
            && b.h > 0.0
            && (b.w != self.viewport.size().w || b.h != self.viewport.size().h)
        {
            self.viewport.on_resize(b.w, b.h);
            return true;
        }
        false
    }
}

// ─── Canvas replay ────────────────────────────────────────────────────────────

/// Diagram → canvas mapping for one holder size: uniform min-axis
/// scale, viewBox origin offset, center-letterboxed — the
/// mermaid-plugin `HolderTransform` idiom (`mermaid_plugin.rs`),
/// minus its affine groups (plan geometry is already in layout
/// coordinates).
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

    fn map(&self, p: LayoutPoint) -> Point<Pixels> {
        point(
            px(((p.x - self.vb_x) * f64::from(self.scale)) as f32 + self.origin_x),
            px(((p.y - self.vb_y) * f64::from(self.scale)) as f32 + self.origin_y),
        )
    }
}

fn stroke_builder(xf: &HolderTransform, width: f64) -> PathBuilder {
    // SVG defaults: butt caps, miter joins (miterlimit 4).
    PathBuilder::default().with_style(PathStyle::Stroke(StrokeOptions {
        line_width: xf.len(width),
        line_cap: LineCap::Butt,
        line_join: LineJoin::Miter,
        miter_limit: 4.0,
    }))
}

fn build_segments(b: &mut PathBuilder, segs: &[PathSeg], xf: &HolderTransform) {
    for seg in segs {
        match *seg {
            PathSeg::MoveTo(p) => b.move_to(xf.map(p)),
            PathSeg::LineTo(p) => b.line_to(xf.map(p)),
            PathSeg::Cubic { c1, c2, end } => {
                b.cubic_bezier_to(xf.map(end), xf.map(c1), xf.map(c2))
            }
            PathSeg::Close => b.close(),
        }
    }
}

fn build_rect(b: &mut PathBuilder, bx: NodeBox, expand: f64, xf: &HolderTransform) {
    let x = bx.x - expand;
    let y = bx.y - expand;
    let w = bx.w + 2.0 * expand;
    let h = bx.h + 2.0 * expand;
    b.move_to(xf.map(LayoutPoint { x, y }));
    b.line_to(xf.map(LayoutPoint { x: x + w, y }));
    b.line_to(xf.map(LayoutPoint { x: x + w, y: y + h }));
    b.line_to(xf.map(LayoutPoint { x, y: y + h }));
    b.close();
}

/// Yellow-400 (`#facc15`, oracle `fill-yellow-400/25` at
/// `plan-block.tsx:483`) layered-alpha falloff approximating the
/// Gaussian glow (`feGaussianBlur` σ=`GLOW_BLUR` :411-413 over a rect
/// inset by `GLOW_MARGIN` :478-482): four filled rects from the
/// `GLOW_REACH` extent inward with rising alpha. GPUI has no blur
/// primitive; spec 06 §3.3 #3 names layered alpha strokes for this.
const GLOW_LAYERS: [(f64, f32); 4] = [
    (GLOW_REACH, 0.05),
    (16.0, 0.08),
    (11.0, 0.12),
    (GLOW_MARGIN, 0.18),
];

#[allow(clippy::large_enum_variant)]
enum PaintOp {
    Path(Path, Hsla),
    Text(ShapedLine, Point<Pixels>, Pixels),
}

fn prepare_ops(
    plan: &PlanPaint,
    lh: &LhTheme,
    bounds: Bounds<Pixels>,
    window: &mut Window,
) -> Vec<PaintOp> {
    let xf = HolderTransform::from_bounds(plan.view_box, bounds);
    let mut ops: Vec<PaintOp> = Vec::new();
    if !(xf.scale > 0.0) {
        return ops;
    }

    // Edges first, then arrowheads (oracle paints edges before nodes,
    // :415-446); the marker fill follows the edge's dim rule (:406,441).
    for edge in &plan.edges {
        let ink = if edge.dim {
            ink_color(lh, Ink::Border)
        } else {
            ink_color(lh, Ink::LineStrong)
        };
        let mut b = stroke_builder(&xf, STROKE_W);
        build_segments(&mut b, &edge.segments, &xf);
        if let Ok(p) = b.build() {
            ops.push(PaintOp::Path(p, ink));
        }
        let mut b = PathBuilder::fill();
        build_segments(&mut b, &edge.arrow, &xf);
        if let Ok(p) = b.build() {
            ops.push(PaintOp::Path(p, ink));
        }
    }

    let font_size = plan.font_size * f64::from(xf.scale);
    let font_size_px = font_size as f32;
    let glow_yellow: Hsla = rgba(0xfacc15ff).into();

    for node in &plan.nodes {
        // Box fill (rectangular — no corner rounding, oracle :465).
        let mut b = PathBuilder::fill();
        build_rect(&mut b, node.bx, 0.0, &xf);
        if let Ok(p) = b.build() {
            ops.push(PaintOp::Path(p, ink_color(lh, node.tokens.fill)));
        }
        // Current-node glow: above the fill, below stroke/text
        // (oracle :472-486 paints it over the box rect, under text).
        if node.glow {
            for (expand, alpha) in GLOW_LAYERS {
                let mut b = PathBuilder::fill();
                build_rect(&mut b, node.bx, expand, &xf);
                if let Ok(p) = b.build() {
                    ops.push(PaintOp::Path(p, glow_yellow.opacity(alpha)));
                }
            }
        }
        // Box stroke at the standard border weight (:470, STROKE_W).
        let mut b = stroke_builder(&xf, STROKE_W);
        build_rect(&mut b, node.bx, 0.0, &xf);
        if let Ok(p) = b.build() {
            ops.push(PaintOp::Path(p, ink_color(lh, node.tokens.stroke)));
        }

        // Title lines centered both ways (oracle :451-457,487-497):
        // each line's middle sits on its own row's middle
        // (dominant-baseline central), x centered in the box.
        if !(font_size_px.is_finite() && font_size_px > 0.0) {
            continue;
        }
        let count = node.lines.len() as f64;
        let y0 = (node.bx.h - count * plan.line_h) / 2.0 + plan.line_h / 2.0;
        let center_x = xf.map(LayoutPoint {
            x: node.bx.x + node.bx.w / 2.0,
            y: node.bx.y,
        });
        let text_color = ink_color(lh, node.tokens.text);
        let mut run_font = font(lh.prose_font.to_string());
        if node.tokens.medium {
            run_font.weight = FontWeight::MEDIUM;
        }
        for (i, line) in node.lines.iter().enumerate() {
            if line.is_empty() {
                continue;
            }
            let clean: String = line
                .chars()
                .map(|c| if c == '\n' { ' ' } else { c })
                .collect();
            let run = TextRun {
                len: clean.len(),
                font: run_font.clone(),
                color: text_color,
                background_color: None,
                underline: None,
                strikethrough: None,
            };
            let shaped =
                window
                    .text_system()
                    .shape_line(clean.into(), px(font_size_px), &[run], None);
            let width = f32::from(shaped.width());
            let ascent = f32::from(shaped.ascent);
            let descent = f32::from(shaped.descent);
            let anchor_y = f32::from(
                xf.map(LayoutPoint {
                    x: node.bx.x,
                    y: node.bx.y + y0 + i as f64 * plan.line_h,
                })
                .y,
            );
            // Central baseline conversion (mermaid spike §3 idiom).
            let baseline = anchor_y + (ascent - descent) / 2.0;
            let x = f32::from(center_x.x) - width / 2.0;
            let line_height = px((ascent + descent).max(font_size_px));
            ops.push(PaintOp::Text(
                shaped,
                point(px(x), px(baseline - ascent)),
                line_height,
            ));
        }
    }
    ops
}

/// The plan canvas element: fills its wrapper (the inline aspect box
/// or the popup stage's `box × zoom` wrapper) and replays the paint
/// plan at that bounds' scale.
pub fn plan_canvas_element(plan: Arc<PlanPaint>, lh: LhTheme) -> AnyElement {
    let plan_prep = plan.clone();
    let lh_prep = lh.clone();
    canvas(
        move |bounds, window, _cx| prepare_ops(&plan_prep, &lh_prep, bounds, window),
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

/// Inline paint for a frozen block: monochrome, `GRAPH_PAD`, no glow
/// (oracle `PlanBlock`, `plan-block.tsx:533-542`).
pub fn inline_paint<M: LabelMeasure>(block: &PlanBlockView, measure: &M) -> PlanPaint {
    let (nodes, edges) = inputs_from_block(block);
    build_plan_paint(&nodes, &edges, measure, true, None, GRAPH_PAD)
}

/// Popup paint for the live view: status language, `POPUP_PAD`, glow
/// on the current node (oracle `PlanPopup`'s `PlanDiagram`,
/// `plan-block.tsx:773-782`).
pub fn popup_paint<M: LabelMeasure>(view: &SessionView, measure: &M) -> PlanPaint {
    let inputs = popup_plan_inputs(view);
    build_plan_paint(
        &inputs.nodes,
        &inputs.edges,
        measure,
        false,
        inputs.glow_id.as_deref(),
        POPUP_PAD,
    )
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would pull the gpui_kit
    // glob (incl. GPUI's #[test] macro) into scope (stage.rs precedent).
    use super::{
        build_plan_paint, edge_dim, end_tangent_angle, node_tokens, parse_path_d,
        plan_canvas_element, plan_node_status, popup_viewport_nominal_px, Ink, PathSeg,
        PlanNodeInput, PlanStage, PLAN_POPUP_CARD_H, PLAN_POPUP_CARD_W, PLAN_POPUP_HEADER_H,
    };
    use lh_core::plan::{PlanEdge, PlanNodeStatus};
    use lh_core::plan_layout::{LayoutPoint, CHART_MEASURE, GRAPH_PAD};

    fn input(id: &str, title: &str, status: PlanNodeStatus) -> PlanNodeInput {
        PlanNodeInput {
            id: id.to_string(),
            title: title.to_string(),
            status,
        }
    }

    fn chain() -> (Vec<PlanNodeInput>, Vec<PlanEdge>) {
        let nodes = vec![
            input("a", "Alpha", PlanNodeStatus::Visited),
            input("b", "Beta", PlanNodeStatus::Current),
            input("c", "Gamma", PlanNodeStatus::Upcoming),
            input("d", "Delta", PlanNodeStatus::Upcoming),
        ];
        let edges = vec![
            PlanEdge {
                from: "a".into(),
                to: "b".into(),
            },
            PlanEdge {
                from: "b".into(),
                to: "c".into(),
            },
            PlanEdge {
                from: "c".into(),
                to: "d".into(),
            },
        ];
        (nodes, edges)
    }

    fn approx(a: f64, b: f64) -> bool {
        (a - b).abs() <= 1e-9 || a == b
    }

    fn assert_seg(got: &PathSeg, want: &PathSeg, what: &str) {
        match (got, want) {
            (PathSeg::MoveTo(g), PathSeg::MoveTo(w)) | (PathSeg::LineTo(g), PathSeg::LineTo(w)) => {
                assert!(
                    approx(g.x, w.x) && approx(g.y, w.y),
                    "{what}: got {g:?}, want {w:?}"
                );
            }
            (
                PathSeg::Cubic {
                    c1: g1,
                    c2: g2,
                    end: ge,
                },
                PathSeg::Cubic {
                    c1: w1,
                    c2: w2,
                    end: we,
                },
            ) => {
                assert!(approx(g1.x, w1.x) && approx(g1.y, w1.y), "{what} c1");
                assert!(approx(g2.x, w2.x) && approx(g2.y, w2.y), "{what} c2");
                assert!(approx(ge.x, we.x) && approx(ge.y, we.y), "{what} end");
            }
            (PathSeg::Close, PathSeg::Close) => {}
            _ => panic!("{what}: got {got:?}, want {want:?}"),
        }
    }

    // parity: learnharness/components/plan-layout.ts:354-409 — spec 06 §3.3 #3
    // Golden cubic control points for the chain fixture a->b, parsed
    // from the exact edge_path_d string lh-core pins against dagre.
    #[test]
    fn edge_path_d_parse_golden_chain() {
        let (nodes, edges) = chain();
        let paint = build_plan_paint(&nodes, &edges, &CHART_MEASURE, false, Some("b"), GRAPH_PAD);
        let edge = paint
            .edges
            .iter()
            .find(|e| e.from == "a" && e.to == "b")
            .unwrap();
        let p = |x: f64, y: f64| LayoutPoint { x, y };
        let want = vec![
            PathSeg::MoveTo(p(48.0, 44.0)),
            PathSeg::LineTo(p(48.0, 48.0)),
            PathSeg::Cubic {
                c1: p(48.0, 52.0),
                c2: p(48.0, 60.0),
                end: p(48.0, 65.162),
            },
            PathSeg::Cubic {
                c1: p(48.0, 70.325),
                c2: p(48.0, 72.65),
                end: p(48.0, 75.812),
            },
            PathSeg::Cubic {
                c1: p(48.0, 78.974),
                c2: p(48.0, 82.974),
                end: p(48.0, 84.974),
            },
            PathSeg::LineTo(p(48.0, 86.974)),
        ];
        assert_eq!(edge.segments.len(), want.len(), "segment count");
        for (i, (got, want)) in edge.segments.iter().zip(&want).enumerate() {
            assert_seg(got, want, &format!("seg {i}"));
        }
        // Entry angle straight down the chain shaft.
        assert!(approx(
            end_tangent_angle(&edge.segments),
            std::f64::consts::FRAC_PI_2
        ));
        // Arrow tip (glyph 50.2,52) lands DOCK_GAP=8/3 above b's top
        // face (y=92): 92 - 2.666.. = 89.333.., x on the shaft.
        let tip = edge
            .arrow
            .iter()
            .fold(None::<LayoutPoint>, |acc, seg| match seg {
                PathSeg::MoveTo(q) | PathSeg::LineTo(q) => Some(*q),
                PathSeg::Cubic { end, .. } => Some(*end),
                PathSeg::Close => acc,
            });
        // The glyph's tip is its first cubic end (50.2,52 placement);
        // find the placed point nearest the expected tip instead of
        // depending on segment order.
        let placed: Vec<LayoutPoint> = edge
            .arrow
            .iter()
            .filter_map(|seg| match seg {
                PathSeg::MoveTo(q) | PathSeg::LineTo(q) => Some(*q),
                PathSeg::Cubic { end, .. } => Some(*end),
                PathSeg::Close => None,
            })
            .collect();
        let best = placed
            .iter()
            .min_by(|a, b| {
                let da = (a.x - 48.0).powi(2) + (a.y - 89.333).powi(2);
                let db = (b.x - 48.0).powi(2) + (b.y - 89.333).powi(2);
                da.partial_cmp(&db).unwrap_or(std::cmp::Ordering::Equal)
            })
            .unwrap();
        assert!(
            approx(best.x, 48.0) && (best.y - 89.333).abs() < 0.001,
            "tip at {best:?}, got {tip:?}"
        );
    }

    // parity: learnharness/components/plan-block.tsx:267 — spec 06 §3.3 #3
    #[test]
    fn arrow_head_glyph_parses() {
        let segs = parse_path_d(lh_core::plan_layout::ARROW_HEAD);
        assert!(segs.len() > 10, "glyph segments: {}", segs.len());
        assert!(
            matches!(segs.first(), Some(PathSeg::MoveTo(p)) if approx(p.x, 48.0) && approx(p.y, 55.2))
        );
        assert!(matches!(segs.last(), Some(PathSeg::Close)));
        // Malformed inputs never panic.
        for bad in ["", "M", "M48", "X1,2", "C1,2,3", "M48,55L"] {
            let _ = parse_path_d(bad);
        }
        // Implicit line after M, repeated C groups.
        let d = "M0,0 10,0C1,1,2,2,3,3 4,4,5,5,6,6L7,7";
        let segs = parse_path_d(d);
        assert_eq!(segs.len(), 5, "{segs:?}");
    }

    // parity: learnharness/components/plan-block.tsx:277-298,434-436 — spec 06 §3.3 #3
    #[test]
    fn status_token_mapping() {
        let visited = node_tokens(PlanNodeStatus::Visited, false);
        assert_eq!(
            (visited.fill, visited.stroke, visited.text, visited.medium),
            (Ink::Background50, Ink::LineStrong, Ink::LineStrong, false)
        );
        let current = node_tokens(PlanNodeStatus::Current, false);
        assert_eq!(
            (current.fill, current.stroke, current.text, current.medium),
            (Ink::Background50, Ink::LineStrong, Ink::LineStrong, true)
        );
        let upcoming = node_tokens(PlanNodeStatus::Upcoming, false);
        assert_eq!(
            (
                upcoming.fill,
                upcoming.stroke,
                upcoming.text,
                upcoming.medium
            ),
            (Ink::Card, Ink::Border, Ink::MutedForeground80, false)
        );
        // Monochrome (inline): every status same strong ink on card.
        for status in [
            PlanNodeStatus::Visited,
            PlanNodeStatus::Current,
            PlanNodeStatus::Upcoming,
        ] {
            let mono = node_tokens(status, true);
            assert_eq!(
                (mono.fill, mono.stroke, mono.text, mono.medium),
                (Ink::Card, Ink::LineStrong, Ink::Foreground, false)
            );
        }
        // Dim rule: strong only when BOTH ends covered; mono never dims.
        assert!(!edge_dim(
            PlanNodeStatus::Visited,
            PlanNodeStatus::Current,
            false
        ));
        assert!(edge_dim(
            PlanNodeStatus::Upcoming,
            PlanNodeStatus::Current,
            false
        ));
        assert!(edge_dim(
            PlanNodeStatus::Visited,
            PlanNodeStatus::Upcoming,
            false
        ));
        assert!(!edge_dim(
            PlanNodeStatus::Upcoming,
            PlanNodeStatus::Upcoming,
            true
        ));
        // Unknown status strings fall back to upcoming (oracle :518).
        assert_eq!(plan_node_status("current"), PlanNodeStatus::Current);
        assert_eq!(plan_node_status("visited"), PlanNodeStatus::Visited);
        assert_eq!(plan_node_status("later"), PlanNodeStatus::Upcoming);
    }

    // parity: learnharness/tests/plan-layout-node-ids.test.ts (lh-core
    // golden fixtures) — spec 06 §3.3 #3: layout size pinned through
    // the paint plan's padded viewBox.
    #[test]
    fn layout_size_pinned_chain() {
        let (nodes, edges) = chain();
        let paint = build_plan_paint(&nodes, &edges, &CHART_MEASURE, true, None, GRAPH_PAD);
        // lh-core chain golden: width 96, height 320, origin (0,0).
        assert_eq!(paint.box_w, 96.0 + 2.0 * GRAPH_PAD);
        assert_eq!(paint.box_h, 320.0 + 2.0 * GRAPH_PAD);
        assert_eq!(
            paint.view_box,
            [-GRAPH_PAD, -GRAPH_PAD, 96.0 + 16.0, 320.0 + 16.0]
        );
        assert_eq!(paint.nodes.len(), 4);
        assert_eq!(paint.edges.len(), 3);
        // Monochrome: no glow anywhere, no dim edges.
        assert!(paint.nodes.iter().all(|n| !n.glow));
        assert!(paint.edges.iter().all(|e| !e.dim));
        assert!((f64::from(paint.aspect().unwrap_or(0.0)) - 112.0 / 336.0).abs() < 1e-6);
    }

    // parity: learnharness/components/plan-block.tsx:365-371 — spec
    // 06 §3.3 #3: the inline holder height is the capped width over
    // the viewBox aspect (explicit px so the canvas child gets
    // definite bounds; VIS wave-9 blank-DAG fix).
    #[test]
    fn inline_holder_height_is_cap_over_aspect() {
        let (nodes, edges) = chain();
        let paint = build_plan_paint(&nodes, &edges, &CHART_MEASURE, true, None, GRAPH_PAD);
        let cap = paint.inline_cap_px(16.0);
        let aspect = paint.aspect().unwrap();
        let h = paint.inline_holder_height_px(16.0);
        assert!(
            (h - cap / aspect).abs() < 1e-3,
            "h={h} cap={cap} aspect={aspect}"
        );
        // vb 112x336 at textCap 16 over fontSize 11: cap = 112*16/11,
        // height = 336*16/11.
        assert!((cap - 112.0 * 16.0 / 11.0).abs() < 1e-3, "cap={cap}");
        assert!((h - 336.0 * 16.0 / 11.0).abs() < 1e-3, "h={h}");
        // Degenerate paint still yields a finite positive height.
        let empty = build_plan_paint(&[], &[], &CHART_MEASURE, true, None, GRAPH_PAD);
        let eh = empty.inline_holder_height_px(16.0);
        assert!(eh.is_finite() && eh > 0.0, "eh={eh}");
    }

    // parity: learnharness/components/plan-block.tsx:449,472-486 — spec 06 §3.3 #3
    #[test]
    fn glow_only_current_in_popup_mode() {
        let (nodes, edges) = chain();
        let popup = build_plan_paint(&nodes, &edges, &CHART_MEASURE, false, Some("b"), 23.0);
        let glowing: Vec<&str> = popup
            .nodes
            .iter()
            .filter(|n| n.glow)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(glowing, vec!["b"]);
        // Edge into upcoming dims; visited->current stays strong.
        let ab = popup.edges.iter().find(|e| e.from == "a").unwrap();
        let bc = popup.edges.iter().find(|e| e.from == "b").unwrap();
        assert!(!ab.dim);
        assert!(bc.dim);
    }

    // Degenerate cases (oracle: empty popup text :822-826; dangling
    // edges draw nothing :418-421): never panic, empty in → empty out.
    #[test]
    fn degenerate_cases_never_panic() {
        // 0 nodes.
        let empty = build_plan_paint(&[], &[], &CHART_MEASURE, true, None, GRAPH_PAD);
        assert!(empty.nodes.is_empty() && empty.edges.is_empty());
        assert_eq!(
            empty.view_box,
            [-GRAPH_PAD, -GRAPH_PAD, 1.0 + 16.0, 1.0 + 16.0]
        );

        // Single node, no edges.
        let single = build_plan_paint(
            &[input("only", "Alpha", PlanNodeStatus::Current)],
            &[],
            &CHART_MEASURE,
            false,
            Some("only"),
            23.0,
        );
        assert_eq!(single.nodes.len(), 1);
        assert!(single.nodes[0].glow);
        assert!(single.edges.is_empty());

        // Cycle: dagre breaks it, both nodes/edges present.
        let cyc_nodes = vec![
            input("a", "Alpha", PlanNodeStatus::Visited),
            input("b", "Beta", PlanNodeStatus::Upcoming),
        ];
        let cyc_edges = vec![
            PlanEdge {
                from: "a".into(),
                to: "b".into(),
            },
            PlanEdge {
                from: "b".into(),
                to: "a".into(),
            },
        ];
        let cyc = build_plan_paint(&cyc_nodes, &cyc_edges, &CHART_MEASURE, false, None, 23.0);
        assert_eq!(cyc.nodes.len(), 2);
        assert_eq!(cyc.edges.len(), 2);

        // Dangling edge to a ghost node draws nothing.
        let ghost = build_plan_paint(
            &cyc_nodes,
            &[PlanEdge {
                from: "a".into(),
                to: "ghost".into(),
            }],
            &CHART_MEASURE,
            false,
            None,
            23.0,
        );
        assert_eq!(ghost.nodes.len(), 2);
        assert!(ghost.edges.is_empty());
    }

    // VIS3 regression (2026-12-11): the popup card must carry a
    // definite height or the flex_1 body collapses to h=0, the
    // measuring canvas reports zero height, no fit ever applies and
    // the settled gate hides the DAG. Pin the size budget the shell
    // constants promise (transcript.rs card/header/body padding).
    #[test]
    fn popup_card_definite_size_budget() {
        assert_eq!(PLAN_POPUP_CARD_W, 640.0);
        assert_eq!(PLAN_POPUP_CARD_H, 560.0);
        assert_eq!(PLAN_POPUP_HEADER_H, 52.0);
        let (w, h) = popup_viewport_nominal_px();
        assert_eq!((w, h), (616.0, 484.0));
        assert!(w > 0.0 && h > 0.0);
    }

    // VIS3 regression: PlanStage size delivery — a zero-height
    // measure (collapsed shell) must NOT settle; the first definite
    // measure fits and settles (stage.rs on_resize/apply_fit law).
    #[test]
    fn plan_stage_sync_delivers_fit_only_after_nonzero_measure() {
        use lh_core::pan_zoom::Size;

        let mut stage = PlanStage::new(Size { w: 800.0, h: 400.0 });
        {
            let mut guard = stage.bounds.lock().unwrap();
            assert!(guard.record(10.0, 20.0, 616.0, 0.0));
        }
        assert!(!stage.sync_size());
        assert!(!stage.viewport.settled());

        {
            let mut guard = stage.bounds.lock().unwrap();
            assert!(guard.record(10.0, 20.0, 616.0, 484.0));
        }
        assert!(stage.sync_size());
        assert!(stage.viewport.settled());
        assert!(stage.viewport.at_floor());
    }

    // Canvas element construction is window-free (element only);
    // exercised here for the type-level contract via PlanPaint Arc.
    #[test]
    fn canvas_element_type_contract() {
        fn assert_element(_: gpui_kit::AnyElement) {}
        let _ = assert_element;
        let _ = plan_canvas_element;
    }
}
