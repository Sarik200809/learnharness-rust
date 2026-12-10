//! Plan DAG layout: box geometry, dagre placement and `curveBasis` edge
//! paths. Pure: no DOM, no rendering, no IO.
//! TS: `components/plan-layout.ts` (layout, measure, edge paths) plus the
//! pad/glow constants in `components/plan-block.tsx` and
//! `components/plan-window.tsx` cited per item. Spec: 06 §2.10 Plan,
//! §3.3 #3.

use std::collections::{HashMap, HashSet};
use std::fmt;

use dagre::graph::{Graph, GraphOptions};
use dagre::{layout as dagre_layout, EdgeLabel, GraphLabel, LayoutOptions, NodeLabel, RankDir};

use crate::plan::{PlanEdge, PlanNode};

// ─── Box geometry ─────────────────────────────────────────────────────────────

/// Symmetric horizontal padding around a node's text.
/// TS: `PAD_X` in `components/plan-layout.ts:62`.
pub const PAD_X: f64 = 16.0;
/// Top/bottom padding around a node's text block.
/// TS: `PAD_Y` in `components/plan-layout.ts:65` (private there).
pub const PAD_Y: f64 = 9.0;
/// Minimum node box width.
/// TS: `NODE_W_MIN` in `components/plan-layout.ts:66`.
pub const NODE_W_MIN: f64 = 96.0;
/// Baseline-to-baseline distance as a multiple of the label font size
/// (13px at 11px).
/// TS: `LINE_HEIGHT` in `components/plan-layout.ts:69` (private there).
pub const LINE_HEIGHT: f64 = 13.0 / 11.0;
/// Longest line before wrapping, as a multiple of the label font size.
/// TS: `MAX_LINE_EM` in `components/plan-layout.ts:74`.
pub const MAX_LINE_EM: f64 = 12.75;
/// Horizontal separation between sibling-ranks nodes (dagre `nodesep`).
/// TS: `GAP_X` in `components/plan-layout.ts:75`.
pub const GAP_X: f64 = 24.0;
/// Vertical separation between ranks (dagre `ranksep`).
/// TS: `GAP_Y` in `components/plan-layout.ts:76`.
pub const GAP_Y: f64 = 48.0;

/// SVG-unit padding around the layout extent for the in-chat block.
/// TS: `GRAPH_PAD` in `components/plan-block.tsx:251`.
pub const GRAPH_PAD: f64 = 8.0;
/// The current node's glow margin.
/// TS: `GLOW_MARGIN` in `components/plan-block.tsx:257`.
pub const GLOW_MARGIN: f64 = 8.0;
/// The current node's glow blur sigma.
/// TS: `GLOW_BLUR` in `components/plan-block.tsx:258`.
pub const GLOW_BLUR: f64 = 5.0;
/// How far the glow reaches past a node: margin + 3 sigma.
/// TS: `GLOW_REACH` in `components/plan-block.tsx:259`.
pub const GLOW_REACH: f64 = GLOW_MARGIN + 3.0 * GLOW_BLUR;
/// Popup viewBox pad: the glow's reach.
/// TS: `POPUP_PAD` in `components/plan-block.tsx:573` (= `GLOW_REACH`).
pub const POPUP_PAD: f64 = GLOW_REACH;
/// Plan-marginalia viewBox pad: `GRAPH_PAD + 16`.
/// TS: `MARGIN_PAD` in `components/plan-window.tsx:33`.
pub const MARGIN_PAD: f64 = GRAPH_PAD + 16.0;

/// The owner's baked arrowhead glyph (104-unit viewBox).
/// TS: `ARROW_HEAD` in `components/plan-block.tsx:267`.
pub const ARROW_HEAD: &str = "M48,55.2C49.4,54.6 50.2,53.4 50.2,52C50.2,50.6 49.4,49.4 48,48.8C38.2,45.6 29.2,38.8 21,28.4C15.2,21.4 11.4,13.2 9.6,3.8C9,1.2 7.4,0 4.8,0C1.6,0 0,1.6 0,5L0.2,5.6C3.6,23 12.6,36.8 27.2,47.2L27.2,56.8C12.6,67.2 3.6,81 0.2,98.4L0,99C0,102.4 1.6,104 4.8,104C7.4,104 9,102.8 9.6,100.2C11.4,90.8 15.2,82.6 21,75.6C29.2,65.2 38.2,58.4 48,55.2Z";

// ─── Points and boxes ─────────────────────────────────────────────────────────

/// A 2D point in plan-layout coordinates.
/// TS: the `{ x, y }` points in `components/plan-layout.ts:178`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct LayoutPoint {
    pub x: f64,
    pub y: f64,
}

/// A node's top-left box: position plus size. Also the `target` shape of
/// `edgePathD`.
/// TS: the `{ x, y, w, h }` target in `components/plan-layout.ts:356`.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct NodeBox {
    pub x: f64,
    pub y: f64,
    pub w: f64,
    pub h: f64,
}

// ─── Errors ───────────────────────────────────────────────────────────────────

/// Plan-layout lookup failures. `block_layout` itself never fails — like
/// the oracle it ignores dangling edges defensively
/// (`components/plan-layout.ts:205`) — but typed accessors on a finished
/// layout return this instead of panicking on a missing node or edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PlanLayoutError {
    /// No node with this id exists in the plan.
    MissingNode(String),
    /// No routed edge `from -> to` exists in the layout.
    MissingEdge { from: String, to: String },
}

impl fmt::Display for PlanLayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PlanLayoutError::MissingNode(id) => write!(f, "plan layout: missing node {id:?}"),
            PlanLayoutError::MissingEdge { from, to } => {
                write!(f, "plan layout: missing edge {from:?}->{to:?}")
            }
        }
    }
}

impl std::error::Error for PlanLayoutError {}

// ─── Label measurement ────────────────────────────────────────────────────────

/// The label font's answers, all in px: where a title's lines break, how
/// wide one line is, and at what font size.
/// TS: `LabelMeasure` in `components/plan-layout.ts:51-55`.
pub trait LabelMeasure {
    fn lines(&self, title: &str, max_width: f64) -> Vec<String>;
    fn width(&self, line: &str) -> f64;
    fn font_size(&self) -> f64;
}

/// The server / first-render stand-in measure: per-character-class widths
/// fitted to Source Sans 3 at 11px, wrapping greedily at spaces.
/// TS: `chartMeasure` in `components/plan-layout.ts:97-109`.
#[derive(Debug, Clone, Copy, Default)]
pub struct ChartMeasure;

/// The shared `chartMeasure` value.
/// TS: `chartMeasure` in `components/plan-layout.ts:97`.
pub const CHART_MEASURE: ChartMeasure = ChartMeasure;

/// Per-character-class width estimate at 11px.
/// TS: `chartWidth` in `components/plan-layout.ts:87-96` — narrow 3.1,
/// wide 9.2, cap/digit 6.0, else 5.4.
pub fn chart_width(text: &str) -> f64 {
    let mut w = 0.0f64;
    for ch in text.chars() {
        w += if is_narrow_char(ch) {
            3.1
        } else if is_wide_char(ch) {
            9.2
        } else if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            6.0
        } else {
            5.4
        };
    }
    w
}

fn is_narrow_char(ch: char) -> bool {
    // TS: `NARROW_CHARS` in `components/plan-layout.ts:84`.
    matches!(
        ch,
        ' ' | 'i'
            | 'j'
            | 'l'
            | 't'
            | 'f'
            | 'r'
            | '.'
            | ','
            | ':'
            | ';'
            | '\''
            | '!'
            | '|'
            | '('
            | ')'
            | '['
            | ']'
            | '-'
            | '\\'
    )
}

fn is_wide_char(ch: char) -> bool {
    // TS: `WIDE_CHARS` in `components/plan-layout.ts:85`.
    matches!(ch, 'm' | 'w' | 'M' | 'W' | '@')
}

impl LabelMeasure for ChartMeasure {
    fn lines(&self, title: &str, max_width: f64) -> Vec<String> {
        // TS: `chartMeasure.lines` in `components/plan-layout.ts:100-108`.
        // JS `"".split(/\s+/)` is `[""]`, hence the empty-title arm.
        let trimmed = title.trim();
        if trimmed.is_empty() {
            return vec![String::new()];
        }
        let mut lines: Vec<String> = Vec::new();
        for word in trimmed.split_whitespace() {
            let fits = lines
                .last()
                .is_some_and(|last| chart_width(&format!("{last} {word}")) <= max_width);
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
        chart_width(line)
    }

    fn font_size(&self) -> f64 {
        11.0
    }
}

// ─── Topological order (kept for tests; placement runs on dagre) ─────────────

/// Result of `topo_for`: the nodes in topological order and each node's
/// longest-path depth.
/// TS: the `{ order, depth }` return of `topoFor` in
/// `components/plan-layout.ts:151`.
#[derive(Debug, Clone, PartialEq)]
pub struct TopoOrder {
    pub order: Vec<PlanNode>,
    pub depth: HashMap<String, i64>,
}

/// Topological order + longest-path depth (Kahn, authoring tie-break).
/// TS: `topoFor` in `components/plan-layout.ts:116-152`.
pub fn topo_for(nodes: &[PlanNode], edges: &[PlanEdge]) -> TopoOrder {
    let mut index: HashMap<String, usize> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        index.insert(n.id.clone(), i);
    }
    let mut indegree: HashMap<String, i64> = HashMap::new();
    for n in nodes {
        indegree.insert(n.id.clone(), 0);
    }
    let mut dependents: HashMap<String, Vec<String>> = HashMap::new();
    for e in edges {
        if !index.contains_key(&e.from) || !index.contains_key(&e.to) {
            continue; // defensive: dangling ids (plan-layout.ts:121)
        }
        *indegree.entry(e.to.clone()).or_insert(0) += 1;
        dependents
            .entry(e.from.clone())
            .or_default()
            .push(e.to.clone());
    }
    let mut ready: Vec<String> = nodes
        .iter()
        .filter(|n| indegree.get(&n.id).copied().unwrap_or(0) == 0)
        .map(|n| n.id.clone())
        .collect();
    let mut order: Vec<PlanNode> = Vec::new();
    let mut depth: HashMap<String, i64> = HashMap::new();
    let mut by_id: HashMap<String, PlanNode> = HashMap::new();
    for n in nodes {
        by_id.insert(n.id.clone(), n.clone());
    }
    while !ready.is_empty() {
        ready.sort_by_key(|id| index.get(id).copied().unwrap_or(0));
        let id = ready.remove(0);
        if let Some(node) = by_id.get(&id) {
            order.push(node.clone());
        }
        let d = depth.get(&id).copied().unwrap_or(0);
        depth.insert(id.clone(), d);
        let targets = dependents.get(&id).cloned().unwrap_or_default();
        for t in targets {
            if depth.get(&t).copied().unwrap_or(-1) < d + 1 {
                depth.insert(t.clone(), d + 1);
            }
            let left = indegree.get(&t).copied().unwrap_or(0) - 1;
            indegree.insert(t.clone(), left);
            if left == 0 {
                ready.push(t);
            }
        }
    }
    for n in nodes {
        if !depth.contains_key(&n.id) {
            order.push(n.clone());
            depth.insert(n.id.clone(), 0);
        }
    }
    TopoOrder { order, depth }
}

// ─── The whole layout ─────────────────────────────────────────────────────────

/// The whole plan's geometry: wrapped label lines, box sizes, top-left
/// positions, dagre's edge routes and the ink extent.
/// TS: `PlanLayout` (return of `blockLayout`) in
/// `components/plan-layout.ts:156-283`. Maps are keyed by node id (edge
/// routes by `${from}->${to}`), exactly as the oracle's `Map`s.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct PlanLayout {
    pub x: HashMap<String, f64>,
    pub y: HashMap<String, f64>,
    pub node_w: HashMap<String, f64>,
    pub node_h: HashMap<String, f64>,
    pub lines: HashMap<String, Vec<String>>,
    pub line_h: f64,
    pub font_size: f64,
    pub edge_pts: HashMap<String, Vec<LayoutPoint>>,
    pub origin_x: f64,
    pub origin_y: f64,
    pub width: f64,
    pub height: f64,
}

impl PlanLayout {
    /// Top-left box of a node.
    ///
    /// TS equivalent: reading `layout.x/y/nodeW/nodeH` by id in
    /// `components/plan-block.tsx:423-454`.
    pub fn node_box(&self, id: &str) -> Result<NodeBox, PlanLayoutError> {
        let (Some(&x), Some(&y), Some(&w), Some(&h)) = (
            self.x.get(id),
            self.y.get(id),
            self.node_w.get(id),
            self.node_h.get(id),
        ) else {
            return Err(PlanLayoutError::MissingNode(id.to_string()));
        };
        Ok(NodeBox { x, y, w, h })
    }

    /// Dagre's border-to-border waypoints for edge `from -> to`.
    ///
    /// TS equivalent: `layout.edgePts.get("${from}->${to}")` in
    /// `components/plan-layout.ts:254`.
    pub fn edge_points(&self, from: &str, to: &str) -> Result<&[LayoutPoint], PlanLayoutError> {
        self.edge_pts
            .get(&format!("{from}->{to}"))
            .map(Vec::as_slice)
            .ok_or_else(|| PlanLayoutError::MissingEdge {
                from: from.to_string(),
                to: to.to_string(),
            })
    }

    /// The rendered SVG path `d` for edge `from -> to`, with the target
    /// box docking/clamping when the target node is laid out.
    ///
    /// TS: `edgePathD(pts, target)` at `components/plan-block.tsx:440`.
    pub fn edge_path(&self, from: &str, to: &str) -> Result<String, PlanLayoutError> {
        let pts = self.edge_points(from, to)?;
        let target = self.node_box(to).ok();
        Ok(edge_path_d(pts, target.as_ref()))
    }
}

/// JS `Math.max` (NaN-propagating; `f64::max` would swallow a NaN width).
fn js_max(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a > b {
        a
    } else {
        b
    }
}

/// JS `Math.min` (NaN-propagating).
fn js_min(a: f64, b: f64) -> f64 {
    if a.is_nan() || b.is_nan() {
        f64::NAN
    } else if a < b {
        a
    } else {
        b
    }
}

/// Placement: text-first sized boxes, then dagre (TB, `GAP_X`/`GAP_Y`
/// separations, zero margin — the caller adds its own pad). Dagre returns
/// node CENTERS; this hands back top-lefts. Dangling edges are ignored
/// defensively — a ghost endpoint would spawn an unmeasured node.
/// TS: `blockLayout` in `components/plan-layout.ts:164-283`.
pub fn block_layout<M: LabelMeasure>(
    nodes: &[PlanNode],
    edges: &[PlanEdge],
    measure: &M,
) -> PlanLayout {
    let font_size = measure.font_size();
    let line_h = font_size * LINE_HEIGHT;
    if nodes.is_empty() {
        return PlanLayout {
            line_h,
            font_size,
            ..PlanLayout::default()
        };
    }

    let mut x: HashMap<String, f64> = HashMap::new();
    let mut y: HashMap<String, f64> = HashMap::new();
    let mut node_h: HashMap<String, f64> = HashMap::new();
    let mut node_w: HashMap<String, f64> = HashMap::new();
    let mut lines: HashMap<String, Vec<String>> = HashMap::new();
    let mut edge_pts: HashMap<String, Vec<LayoutPoint>> = HashMap::new();

    let ids: HashSet<&str> = nodes.iter().map(|n| n.id.as_str()).collect();
    let mut routed: Vec<PlanEdge> = Vec::new();

    // Non-compound, multigraph — as the oracle's graphlib graph
    // (plan-layout.ts:182). Ids are namespaced `node:${id}` exactly as the
    // oracle does (plan-layout.ts:192): harmless here, and it keeps the
    // strings dagre sees byte-identical to the TS engine's.
    let mut g: Graph<NodeLabel, EdgeLabel> = Graph::with_options(GraphOptions {
        directed: true,
        multigraph: true,
        compound: false,
    });
    let graph_id = |id: &str| format!("node:{id}");

    let min_h = 2.0 * line_h + 2.0 * PAD_Y;
    for n in nodes {
        let wrapped = measure.lines(&n.title, MAX_LINE_EM * font_size);
        let mut widest = 1.0f64;
        for line in &wrapped {
            widest = js_max(widest, measure.width(line));
        }
        let w = js_max(NODE_W_MIN, widest.ceil() + 2.0 * PAD_X);
        let h = js_max(min_h, wrapped.len() as f64 * line_h + 2.0 * PAD_Y);
        lines.insert(n.id.clone(), wrapped);
        node_w.insert(n.id.clone(), w);
        node_h.insert(n.id.clone(), h);
        let label = NodeLabel {
            width: w,
            height: h,
            ..NodeLabel::default()
        };
        g.set_node(graph_id(&n.id), Some(label));
    }
    for e in edges {
        if ids.contains(e.from.as_str()) && ids.contains(e.to.as_str()) {
            let label = EdgeLabel {
                width: 0.0,
                height: 0.0,
                ..EdgeLabel::default()
            };
            g.set_edge(graph_id(&e.from), graph_id(&e.to), Some(label), None);
            routed.push(e.clone());
        }
    }

    // dagre-d3-es keeps the FIRST tied crossing-reduction layering
    // (v0.8.5 semantics); the Rust crate opts into it with
    // `tie_keep_first` (dagre 0.1.2 README / LayoutOptions docs).
    dagre_layout(
        &mut g,
        Some(LayoutOptions {
            rankdir: RankDir::TB,
            nodesep: GAP_X,
            ranksep: GAP_Y,
            marginx: 0.0,
            marginy: 0.0,
            tie_keep_first: true,
            ..LayoutOptions::default()
        }),
    );

    for n in nodes {
        if let Some(pos) = g.node(&graph_id(&n.id)) {
            if let (Some(px), Some(py), Some(&w), Some(&h)) =
                (pos.x, pos.y, node_w.get(&n.id), node_h.get(&n.id))
            {
                x.insert(n.id.clone(), px - w / 2.0);
                y.insert(n.id.clone(), py - h / 2.0);
            }
        }
    }
    for e in &routed {
        if let Some(label) = g.edge(&graph_id(&e.from), &graph_id(&e.to), None) {
            let pts: Vec<LayoutPoint> = label
                .points
                .iter()
                .map(|p| LayoutPoint { x: p.x, y: p.y })
                .collect();
            edge_pts.insert(format!("{}->{}", e.from, e.to), pts);
        }
    }

    // The canvas must cover the arrows (plan-layout.ts:224-264): union the
    // node boxes with every edge path's numbers (parsed back out of the
    // same `edgePathD` string the renderer builds).
    let mut ink_min_x = f64::INFINITY;
    let mut ink_min_y = f64::INFINITY;
    let mut ink_max_x = f64::NEG_INFINITY;
    let mut ink_max_y = f64::NEG_INFINITY;
    let stretch =
        |px: f64, py: f64, min_x: &mut f64, min_y: &mut f64, max_x: &mut f64, max_y: &mut f64| {
            if px < *min_x {
                *min_x = px;
            }
            if py < *min_y {
                *min_y = py;
            }
            if px > *max_x {
                *max_x = px;
            }
            if py > *max_y {
                *max_y = py;
            }
        };
    for n in nodes {
        if let (Some(&nx), Some(&ny), Some(&w), Some(&h)) = (
            x.get(&n.id),
            y.get(&n.id),
            node_w.get(&n.id),
            node_h.get(&n.id),
        ) {
            stretch(
                nx,
                ny,
                &mut ink_min_x,
                &mut ink_min_y,
                &mut ink_max_x,
                &mut ink_max_y,
            );
            stretch(
                nx + w,
                ny + h,
                &mut ink_min_x,
                &mut ink_min_y,
                &mut ink_max_x,
                &mut ink_max_y,
            );
        }
    }
    for e in &routed {
        let Some(pts) = edge_pts.get(&format!("{}->{}", e.from, e.to)) else {
            continue;
        };
        let target = match (
            x.get(&e.to),
            y.get(&e.to),
            node_w.get(&e.to),
            node_h.get(&e.to),
        ) {
            (Some(&tx), Some(&ty), Some(&w), Some(&h)) => Some(NodeBox { x: tx, y: ty, w, h }),
            _ => None,
        };
        let nums = parse_path_numbers(&edge_path_d(pts, target.as_ref()));
        let mut i = 0;
        while i + 1 < nums.len() {
            stretch(
                nums[i],
                nums[i + 1],
                &mut ink_min_x,
                &mut ink_min_y,
                &mut ink_max_x,
                &mut ink_max_y,
            );
            i += 2;
        }
    }

    let origin_x = js_min(
        0.0,
        if ink_min_x == f64::INFINITY {
            0.0
        } else {
            ink_min_x
        },
    );
    let origin_y = js_min(
        0.0,
        if ink_min_y == f64::INFINITY {
            0.0
        } else {
            ink_min_y
        },
    );
    let (graph_w, graph_h) = g
        .graph_label::<GraphLabel>()
        .map_or((0.0, 0.0), |l| (l.width, l.height));
    let width = js_max(
        js_max(
            graph_w - origin_x,
            if ink_max_x == f64::NEG_INFINITY {
                0.0
            } else {
                ink_max_x - origin_x
            },
        ),
        1.0,
    );
    let height = js_max(
        js_max(
            graph_h - origin_y,
            if ink_max_y == f64::NEG_INFINITY {
                0.0
            } else {
                ink_max_y - origin_y
            },
        ),
        1.0,
    );

    PlanLayout {
        x,
        y,
        node_w,
        node_h,
        lines,
        line_h,
        font_size,
        edge_pts,
        origin_x,
        origin_y,
        width,
        height,
    }
}

/// Numbers out of an SVG path string, pairing handled by the caller.
/// Mirrors `.match(/-?\d+(?:\.\d+)?/g)` at `plan-layout.ts:259` for the
/// (non-exponent, 3-decimal-rounded) strings `edge_path_d` builds.
fn parse_path_numbers(d: &str) -> Vec<f64> {
    let chars: Vec<char> = d.chars().collect();
    let mut nums = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let start = i;
        if chars[i] == '-' {
            i += 1;
        }
        if i < chars.len() && chars[i].is_ascii_digit() {
            while i < chars.len() && chars[i].is_ascii_digit() {
                i += 1;
            }
            if i + 1 < chars.len() && chars[i] == '.' && chars[i + 1].is_ascii_digit() {
                i += 1;
                while i < chars.len() && chars[i].is_ascii_digit() {
                    i += 1;
                }
            }
            let text: String = chars[start..i].iter().collect();
            nums.push(text.parse::<f64>().unwrap_or(0.0));
        } else {
            i = start + 1;
        }
    }
    nums
}

// ─── Edge paths (the owner's arrowhead geometry) ─────────────────────────────

/// Standard border weight the lines run at.
/// TS: `STROKE_W` in `components/plan-layout.ts:289`.
pub const STROKE_W: f64 = 1.0;
/// Arrowhead height: 16 tuned for 1.5-wide lines, scaled by the same
/// factor the lines thinned by.
/// TS: `HEAD_H` in `components/plan-layout.ts:294`.
pub const HEAD_H: f64 = 16.0 * (STROKE_W / 1.5);
/// Arrowhead scale: `HEAD_H / 104`.
/// TS: `HEAD_SCALE` in `components/plan-layout.ts:295` (private there).
pub const HEAD_SCALE: f64 = HEAD_H / 104.0;
/// Arrowhead width: 50.2 at the 104-unit glyph scale.
/// TS: `HEAD_W` in `components/plan-layout.ts:296`.
pub const HEAD_W: f64 = 50.2 * HEAD_SCALE;
/// How far the tip overhangs the drawn line's end (line stops at the
/// notch mouth, refX 27.2).
/// TS: `HEAD_TIP_OVERHANG` in `components/plan-layout.ts:301` (private).
pub const HEAD_TIP_OVERHANG: f64 = (50.2 - 27.2) * HEAD_SCALE;
/// How far the tip floats off the target face, along the face normal.
/// TS: `DOCK_GAP` in `components/plan-layout.ts:306` (private there).
pub const DOCK_GAP: f64 = 4.0 * (STROKE_W / 1.5);
/// Length of the straight shaft stub before the head.
/// TS: `STRAIGHT_RUN` in `components/plan-layout.ts:312` (private there).
pub const STRAIGHT_RUN: f64 = 12.0;
/// Entry-angle clamp, off the entry face's perpendicular: ±40°.
/// TS: `ENTRY_ANGLE_LIMIT` in `components/plan-layout.ts:317` (private).
pub const ENTRY_ANGLE_LIMIT: f64 = (40.0 * std::f64::consts::PI) / 180.0;

/// The entry face's outward unit normal — whichever face of the target
/// box the border point sits on. Ties resolve top, bottom, left, right
/// (the oracle reduces over `Object.keys` order with `<=`).
/// TS: `faceNormal` in `components/plan-layout.ts:325-341`.
fn face_normal(border: LayoutPoint, bx: &NodeBox) -> LayoutPoint {
    let d = [
        ("top", border.y - bx.y),
        ("bottom", bx.y + bx.h - border.y),
        ("left", border.x - bx.x),
        ("right", bx.x + bx.w - border.x),
    ];
    let mut face = d[0].0;
    let mut best = d[0].1;
    for &(name, value) in &d[1..] {
        // JS reduce: `d[a] <= d[b] ? a : b` (NaN on either side picks b).
        match best.partial_cmp(&value) {
            Some(std::cmp::Ordering::Less | std::cmp::Ordering::Equal) => {}
            _ => {
                face = name;
                best = value;
            }
        }
    }
    match face {
        "top" => LayoutPoint { x: 0.0, y: -1.0 },
        "bottom" => LayoutPoint { x: 0.0, y: 1.0 },
        "left" => LayoutPoint { x: -1.0, y: 0.0 },
        _ => LayoutPoint { x: 1.0, y: 0.0 },
    }
}

/// The edge path: dagre's border-intersected waypoints through d3's
/// `curveBasis`, docking the arrowhead tip `DOCK_GAP` off the target face
/// along its normal and clamping the entry direction to
/// ±`ENTRY_ANGLE_LIMIT` of the face's perpendicular when a target box is
/// given. Without a target box the unclamped geometry applies.
/// TS: `edgePathD` in `components/plan-layout.ts:354-409`.
pub fn edge_path_d(points: &[LayoutPoint], target: Option<&NodeBox>) -> String {
    let mut pts: Vec<LayoutPoint> = points.to_vec();
    if pts.len() >= 2 {
        let last = pts[pts.len() - 1];
        let prev = pts[pts.len() - 2];
        let dx = last.x - prev.x;
        let dy = last.y - prev.y;
        let len = {
            let l = dx.hypot(dy);
            // JS: `Math.hypot(dx, dy) || 1` (0 and NaN both fall back).
            if l == 0.0 || l.is_nan() {
                1.0
            } else {
                l
            }
        };
        let mut ux = dx / len;
        let mut uy = dy / len;
        let (tipx, tipy);
        if let Some(target) = target {
            let n = face_normal(last, target);
            tipx = last.x + n.x * DOCK_GAP;
            tipy = last.y + n.y * DOCK_GAP;
            let mut vx = -ux;
            let mut vy = -uy;
            let vn = vx * n.x + vy * n.y;
            if vn < ENTRY_ANGLE_LIMIT.cos() {
                let tx = vx - vn * n.x;
                let ty = vy - vn * n.y;
                let tl = tx.hypot(ty);
                let (thatx, thaty) = if tl > 0.0 {
                    (tx / tl, ty / tl)
                } else {
                    (-n.y, n.x)
                };
                let c = ENTRY_ANGLE_LIMIT.cos();
                let s = ENTRY_ANGLE_LIMIT.sin();
                vx = c * n.x + s * thatx;
                vy = c * n.y + s * thaty;
                ux = -vx;
                uy = -vy;
            }
        } else {
            tipx = last.x - ux * DOCK_GAP;
            tipy = last.y - uy * DOCK_GAP;
        }
        let m = LayoutPoint {
            x: tipx - ux * HEAD_TIP_OVERHANG,
            y: tipy - uy * HEAD_TIP_OVERHANG,
        };
        let q = LayoutPoint {
            x: m.x - ux * STRAIGHT_RUN,
            y: m.y - uy * STRAIGHT_RUN,
        };
        // JS `splice(len - 1, 1, Q, M)`: replace the last point with Q, M.
        let last_idx = pts.len() - 1;
        pts[last_idx] = q;
        pts.push(m);
    }
    basis_line(&pts)
}

// ─── d3-shape curveBasis, ported exactly ─────────────────────────────────────

/// JS `Math.round`: halves go toward +infinity (Rust `f64::round` goes
/// away from zero, which differs exactly on negative halves).
fn js_math_round(x: f64) -> f64 {
    if x.is_nan() || x.is_infinite() {
        return x;
    }
    (x + 0.5).floor()
}

/// One path number as d3-path's default 3-digit rounding prints it:
/// `Math.round(v * 1000) / 1000`, then JS number-to-string
/// (`d3-path` `appendRound(3)`, d3-shape `digits = 3` default).
/// TS-side: `edgeLine` via `curveBasis` in
/// `components/plan-layout.ts:318-321`.
fn format_path_number(v: f64) -> String {
    let rounded = js_math_round(v * 1000.0);
    if rounded == 0.0 {
        return "0".to_string(); // JS String(-0) === "0"
    }
    if rounded.abs() < 9_007_199_254_740_992.0 {
        // Integer thousandths: build the decimal string directly. This is
        // the shortest round-trip form of `rounded / 1000` in this range.
        let n = rounded as i64;
        let sign = if n < 0 { "-" } else { "" };
        let magnitude = n.unsigned_abs();
        let int_part = magnitude / 1000;
        let frac = magnitude % 1000;
        if frac == 0 {
            return format!("{sign}{int_part}");
        }
        let mut frac_text = format!("{frac:03}");
        while frac_text.ends_with('0') {
            frac_text.pop();
        }
        return format!("{sign}{int_part}.{frac_text}");
    }
    // Unreachable for plan coordinates; JS would switch to exponent form
    // far below this range, Rust's Display stays positional.
    format!("{}", rounded / 1000.0)
}

/// The subset of d3-path's `Path` that `curveBasis` drives.
struct PathRecorder {
    out: String,
    has_current: bool,
}

impl PathRecorder {
    fn new() -> Self {
        PathRecorder {
            out: String::new(),
            has_current: false,
        }
    }
    fn move_to(&mut self, x: f64, y: f64) {
        self.out.push_str(&format!(
            "M{},{}",
            format_path_number(x),
            format_path_number(y)
        ));
        self.has_current = true;
    }
    fn line_to(&mut self, x: f64, y: f64) {
        self.out.push_str(&format!(
            "L{},{}",
            format_path_number(x),
            format_path_number(y)
        ));
        self.has_current = true;
    }
    fn bezier_curve_to(&mut self, x1: f64, y1: f64, x2: f64, y2: f64, x: f64, y: f64) {
        self.out.push_str(&format!(
            "C{},{},{},{},{},{}",
            format_path_number(x1),
            format_path_number(y1),
            format_path_number(x2),
            format_path_number(y2),
            format_path_number(x),
            format_path_number(y)
        ));
        self.has_current = true;
    }
    fn close_path(&mut self) {
        if self.has_current {
            self.out.push('Z');
        }
    }
}

/// d3-shape `basis.js` state machine (Basis curve):
/// `clearTimeout`-free, single open line — `lineStart`, `point`*,
/// `lineEnd`, with `_line` starting undefined (`areaStart` never runs).
fn basis_line(points: &[LayoutPoint]) -> String {
    struct Basis {
        ctx: PathRecorder,
        x0: f64,
        x1: f64,
        y0: f64,
        y1: f64,
        point: u8,
        line: Option<f64>, // None = JS undefined
    }
    impl Basis {
        fn spline_point(&mut self, x: f64, y: f64) {
            self.ctx.bezier_curve_to(
                (2.0 * self.x0 + self.x1) / 3.0,
                (2.0 * self.y0 + self.y1) / 3.0,
                (self.x0 + 2.0 * self.x1) / 3.0,
                (self.y0 + 2.0 * self.y1) / 3.0,
                (self.x0 + 4.0 * self.x1 + x) / 6.0,
                (self.y0 + 4.0 * self.y1 + y) / 6.0,
            );
        }
        fn point(&mut self, x: f64, y: f64) {
            match self.point {
                0 => {
                    self.point = 1;
                    // `this._line ? lineTo : moveTo` — undefined is falsy.
                    if self.line.is_some_and(|l| l != 0.0 && !l.is_nan()) {
                        self.ctx.line_to(x, y);
                    } else {
                        self.ctx.move_to(x, y);
                    }
                }
                1 => {
                    self.point = 2;
                }
                2 => {
                    self.point = 3;
                    self.ctx.line_to(
                        (5.0 * self.x0 + self.x1) / 6.0,
                        (5.0 * self.y0 + self.y1) / 6.0,
                    );
                    self.spline_point(x, y);
                }
                _ => {
                    self.spline_point(x, y);
                }
            }
            self.x0 = self.x1;
            self.x1 = x;
            self.y0 = self.y1;
            self.y1 = y;
        }
        fn line_end(&mut self) {
            if self.point == 3 {
                let (x1, y1) = (self.x1, self.y1);
                self.spline_point(x1, y1);
            }
            if self.point == 3 || self.point == 2 {
                let (x1, y1) = (self.x1, self.y1);
                self.ctx.line_to(x1, y1);
            }
            let line_truthy = self.line.is_some_and(|l| l != 0.0 && !l.is_nan());
            let line_not_zero = self.line != Some(0.0);
            if line_truthy || (line_not_zero && self.point == 1) {
                self.ctx.close_path();
            }
            self.line = Some(1.0 - self.line.unwrap_or(f64::NAN));
        }
    }

    let mut basis = Basis {
        ctx: PathRecorder::new(),
        x0: f64::NAN,
        x1: f64::NAN,
        y0: f64::NAN,
        y1: f64::NAN,
        point: 0,
        line: None,
    };
    for p in points {
        basis.point(p.x, p.y);
    }
    basis.line_end();
    basis.ctx.out
}

#[cfg(test)]
mod tests {
    use super::*;

    const TIER1: f64 = 1e-9;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() <= TIER1 || a == b
    }

    fn assert_close(what: &str, got: f64, want: f64) {
        assert!(
            close(got, want),
            "{what}: got {got:?}, want {want:?} (delta {})",
            (got - want).abs()
        );
    }

    // parity: learnharness/components/plan-layout.ts:62-76 — spec 06 §3.3 #3
    #[test]
    fn constants_match_oracle() {
        assert_eq!(PAD_X, 16.0);
        assert_eq!(PAD_Y, 9.0);
        assert_eq!(NODE_W_MIN, 96.0);
        assert_eq!(MAX_LINE_EM, 12.75);
        assert_eq!(GAP_X, 24.0);
        assert_eq!(GAP_Y, 48.0);
        assert_close("line_height", LINE_HEIGHT, 13.0 / 11.0);
        // plan-block.tsx:251,257-259,573; plan-window.tsx:33
        assert_eq!(GRAPH_PAD, 8.0);
        assert_eq!(GLOW_MARGIN, 8.0);
        assert_eq!(GLOW_BLUR, 5.0);
        assert_eq!(GLOW_REACH, 23.0);
        assert_eq!(POPUP_PAD, 23.0);
        assert_eq!(MARGIN_PAD, 24.0);
        // plan-layout.ts:289-317
        assert_eq!(STROKE_W, 1.0);
        assert_close("head_h", HEAD_H, 16.0 * (1.0 / 1.5));
        assert_close("head_w", HEAD_W, 50.2 * (16.0 * (1.0 / 1.5) / 104.0));
        assert_close("dock_gap", DOCK_GAP, 4.0 * (1.0 / 1.5));
        assert_eq!(STRAIGHT_RUN, 12.0);
        assert_close(
            "entry_angle_limit",
            ENTRY_ANGLE_LIMIT,
            40.0 * std::f64::consts::PI / 180.0,
        );
        // Minimum box height at 11px: 2*13 + 2*9 = 44 (plan-layout.ts:63-65).
        let single = block_layout(
            &[PlanNode {
                id: "a".into(),
                title: "A".into(),
                summary: None,
            }],
            &[],
            &CHART_MEASURE,
        );
        assert_close("min height", single.node_h["a"], 44.0);
        assert_close("min width", single.node_w["a"], 96.0);
    }

    // parity: learnharness/components/plan-layout.ts:84-109 — spec 06 §3.3 #3
    #[test]
    fn chart_measure_widths_and_wrapping() {
        assert_close("narrow", chart_width("ijltfr"), 6.0 * 3.1);
        assert_close("wide", chart_width("mwMW@"), 5.0 * 9.2);
        assert_close("cap-digit", chart_width("AZ09"), 4.0 * 6.0);
        assert_close("else", chart_width("aces"), 4.0 * 5.4);
        assert_eq!(CHART_MEASURE.font_size(), 11.0);
        // Greedy wrap at MAX_LINE_EM * 11 = 140.25px, never inside a word.
        let lines = CHART_MEASURE.lines(
            "Understanding how recursion really works in practice today",
            MAX_LINE_EM * 11.0,
        );
        assert_eq!(
            lines,
            vec![
                "Understanding how recursion".to_string(),
                "really works in practice today".to_string()
            ]
        );
        // Empty title: JS "".split(/\s+/) === [""].
        assert_eq!(CHART_MEASURE.lines("", 140.25), vec![String::new()]);
        assert_eq!(CHART_MEASURE.lines("   ", 140.25), vec![String::new()]);
        // Runs of whitespace collapse to single joining spaces.
        assert_eq!(
            CHART_MEASURE.lines("  spaced   out\ttitle  ", 1000.0),
            vec!["spaced out title".to_string()]
        );
    }

    // parity: learnharness/components/plan-layout.ts:116-152 — spec 06 §3.3 #3
    #[test]
    fn topo_for_chain_and_cycle() {
        let node = |id: &str| PlanNode {
            id: id.into(),
            title: id.to_uppercase(),
            summary: None,
        };
        let nodes: Vec<PlanNode> = ["a", "b", "c", "d"].iter().map(|i| node(i)).collect();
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
        let topo = topo_for(&nodes, &edges);
        let order_ids: Vec<&str> = topo.order.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order_ids, vec!["a", "b", "c", "d"]);
        assert_eq!(topo.depth["d"], 3);

        // Cycle members never become ready: appended at depth 0 in node order.
        let cyc_edges = vec![
            PlanEdge {
                from: "a".into(),
                to: "b".into(),
            },
            PlanEdge {
                from: "b".into(),
                to: "a".into(),
            },
            PlanEdge {
                from: "c".into(),
                to: "d".into(),
            },
        ];
        let topo = topo_for(&nodes, &cyc_edges);
        let order_ids: Vec<&str> = topo.order.iter().map(|n| n.id.as_str()).collect();
        assert_eq!(order_ids, vec!["c", "d", "a", "b"]);
        assert_eq!(topo.depth["a"], 0);
        assert_eq!(topo.depth["d"], 1);
    }

    // parity: learnharness/tests/plan-layout-node-ids.test.ts:19-44 — spec 06 §3.3 #3
    #[test]
    fn reserved_ids_layout_like_any_other() {
        let reserved = [
            "constructor",
            "toString",
            "valueOf",
            "hasOwnProperty",
            "__proto__",
        ];
        let nodes: Vec<PlanNode> = reserved
            .iter()
            .map(|id| PlanNode {
                id: id.to_string(),
                title: format!("Step {id}"),
                summary: None,
            })
            .collect();
        let edges: Vec<PlanEdge> = reserved
            .windows(2)
            .map(|w| PlanEdge {
                from: w[0].to_string(),
                to: w[1].to_string(),
            })
            .collect();
        let layout = block_layout(&nodes, &edges, &CHART_MEASURE);
        for node in &nodes {
            let bx = layout
                .node_box(&node.id)
                .unwrap_or_else(|e| panic!("{e} for {}", node.id));
            assert!(bx.w > 0.0 && bx.h > 0.0, "box for {}", node.id);
        }
        for e in &edges {
            let pts = layout
                .edge_points(&e.from, &e.to)
                .unwrap_or_else(|err| panic!("{err}"));
            assert!(pts.len() >= 2, "route for {}->{}", e.from, e.to);
        }
        assert!(layout.width > 0.0 && layout.height > 0.0);
        // A-A stays above B-B in the ordinary two-node chain.
        let two = block_layout(
            &[
                PlanNode {
                    id: "a".into(),
                    title: "A".into(),
                    summary: None,
                },
                PlanNode {
                    id: "b".into(),
                    title: "B".into(),
                    summary: None,
                },
            ],
            &[PlanEdge {
                from: "a".into(),
                to: "b".into(),
            }],
            &CHART_MEASURE,
        );
        assert!(two.y["b"] > two.y["a"]);
        // Dangling edges are ignored, not panics, and spell a typed error
        // only through the strict accessors.
        assert!(matches!(
            two.edge_points("a", "ghost"),
            Err(PlanLayoutError::MissingEdge { .. })
        ));
        assert!(matches!(
            two.node_box("ghost"),
            Err(PlanLayoutError::MissingNode(_))
        ));
    }

    struct ExpectNode {
        id: &'static str,
        x: f64,
        y: f64,
        w: f64,
        h: f64,
        lines: &'static [&'static str],
    }
    struct ExpectEdge {
        from: &'static str,
        to: &'static str,
        points: &'static [(f64, f64)],
        d: &'static str,
    }
    struct FixtureCase {
        name: &'static str,
        nodes: Vec<(&'static str, &'static str)>,
        edges: Vec<(&'static str, &'static str)>,
        expect_nodes: Vec<ExpectNode>,
        expect_edges: Vec<ExpectEdge>,
        width: f64,
        height: f64,
        origin_x: f64,
        origin_y: f64,
    }

    fn expected_fixtures() -> Vec<FixtureCase> {
        vec![
            FixtureCase {
                name: "single",
                nodes: vec![("only", "Alpha")],
                edges: vec![],
                expect_nodes: vec![
                    ExpectNode { id: "only", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                ],
                expect_edges: vec![
                ],
                width: 96.0, height: 44.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "chain",
                nodes: vec![("a", "Alpha"), ("b", "Beta"), ("c", "Gamma"), ("d", "Delta")],
                edges: vec![("a", "b"), ("b", "c"), ("c", "d")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Beta"] },
                    ExpectNode { id: "c", x: 0.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Gamma"] },
                    ExpectNode { id: "d", x: 0.0, y: 276.0, w: 96.0, h: 44.0, lines: &["Delta"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "b", to: "c", points: &[(48.0, 136.0), (48.0, 160.0), (48.0, 184.0)], d: "M48,136L48,140C48,144,48,152,48,157.162C48,162.325,48,164.65,48,167.812C48,170.974,48,174.974,48,176.974L48,178.974" },
                    ExpectEdge { from: "c", to: "d", points: &[(48.0, 228.0), (48.0, 252.0), (48.0, 276.0)], d: "M48,228L48,232C48,236,48,244,48,249.162C48,254.325,48,256.65,48,259.812C48,262.974,48,266.974,48,268.974L48,270.974" },
                ],
                width: 96.0, height: 320.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "diamond",
                nodes: vec![("a", "Start"), ("b", "Left branch"), ("c", "Right branch"), ("d", "Finish")],
                edges: vec![("a", "b"), ("a", "c"), ("b", "d"), ("c", "d")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 60.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Start"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Left branch"] },
                    ExpectNode { id: "c", x: 120.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Right branch"] },
                    ExpectNode { id: "d", x: 60.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Finish"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(79.30434782608695, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M79.304,44L74.087,48C68.87,52,58.435,60,53.217,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "a", to: "c", points: &[(136.69565217391303, 44.0), (168.0, 68.0), (168.0, 92.0)], d: "M136.696,44L141.913,48C147.13,52,157.565,60,162.783,65.162C168,70.325,168,72.65,168,75.812C168,78.974,168,82.974,168,84.974L168,86.974" },
                    ExpectEdge { from: "b", to: "d", points: &[(48.0, 136.0), (48.0, 160.0), (79.30434782608695, 184.0)], d: "M48,136L48,140C48,144,48,152,51.679,157.722C55.358,163.445,62.716,166.889,67.681,170.144C72.646,173.398,75.217,176.462,76.502,177.994L77.788,179.526" },
                    ExpectEdge { from: "c", to: "d", points: &[(168.0, 136.0), (168.0, 160.0), (136.69565217391303, 184.0)], d: "M168,136L168,140C168,144,168,152,164.321,157.722C160.642,163.445,153.284,166.889,148.319,170.144C143.354,173.398,140.783,176.462,139.498,177.994L138.212,179.526" },
                ],
                width: 216.0, height: 228.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "fork",
                nodes: vec![("root", "Root topic"), ("b", "One"), ("c", "Two"), ("d", "Three"), ("e", "Four")],
                edges: vec![("root", "b"), ("root", "c"), ("root", "d"), ("root", "e")],
                expect_nodes: vec![
                    ExpectNode { id: "root", x: 180.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Root topic"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["One"] },
                    ExpectNode { id: "c", x: 120.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Two"] },
                    ExpectNode { id: "d", x: 240.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Three"] },
                    ExpectNode { id: "e", x: 360.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Four"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "root", to: "b", points: &[(180.0, 34.266666666666666), (48.0, 68.0), (48.0, 92.0)], d: "M180,34.267L158,39.889C136,45.511,92,56.756,70,63.54C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "root", to: "c", points: &[(199.30434782608697, 44.0), (168.0, 68.0), (168.0, 92.0)], d: "M199.304,44L194.087,48C188.87,52,178.435,60,173.217,65.162C168,70.325,168,72.65,168,75.812C168,78.974,168,82.974,168,84.974L168,86.974" },
                    ExpectEdge { from: "root", to: "d", points: &[(256.69565217391306, 44.0), (288.0, 68.0), (288.0, 92.0)], d: "M256.696,44L261.913,48C267.13,52,277.565,60,282.783,65.162C288,70.325,288,72.65,288,75.812C288,78.974,288,82.974,288,84.974L288,86.974" },
                    ExpectEdge { from: "root", to: "e", points: &[(276.0, 34.266666666666666), (408.0, 68.0), (408.0, 92.0)], d: "M276,34.267L298,39.889C320,45.511,364,56.756,386,63.54C408,70.325,408,72.65,408,75.812C408,78.974,408,82.974,408,84.974L408,86.974" },
                ],
                width: 456.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "join",
                nodes: vec![("a", "A"), ("b", "B"), ("c", "C"), ("sink", "Sink")],
                edges: vec![("a", "sink"), ("b", "sink"), ("c", "sink")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["A"] },
                    ExpectNode { id: "b", x: 120.0, y: 0.0, w: 96.0, h: 44.0, lines: &["B"] },
                    ExpectNode { id: "c", x: 240.0, y: 0.0, w: 96.0, h: 44.0, lines: &["C"] },
                    ExpectNode { id: "sink", x: 120.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Sink"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "sink", points: &[(48.0, 44.0), (48.0, 68.0), (120.0, 95.6)], d: "M48,44L48,48C48,52,48,60,57.321,67.743C66.642,75.487,85.284,82.974,96.472,87.433C107.661,91.892,111.396,93.324,113.263,94.04L115.131,94.756" },
                    ExpectEdge { from: "b", to: "sink", points: &[(168.0, 44.0), (168.0, 68.0), (168.0, 92.0)], d: "M168,44L168,48C168,52,168,60,168,65.162C168,70.325,168,72.65,168,75.812C168,78.974,168,82.974,168,84.974L168,86.974" },
                    ExpectEdge { from: "c", to: "sink", points: &[(288.0, 44.0), (288.0, 68.0), (216.0, 95.6)], d: "M288,44L288,48C288,52,288,60,278.679,67.743C269.358,75.487,250.716,82.974,239.528,87.433C228.339,91.892,224.604,93.324,222.737,94.04L220.869,94.756" },
                ],
                width: 336.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "wrapping",
                nodes: vec![("a", "Understanding how recursion really works in practice today"), ("b", "A very long title that should wrap onto several lines when it is laid out in the plan view"), ("c", "Short")],
                edges: vec![("a", "b"), ("b", "c")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 168.0, h: 44.0, lines: &["Understanding how recursion", "really works in practice today"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 168.0, h: 57.0, lines: &["A very long title that should", "wrap onto several lines when", "it is laid out in the plan view"] },
                    ExpectNode { id: "c", x: 36.0, y: 197.0, w: 96.0, h: 44.0, lines: &["Short"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(84.0, 44.0), (84.0, 68.0), (84.0, 92.0)], d: "M84,44L84,48C84,52,84,60,84,65.162C84,70.325,84,72.65,84,75.812C84,78.974,84,82.974,84,84.974L84,86.974" },
                    ExpectEdge { from: "b", to: "c", points: &[(84.0, 149.0), (84.0, 173.0), (84.0, 197.0)], d: "M84,149L84,153C84,157,84,165,84,170.162C84,175.325,84,177.65,84,180.812C84,183.974,84,187.974,84,189.974L84,191.974" },
                ],
                width: 168.0, height: 241.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "longword",
                nodes: vec![("a", "Supercalifragilisticexpialidocious"), ("b", "Next step here")],
                edges: vec![("a", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 185.0, h: 44.0, lines: &["Supercalifragilisticexpialidocious"] },
                    ExpectNode { id: "b", x: 44.0, y: 92.0, w: 97.0, h: 44.0, lines: &["Next step here"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(92.5, 44.0), (92.5, 68.0), (92.5, 92.0)], d: "M92.5,44L92.5,48C92.5,52,92.5,60,92.5,65.162C92.5,70.325,92.5,72.65,92.5,75.812C92.5,78.974,92.5,82.974,92.5,84.974L92.5,86.974" },
                ],
                width: 185.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "longtitle",
                nodes: vec![("a", "WWWW MMMM mwmw @@@@ 0123456789 ABCDEFGHIJ abcdefghij"), ("b", "ijltfr.,:;'!|()[]- narrow chars in this title")],
                edges: vec![("a", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 6.5, y: 0.0, w: 149.0, h: 57.0, lines: &["WWWW MMMM mwmw", "@@@@ 0123456789", "ABCDEFGHIJ abcdefghij"] },
                    ExpectNode { id: "b", x: 0.0, y: 105.0, w: 162.0, h: 44.0, lines: &["ijltfr.,:;'!|()[]- narrow chars in", "this title"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(81.0, 57.0), (81.0, 81.0), (81.0, 105.0)], d: "M81,57L81,61C81,65,81,73,81,78.162C81,83.325,81,85.65,81,88.812C81,91.974,81,95.974,81,97.974L81,99.974" },
                ],
                width: 162.0, height: 149.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "disconnected",
                nodes: vec![("a", "Alpha"), ("b", "Beta"), ("c", "Isolated node"), ("d", "Delta"), ("e", "Epsilon")],
                edges: vec![("a", "b"), ("d", "e")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Beta"] },
                    ExpectNode { id: "c", x: 120.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Isolated node"] },
                    ExpectNode { id: "d", x: 240.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Delta"] },
                    ExpectNode { id: "e", x: 240.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Epsilon"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "d", to: "e", points: &[(288.0, 44.0), (288.0, 68.0), (288.0, 92.0)], d: "M288,44L288,48C288,52,288,60,288,65.162C288,70.325,288,72.65,288,75.812C288,78.974,288,82.974,288,84.974L288,86.974" },
                ],
                width: 336.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "reserved_ids",
                nodes: vec![("constructor", "Step constructor"), ("toString", "Step toString"), ("valueOf", "Step valueOf"), ("hasOwnProperty", "Step hasOwnProperty"), ("__proto__", "Step __proto__")],
                edges: vec![("constructor", "toString"), ("toString", "valueOf"), ("valueOf", "hasOwnProperty"), ("hasOwnProperty", "__proto__")],
                expect_nodes: vec![
                    ExpectNode { id: "constructor", x: 11.5, y: 0.0, w: 106.0, h: 44.0, lines: &["Step constructor"] },
                    ExpectNode { id: "toString", x: 16.5, y: 92.0, w: 96.0, h: 44.0, lines: &["Step toString"] },
                    ExpectNode { id: "valueOf", x: 16.5, y: 184.0, w: 96.0, h: 44.0, lines: &["Step valueOf"] },
                    ExpectNode { id: "hasOwnProperty", x: 0.0, y: 276.0, w: 129.0, h: 44.0, lines: &["Step hasOwnProperty"] },
                    ExpectNode { id: "__proto__", x: 15.0, y: 368.0, w: 99.0, h: 44.0, lines: &["Step __proto__"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "constructor", to: "toString", points: &[(64.5, 44.0), (64.5, 68.0), (64.5, 92.0)], d: "M64.5,44L64.5,48C64.5,52,64.5,60,64.5,65.162C64.5,70.325,64.5,72.65,64.5,75.812C64.5,78.974,64.5,82.974,64.5,84.974L64.5,86.974" },
                    ExpectEdge { from: "toString", to: "valueOf", points: &[(64.5, 136.0), (64.5, 160.0), (64.5, 184.0)], d: "M64.5,136L64.5,140C64.5,144,64.5,152,64.5,157.162C64.5,162.325,64.5,164.65,64.5,167.812C64.5,170.974,64.5,174.974,64.5,176.974L64.5,178.974" },
                    ExpectEdge { from: "valueOf", to: "hasOwnProperty", points: &[(64.5, 228.0), (64.5, 252.0), (64.5, 276.0)], d: "M64.5,228L64.5,232C64.5,236,64.5,244,64.5,249.162C64.5,254.325,64.5,256.65,64.5,259.812C64.5,262.974,64.5,266.974,64.5,268.974L64.5,270.974" },
                    ExpectEdge { from: "hasOwnProperty", to: "__proto__", points: &[(64.5, 320.0), (64.5, 344.0), (64.5, 368.0)], d: "M64.5,320L64.5,324C64.5,328,64.5,336,64.5,341.162C64.5,346.325,64.5,348.65,64.5,351.812C64.5,354.974,64.5,358.974,64.5,360.974L64.5,362.974" },
                ],
                width: 129.0, height: 412.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "empty_title",
                nodes: vec![("a", ""), ("b", "   "), ("c", "Real title")],
                edges: vec![("a", "b"), ("b", "c")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &[""] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &[""] },
                    ExpectNode { id: "c", x: 0.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Real title"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "b", to: "c", points: &[(48.0, 136.0), (48.0, 160.0), (48.0, 184.0)], d: "M48,136L48,140C48,144,48,152,48,157.162C48,162.325,48,164.65,48,167.812C48,170.974,48,174.974,48,176.974L48,178.974" },
                ],
                width: 96.0, height: 228.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "whitespace_title",
                nodes: vec![("a", "  spaced   out\ttitle\nhere  "), ("b", "Next")],
                edges: vec![("a", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 125.0, h: 44.0, lines: &["spaced out title here"] },
                    ExpectNode { id: "b", x: 14.5, y: 92.0, w: 96.0, h: 44.0, lines: &["Next"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(62.5, 44.0), (62.5, 68.0), (62.5, 92.0)], d: "M62.5,44L62.5,48C62.5,52,62.5,60,62.5,65.162C62.5,70.325,62.5,72.65,62.5,75.812C62.5,78.974,62.5,82.974,62.5,84.974L62.5,86.974" },
                ],
                width: 125.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "empty",
                nodes: vec![],
                edges: vec![],
                expect_nodes: vec![
                ],
                expect_edges: vec![
                ],
                width: 0.0, height: 0.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "dangling_edges",
                nodes: vec![("a", "Alpha"), ("b", "Beta")],
                edges: vec![("a", "b"), ("a", "ghost"), ("ghost", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Beta"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                ],
                width: 96.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "duplicate_edges",
                nodes: vec![("a", "Alpha"), ("b", "Beta")],
                edges: vec![("a", "b"), ("a", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Beta"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                ],
                width: 96.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "cycle",
                nodes: vec![("a", "Alpha"), ("b", "Beta"), ("c", "Gamma"), ("d", "Delta")],
                edges: vec![("a", "b"), ("b", "c"), ("c", "a"), ("c", "d")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 35.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Alpha"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Beta"] },
                    ExpectNode { id: "c", x: 35.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Gamma"] },
                    ExpectNode { id: "d", x: 35.0, y: 276.0, w: 96.0, h: 44.0, lines: &["Delta"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(66.26086956521739, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M66.261,44L63.217,48C60.174,52,54.087,60,51.043,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                    ExpectEdge { from: "b", to: "c", points: &[(48.0, 136.0), (48.0, 160.0), (66.26086956521739, 184.0)], d: "M48,136L48,140C48,144,48,152,49.594,157.651C51.189,163.302,54.377,166.604,57.183,169.847C59.988,173.089,62.41,176.273,63.621,177.864L64.832,179.456" },
                    ExpectEdge { from: "c", to: "a", points: &[(99.73913043478261, 184.0), (118.0, 160.0), (118.0, 114.0), (118.0, 68.0), (99.73913043478261, 44.0)], d: "M99.739,184L102.783,180C105.826,176,111.913,168,114.957,156.333C118,144.667,118,129.333,118,114C118,98.667,118,83.333,116.406,74.016C114.811,64.698,111.623,61.396,108.817,58.153C106.012,54.911,103.59,51.727,102.379,50.136L101.168,48.544" },
                    ExpectEdge { from: "c", to: "d", points: &[(83.0, 228.0), (83.0, 252.0), (83.0, 276.0)], d: "M83,228L83,232C83,236,83,244,83,249.162C83,254.325,83,256.65,83,259.812C83,262.974,83,266.974,83,268.974L83,270.974" },
                ],
                width: 131.0, height: 320.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "wide_cross",
                nodes: vec![("a", "Source one"), ("b", "Source two"), ("c", "Middle one"), ("d", "Middle two"), ("e", "Sink one"), ("f", "Sink two")],
                edges: vec![("a", "d"), ("a", "c"), ("b", "c"), ("b", "d"), ("d", "e"), ("c", "f"), ("d", "f"), ("c", "e")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 20.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Source one"] },
                    ExpectNode { id: "b", x: 140.0, y: 0.0, w: 96.0, h: 44.0, lines: &["Source two"] },
                    ExpectNode { id: "c", x: 10.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Middle one"] },
                    ExpectNode { id: "d", x: 150.0, y: 92.0, w: 96.0, h: 44.0, lines: &["Middle two"] },
                    ExpectNode { id: "e", x: 0.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Sink one"] },
                    ExpectNode { id: "f", x: 160.0, y: 184.0, w: 96.0, h: 44.0, lines: &["Sink two"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "d", points: &[(96.69565217391305, 44.0), (128.0, 68.0), (164.52173913043478, 92.0)], d: "M96.696,44L101.913,48C107.13,52,117.565,60,127.331,65.722C137.097,71.445,146.195,74.889,152.029,78.144C157.863,81.398,160.434,84.462,161.72,85.994L163.005,87.526" },
                    ExpectEdge { from: "a", to: "c", points: &[(58.434782608695656, 44.0), (48.0, 68.0), (53.21739130434783, 92.0)], d: "M58.435,44L56.696,48C54.957,52,51.478,60,50.1,65.217C48.722,70.434,49.445,72.868,50.231,76.039C51.017,79.211,51.867,83.119,52.291,85.074L52.716,87.028" },
                    ExpectEdge { from: "b", to: "c", points: &[(149.73913043478262, 44.0), (108.0, 68.0), (81.91304347826087, 92.0)], d: "M149.739,44L142.783,48C135.826,52,121.913,60,112.147,65.722C102.381,71.445,96.762,74.889,92.667,78.144C88.572,81.398,86.001,84.462,84.715,85.994L83.429,87.526" },
                    ExpectEdge { from: "b", to: "d", points: &[(197.56521739130434, 44.0), (208.0, 68.0), (202.7826086956522, 92.0)], d: "M197.565,44L199.304,48C201.043,52,204.522,60,205.9,65.217C207.278,70.434,206.555,72.868,205.769,76.039C204.983,79.211,204.133,83.119,203.709,85.074L203.284,87.028" },
                    ExpectEdge { from: "d", to: "e", points: &[(150.0, 126.98823529411764), (28.0, 160.0), (38.434782608695656, 184.0)], d: "M150,126.988L129.667,132.49C109.333,137.992,68.667,148.996,49.118,155.859C29.57,162.722,31.14,165.443,32.722,168.638C34.304,171.833,35.899,175.502,36.697,177.336L37.494,179.17" },
                    ExpectEdge { from: "c", to: "f", points: &[(86.69565217391305, 136.0), (118.0, 160.0), (164.95652173913044, 184.0)], d: "M86.696,136L91.913,140C97.13,144,107.565,152,119.07,157.722C130.576,163.445,143.151,166.889,150.725,170.144C158.298,173.398,160.869,176.462,162.155,177.994L163.44,179.526" },
                    ExpectEdge { from: "d", to: "f", points: &[(202.7826086956522, 136.0), (208.0, 160.0), (208.0, 184.0)], d: "M202.783,136L203.652,140C204.522,144,206.261,152,207.13,157.162C208,162.325,208,164.65,208,167.812C208,170.974,208,174.974,208,176.974L208,178.974" },
                    ExpectEdge { from: "c", to: "e", points: &[(53.21739130434783, 136.0), (48.0, 160.0), (48.0, 184.0)], d: "M53.217,136L52.348,140C51.478,144,49.739,152,48.87,157.162C48,162.325,48,164.65,48,167.812C48,170.974,48,174.974,48,176.974L48,178.974" },
                ],
                width: 256.0, height: 228.0, origin_x: 0.0, origin_y: 0.0,
            },
            FixtureCase {
                name: "cjk",
                nodes: vec![("a", "漢字 漢字 漢字"), ("b", "学ぶ こと")],
                edges: vec![("a", "b")],
                expect_nodes: vec![
                    ExpectNode { id: "a", x: 0.0, y: 0.0, w: 96.0, h: 44.0, lines: &["漢字 漢字 漢字"] },
                    ExpectNode { id: "b", x: 0.0, y: 92.0, w: 96.0, h: 44.0, lines: &["学ぶ こと"] },
                ],
                expect_edges: vec![
                    ExpectEdge { from: "a", to: "b", points: &[(48.0, 44.0), (48.0, 68.0), (48.0, 92.0)], d: "M48,44L48,48C48,52,48,60,48,65.162C48,70.325,48,72.65,48,75.812C48,78.974,48,82.974,48,84.974L48,86.974" },
                ],
                width: 96.0, height: 136.0, origin_x: 0.0, origin_y: 0.0,
            },
        ]
    }

    // parity: differential fixtures generated from dagre-d3-es@7.0.14 +
    // dagre@0.8.5 (bit-exact agreement asserted in JS) running the verbatim
    // oracle port — learnharness/components/plan-layout.ts:164-409 — spec 06 §3.3 #3
    #[test]
    fn differential_vs_js_fixtures_tier1() {
        let mut max_delta = 0.0f64;
        for case in expected_fixtures() {
            let nodes: Vec<PlanNode> = case
                .nodes
                .iter()
                .map(|(id, title)| PlanNode {
                    id: id.to_string(),
                    title: title.to_string(),
                    summary: None,
                })
                .collect();
            let edges: Vec<PlanEdge> = case
                .edges
                .iter()
                .map(|(from, to)| PlanEdge {
                    from: from.to_string(),
                    to: to.to_string(),
                })
                .collect();
            let layout = block_layout(&nodes, &edges, &CHART_MEASURE);
            assert_close(&format!("{}.width", case.name), layout.width, case.width);
            assert_close(&format!("{}.height", case.name), layout.height, case.height);
            assert_close(
                &format!("{}.origin_x", case.name),
                layout.origin_x,
                case.origin_x,
            );
            assert_close(
                &format!("{}.origin_y", case.name),
                layout.origin_y,
                case.origin_y,
            );
            assert_close(&format!("{}.line_h", case.name), layout.line_h, 13.0);
            for want in &case.expect_nodes {
                let bx = layout
                    .node_box(want.id)
                    .unwrap_or_else(|e| panic!("{}: {e}", case.name));
                for (what, got, exp) in [
                    ("x", bx.x, want.x),
                    ("y", bx.y, want.y),
                    ("w", bx.w, want.w),
                    ("h", bx.h, want.h),
                ] {
                    let delta = (got - exp).abs();
                    if delta > max_delta {
                        max_delta = delta;
                    }
                    assert!(
                        close(got, exp),
                        "{} node {} {what}: got {got:?} want {exp:?} delta {delta:?}",
                        case.name,
                        want.id
                    );
                }
                let got_lines: Vec<&str> =
                    layout.lines[want.id].iter().map(String::as_str).collect();
                assert_eq!(
                    got_lines, want.lines,
                    "{} node {} lines",
                    case.name, want.id
                );
            }
            assert_eq!(
                layout.edge_pts.len(),
                case.expect_edges.len(),
                "{} edge count",
                case.name
            );
            for want in &case.expect_edges {
                let pts = layout.edge_points(want.from, want.to).unwrap_or_else(|e| {
                    panic!("{} edge {}->{}: {e}", case.name, want.from, want.to)
                });
                assert_eq!(
                    pts.len(),
                    want.points.len(),
                    "{} edge {}->{} point count",
                    case.name,
                    want.from,
                    want.to
                );
                for (i, (got_pt, (wx, wy))) in pts.iter().zip(want.points.iter()).enumerate() {
                    let (gx, gy) = (got_pt.x, got_pt.y);
                    let delta = (gx - wx).abs().max((gy - wy).abs());
                    if delta > max_delta {
                        max_delta = delta;
                    }
                    assert!(
                        close(gx, *wx) && close(gy, *wy),
                        "{} edge {}->{} pt{i}: got ({gx:?},{gy:?}) want ({wx:?},{wy:?})",
                        case.name,
                        want.from,
                        want.to
                    );
                }
                let d = layout
                    .edge_path(want.from, want.to)
                    .unwrap_or_else(|e| panic!("{} edge path: {e}", case.name));
                assert_eq!(d, want.d, "{} edge {}->{} d", case.name, want.from, want.to);
            }
        }
        println!("differential max delta over all fixtures: {max_delta:?}");
        assert!(
            max_delta <= TIER1,
            "max delta over all fixtures: {max_delta:?}"
        );
    }

    struct BasisCase {
        name: &'static str,
        points: &'static [(f64, f64)],
        target: Option<(f64, f64, f64, f64)>,
        d: &'static str,
        d_no_target: Option<&'static str>,
    }
    fn basis_cases() -> Vec<BasisCase> {
        vec![
        BasisCase { name: "empty_pts", points: &[], target: None, d: "", d_no_target: None },
        BasisCase { name: "one_pt", points: &[(10.0, 20.0)], target: None, d: "M10,20Z", d_no_target: None },
        BasisCase { name: "two_pts_no_target", points: &[(0.0, 0.0), (100.0, 50.0)], target: None, d: "M0,0L14.129,7.064C28.257,14.129,56.515,28.257,72.432,36.216C88.35,44.175,91.927,45.964,93.716,46.858L95.505,47.752", d_no_target: None },
        BasisCase { name: "three_pts_no_target", points: &[(0.0, 0.0), (50.0, 80.0), (100.0, 50.0)], target: None, d: "M0,0L8.333,13.333C16.667,26.667,33.333,53.333,47.567,63.127C61.8,72.92,73.6,65.84,81.216,61.271C88.831,56.702,92.261,54.644,93.976,53.615L95.691,52.586", d_no_target: None },
        BasisCase { name: "four_pts_no_target", points: &[(0.0, 0.0), (30.0, 90.0), (70.0, 90.0), (100.0, 10.0)], target: None, d: "M0,0L5,15C10,30,20,60,31.667,75C43.333,90,56.667,90,67.337,79.324C78.007,68.647,86.015,47.294,90.72,34.745C95.426,22.196,96.831,18.451,97.533,16.578L98.235,14.706", d_no_target: None },
        BasisCase { name: "straight_down_target", points: &[(50.0, 0.0), (50.0, 100.0)], target: Some((0.0, 100.0, 100.0, 44.0)), d: "M50,0L50,13.829C50,27.658,50,55.316,50,71.145C50,86.974,50,90.974,50,92.974L50,94.974", d_no_target: Some("M50,0L50,13.829C50,27.658,50,55.316,50,71.145C50,86.974,50,90.974,50,92.974L50,94.974") },
        BasisCase { name: "steep_entry_clamped", points: &[(0.0, 0.0), (95.0, 100.0)], target: Some((0.0, 100.0, 100.0, 44.0)), d: "M0,0L14.295,14.389C28.59,28.778,57.18,57.556,72.761,73.477C88.341,89.398,90.913,92.462,92.198,93.994L93.484,95.526", d_no_target: Some("M0,0L13.879,14.609C27.758,29.219,55.516,58.438,70.772,74.497C86.029,90.556,88.784,93.456,90.161,94.906L91.539,96.356") },
        BasisCase { name: "side_entry", points: &[(0.0, 50.0), (100.0, 122.0)], target: Some((100.0, 100.0, 96.0, 44.0)), d: "M0,50L14.28,60.602C28.56,71.203,57.12,92.407,73.024,104.177C88.927,115.947,92.173,118.284,93.796,119.453L95.419,120.622", d_no_target: Some("M0,50L14.364,60.342C28.728,70.684,57.455,91.368,73.442,102.878C89.429,114.389,92.675,116.726,94.298,117.895L95.922,119.063") },
        BasisCase { name: "bottom_entry", points: &[(50.0, 200.0), (50.0, 144.0)], target: Some((0.0, 100.0, 100.0, 44.0)), d: "M50,200L50,193.504C50,187.009,50,174.017,50,165.521C50,157.026,50,153.026,50,151.026L50,149.026", d_no_target: Some("M50,200L50,193.504C50,187.009,50,174.017,50,165.521C50,157.026,50,153.026,50,151.026L50,149.026") },
        BasisCase { name: "zero_length_last", points: &[(10.0, 10.0), (10.0, 10.0)], target: None, d: "M10,10L10,10C10,10,10,10,10,10C10,10,10,10,10,10L10,10", d_no_target: None },
    ]
    }

    // parity: d3-shape basis.js via learnharness/components/plan-layout.ts:318-409 — spec 06 §3.3 #3
    #[test]
    fn curve_basis_unit_cases() {
        for case in basis_cases() {
            let pts: Vec<LayoutPoint> = case
                .points
                .iter()
                .map(|(x, y)| LayoutPoint { x: *x, y: *y })
                .collect();
            let target = case.target.map(|(x, y, w, h)| NodeBox { x, y, w, h });
            assert_eq!(
                edge_path_d(&pts, target.as_ref()),
                case.d,
                "{} (with target)",
                case.name
            );
            if let Some(no_target) = case.d_no_target {
                assert_eq!(
                    edge_path_d(&pts, None),
                    no_target,
                    "{} (no target)",
                    case.name
                );
            }
        }
        // Number formatting: d3-path appendRound(3).
        assert_eq!(format_path_number(0.0), "0");
        assert_eq!(format_path_number(-0.0004), "0");
        assert_eq!(format_path_number(48.0), "48");
        assert_eq!(format_path_number(79.30434782608695), "79.304");
        assert_eq!(format_path_number(14.1290000001), "14.129");
        assert_eq!(format_path_number(-1.2345), "-1.234");
    }
}
