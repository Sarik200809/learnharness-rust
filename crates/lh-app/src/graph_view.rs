//! Phase-1 read-only knowledge-graph canvas (batch G-UI1, component only;
//! the `app_view.rs` hookup is the next wave by design).
//!
//! Two layers:
//! - [`project_graph_view`] — a pure, tolerant projection of the
//!   `App::graph_view()` payload (`crates/lh-server/src/graph_read.rs:67`,
//!   spec 04 §2.14) into a [`GraphScene`]. parity:
//!   `learnharness/src/core/graph.ts:510-607` (`graphSnapshot`) and
//!   `:457-508` (`deriveView`, ported as `lh_core::graph::derive_view`).
//! - [`render_graph_scene`] — a bounded GPUI canvas element painting the
//!   scene (edges → node discs → labels, the oracle draw order) with
//!   invisible hit divs over proposition nodes for click-select. Canvas
//!   idioms follow `mermaid_plugin.rs` (`stage_replay_element`): gpui
//!   `Path`s built in prepaint, text shaped with
//!   `TextSystem::shape_line`, painted in the paint closure.
//!
//! Oracle presentation mirrored (`learnharness/components/graph-canvas.ts`,
//! `components/graph-view.tsx`, spec 06 §2.5):
//! - Implication nodes (`arg_` ids, `graph-canvas.ts:105` `isImpNodeId`) are
//!   pure geometry: no disc, no label, never picked (`:1262-1269`, `:1091`).
//!   Lines into one are headless and run to its center; the line out starts
//!   at the center with its arrowhead on the conclusion's disc edge
//!   (`:1272-1304`). Mirrored here.
//! - Node discs in `--primary` (= theme text), edges and labels in
//!   `--muted-foreground` (= `text_muted`) (`:476-478` of spec 06 §2.5).
//! - Empty graph: the exact oracle copy and shape
//!   (`graph-view.tsx:1516-1527`): Waypoints icon at 40px/40% opacity,
//!   "Knowledge graph", "Start a session to begin learning.", hint
//!   "Attach your material with the paperclip or drag and drop.".
//!
//! Deliberate phase-1 limits (recorded, not silent — phase 2 candidates):
//! - No camera: the scene is fit into a bounded box (default
//!   [`DEFAULT_GRAPH_WIDTH`] × [`DEFAULT_GRAPH_HEIGHT`]) by a pure
//!   fit transform. Pan/zoom reuse of `crate::stage` is the next wave;
//!   the seam is that `render_graph_scene_sized` accepts any box and the
//!   fit transform is a pure function of (`world_bounds`, width, height).
//! - Node labels are single-line and ellipsized at
//!   [`LABEL_MAX_CHARS`]; the oracle never truncates — it word-wraps at
//!   170 world units (`graph-canvas.ts:297,1312-1322`). Wrapping needs the
//!   camera scale and is phase 2.
//! - Initial positions follow the two oracle laws
//!   (`graph-view.tsx:1300-1320`): with a (partial) ledger, missing
//!   nodes are seeded on the render-time straggler ring
//!   (`seedMissingNodePositions`, `graph-view.tsx:185-219` →
//!   `lh_core::graph_initial_layout::seed_missing_node_positions`);
//!   with an absent/empty ledger the view runs ONE synchronous
//!   bootstrap settle (`incrementalLayout(nodes, edges, new Map())`
//!   with no options → `lh_core::layout::incremental_layout` with empty
//!   `previous` and no clusters). Seeded/bootstrapped nodes carry
//!   `has_stored_position = false`; stored points are never moved.
//! - Cluster hulls/labels are carried in the projection
//!   ([`GraphClusterView`]) but not painted yet; `graph_view` ships only
//!   member lists (hull geometry is a renderer concern,
//!   `graph_read.rs:12-15`).
//! - Selection is shown as an accent ring; the oracle's selection affordance
//!   is the node detail card (camera-move-dismissed, spec 06 §2.5), which
//!   is phase 2. The ring stands in until then.
//! - Error states are the caller's: `graph_view()` returning `Err` never
//!   reaches this module.
//!
//! Hit-testing choice: GPUI `canvas` elements receive no mouse events and
//! there is no bounds hook at element-construction time, so — as the
//! brief allows — each proposition node gets an invisible absolutely
//! positioned `div` over the canvas, sized disc + the oracle's
//! `PICKING_PAD = 10` (`graph-canvas.ts:317`). Because the component is a
//! fixed bounded box, the fit transform (and therefore every hit div) is
//! computable at construction time. Phase 2 (stage wiring) should replace
//! this with bounds measured in prepaint.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{Icon, v_flex};
use gpui_kit::*;
use serde_json::Value;

use lh_core::graph::{GraphEdge as CoreGraphEdge, Position as CorePosition};
use lh_core::graph_initial_layout::seed_missing_node_positions;
use lh_core::layout::incremental_layout;

use crate::theme::LhTheme;

/// Default bounded box for [`render_graph_scene`] (px). Phase 1 is a
/// fixed-size preview surface; the caller sizes it via
/// [`render_graph_scene_sized`].
pub const DEFAULT_GRAPH_WIDTH: f32 = 960.0;
/// Default bounded box height (px); see [`DEFAULT_GRAPH_WIDTH`].
pub const DEFAULT_GRAPH_HEIGHT: f32 = 600.0;
/// Phase-1 label cap in chars (single-line ellipsize; see module docs).
pub const LABEL_MAX_CHARS: usize = 32;
/// World-units node disc radius before the screen clamp in
/// `node_radius_px`. A phase-1 constant: the oracle's radius comes from
/// the render-settings `nodeSize` ladder (spec 06 §2.5), which
/// `graph_view` does not carry.
pub const NODE_RADIUS_WORLD: f64 = 6.0;
/// Screen radius clamp (px) so discs stay visible at fit zoom on large
/// graphs and bounded on tiny ones.
pub const NODE_RADIUS_MIN_PX: f32 = 3.5;
/// See [`NODE_RADIUS_MIN_PX`].
pub const NODE_RADIUS_MAX_PX: f32 = 9.0;
/// Extra pickable radius beyond the disc (px). parity:
/// `PICKING_PAD` (`learnharness/components/graph-canvas.ts:317`) — the
/// whole halo is hit-testable in the oracle too.
pub const PICKING_PAD_PX: f32 = 10.0;
/// Reference label size (px). parity: `LABEL_SIZE`
/// (`graph-canvas.ts:174`); label weight 500 = `LABEL_WEIGHT` (`:175`).
pub const LABEL_SIZE_PX: f32 = 12.0;
/// Screen-constant phase-1 edge stroke (px) and arrowhead length (px);
/// the oracle scales both from render settings (spec 06 §2.5).
pub const EDGE_WIDTH_PX: f32 = 1.2;
/// See [`EDGE_WIDTH_PX`].
pub const ARROWHEAD_LENGTH_PX: f32 = 7.0;
/// See [`ARROWHEAD_LENGTH_PX`].
pub const ARROWHEAD_WIDTH_PX: f32 = 5.0;
/// Oracle empty-state copy. parity:
/// `learnharness/components/graph-view.tsx:1521-1524`.
pub const EMPTY_GRAPH_TITLE: &str = "Knowledge graph";
/// See [`EMPTY_GRAPH_TITLE`].
pub const EMPTY_GRAPH_BODY: &str = "Start a session to begin learning.";
/// See [`EMPTY_GRAPH_TITLE`].
pub const EMPTY_GRAPH_HINT: &str = "Attach your material with the paperclip or drag and drop.";

// ─── Projection ─────────────────────────────────────────────────────────────

/// One canvas node. `label` is the node's `name`, falling back to the id
/// when the name is missing/blank/non-string (a tolerant-projection rule
/// for this phase; `graph_view` itself always ships a string name).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphNodeView {
    pub id: String,
    pub label: String,
    pub statement: String,
    /// Provenance source ids (`chatId`s), first-seen order, deduped —
    /// the detail card's "Sessions" list input (phase 2).
    pub session_ids: Vec<String>,
    /// World position: the stored ledger point when present and finite;
    /// else the oracle seed/bootstrap position for the ledger shape
    /// (module docs).
    pub position: (f64, f64),
    /// Whether `position` came from the `positions` ledger (false for
    /// straggler-seeded and bootstrap-settled points).
    pub has_stored_position: bool,
    /// Implication (junction) node: pure geometry, no disc/label/pick.
    /// parity: `isImpNodeId` (`graph-canvas.ts:105`) plus the derived
    /// imp node's `⟹` name (`lh_core::graph::derive_view`).
    pub is_implication: bool,
}

/// Which way an edge meets an implication node (oracle arrow geometry,
/// `graph-canvas.ts:1288-1296`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphEdgeKind {
    /// Proposition → proposition: shaft + arrowhead on the target disc.
    Direct,
    /// Proposition → implication: headless, shaft to the imp center.
    IntoImplication,
    /// Implication → proposition: shaft from the imp center, arrowhead
    /// on the conclusion's disc edge.
    FromImplication,
}

impl GraphEdgeKind {
    /// Headless edges carry no arrowhead.
    pub fn has_arrowhead(&self) -> bool {
        !matches!(self, GraphEdgeKind::IntoImplication)
    }
    /// The inset (world/screen units short of the endpoint center) at
    /// each end: implication junctions inset 0, propositions inset by
    /// the disc radius. parity: `arrowGeometry(a, b, fromR, toR, …)`
    /// call at `graph-canvas.ts:1290`.
    pub fn start_inset(&self, radius: f64) -> f64 {
        match self {
            GraphEdgeKind::FromImplication => 0.0,
            _ => radius,
        }
    }
    /// See [`GraphEdgeKind::start_inset`].
    pub fn end_inset(&self, radius: f64) -> f64 {
        match self {
            GraphEdgeKind::IntoImplication => 0.0,
            _ => radius,
        }
    }
}

/// One directed canvas edge (`from` premise → `to` conclusion).
/// parity: `GraphEdge` (`contracts/graph.ts:27-30`), shipped as
/// `{from, to}` in the payload's `edges` array (`graph_read.rs:203-212`).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphEdgeView {
    pub from: String,
    pub to: String,
    pub kind: GraphEdgeKind,
}

/// One birth-session cluster as shipped: member id list plus an optional
/// label (chat title or file label; `null` in the payload becomes
/// `None`). Not painted in phase 1 (module docs). parity:
/// `graph_read.rs:171-201` (`clusters`).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphClusterView {
    pub id: String,
    pub label: Option<String>,
    pub members: Vec<String>,
}

/// The projected, paint-ready graph. Nodes keep payload order
/// (propositions first, derived implication nodes last — the
/// `deriveView` order, `lh_core::graph::derive_view`); edges keep
/// payload order with dangling endpoints dropped.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct GraphScene {
    pub nodes: Vec<GraphNodeView>,
    pub edges: Vec<GraphEdgeView>,
    pub clusters: Vec<GraphClusterView>,
}

impl GraphScene {
    /// True when there is nothing to paint (the oracle empty state,
    /// `graph-view.tsx:1516`).
    pub fn is_empty(&self) -> bool {
        self.nodes.is_empty()
    }

    /// Look up a node by id (first occurrence wins; ids are unique after
    /// projection).
    pub fn node(&self, id: &str) -> Option<&GraphNodeView> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// World-space `(min_x, min_y, max_x, max_y)` over all node
    /// positions, or `None` for an empty scene.
    pub fn world_bounds(&self) -> Option<(f64, f64, f64, f64)> {
        let mut iter = self.nodes.iter();
        let first = iter.next()?;
        let (mut min_x, mut min_y) = first.position;
        let (mut max_x, mut max_y) = first.position;
        for node in iter {
            let (x, y) = node.position;
            min_x = min_x.min(x);
            min_y = min_y.min(y);
            max_x = max_x.max(x);
            max_y = max_y.max(y);
        }
        Some((min_x, min_y, max_x, max_y))
    }
}

/// Project an `App::graph_view()` payload into a [`GraphScene`].
///
/// Payload shape (verified against `graph_read.rs:67-271`): top-level
/// object with `nodes` (view nodes: propositions + derived implication
/// nodes, each a serialized `GraphNode` — `id`, `name`, `statement`,
/// `aliases`, `createdAt`, `provenance[]`), `propositions` (propositions
/// only), `edges`/`logicalEdges` (`{from, to}`), `impLinks`, `chains`,
/// `sessions`, `fileSources`, `nodeSessions`, `clusters`
/// (`{id, label, members}`), and `positions` (`{id: {x, y}}`, present
/// only when the ledger is non-empty).
///
/// Tolerance rules (this projection never fails): a non-object payload,
/// or missing/non-array `nodes`, yields an empty scene — except that a
/// missing/non-array `nodes` falls back to `propositions` when that is
/// an array. Non-object node entries and entries with a missing/blank
/// `id` are skipped; duplicate ids keep the first occurrence. Edges
/// with a missing/blank endpoint or an endpoint naming no projected
/// node are dropped (the oracle drops chains with a missing member the
/// same way, `derive_view`). Initial positions follow the two oracle
/// laws (module docs): invalid position entries (non-object,
/// non-numeric or non-finite `x`/`y`) count as missing, and ledger
/// entries naming no projected node are filtered out before either law
/// runs. Extra payload keys are ignored.
pub fn project_graph_view(payload: &Value) -> GraphScene {
    let Some(root) = payload.as_object() else {
        return GraphScene::default();
    };

    // Stored positions: only finite numeric points survive.
    let positions: HashMap<String, (f64, f64)> = root
        .get("positions")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .filter_map(|(id, point)| {
                    let x = point.get("x").and_then(Value::as_f64)?;
                    let y = point.get("y").and_then(Value::as_f64)?;
                    (x.is_finite() && y.is_finite()).then_some((id.clone(), (x, y)))
                })
                .collect()
        })
        .unwrap_or_default();

    // Node source array: `nodes` (view nodes incl. implication nodes),
    // falling back to `propositions` only when `nodes` is absent or not
    // an array. An explicitly empty `nodes` stays empty.
    let node_values: &[Value] = match root.get("nodes").and_then(Value::as_array) {
        Some(nodes) => nodes,
        None => root
            .get("propositions")
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[]),
    };

    let mut nodes: Vec<GraphNodeView> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    // Positions are filled by the oracle initial-layout pass after
    // edges are parsed (module docs); nodes start at origin placeholders
    // with `has_stored_position = false`.
    for value in node_values {
        let Some(node) = value.as_object() else {
            continue;
        };
        let Some(id) = node
            .get("id")
            .and_then(Value::as_str)
            .filter(|id| !id.trim().is_empty())
        else {
            continue;
        };
        if !seen.insert(id.to_string()) {
            continue;
        }
        let name = node.get("name").and_then(Value::as_str).unwrap_or("");
        let label = if name.trim().is_empty() {
            id.to_string()
        } else {
            name.to_string()
        };
        let statement = node
            .get("statement")
            .and_then(Value::as_str)
            .unwrap_or_default()
            .to_string();
        let mut session_ids: Vec<String> = Vec::new();
        if let Some(provenance) = node.get("provenance").and_then(Value::as_array) {
            for point in provenance {
                if let Some(chat_id) = point.get("chatId").and_then(Value::as_str) {
                    if !chat_id.is_empty() && !session_ids.iter().any(|s| s == chat_id) {
                        session_ids.push(chat_id.to_string());
                    }
                }
            }
        }
        let is_implication = id.starts_with("arg_") || name == "⟹";
        nodes.push(GraphNodeView {
            id: id.to_string(),
            label,
            statement,
            session_ids,
            position: (0.0, 0.0),
            has_stored_position: false,
            is_implication,
        });
    }

    let index: HashMap<&str, bool> = nodes
        .iter()
        .map(|n| (n.id.as_str(), n.is_implication))
        .collect();

    let mut edges: Vec<GraphEdgeView> = Vec::new();
    if let Some(edge_values) = root.get("edges").and_then(Value::as_array) {
        for value in edge_values {
            let (Some(from), Some(to)) = (
                value.get("from").and_then(Value::as_str),
                value.get("to").and_then(Value::as_str),
            ) else {
                continue;
            };
            let (Some(&from_imp), Some(&to_imp)) = (index.get(from), index.get(to)) else {
                continue;
            };
            let kind = if to_imp {
                GraphEdgeKind::IntoImplication
            } else if from_imp {
                GraphEdgeKind::FromImplication
            } else {
                GraphEdgeKind::Direct
            };
            edges.push(GraphEdgeView {
                from: from.to_string(),
                to: to.to_string(),
                kind,
            });
        }
    }

    let mut clusters: Vec<GraphClusterView> = Vec::new();
    if let Some(cluster_values) = root.get("clusters").and_then(Value::as_array) {
        for value in cluster_values {
            let Some(cluster) = value.as_object() else {
                continue;
            };
            let Some(id) = cluster
                .get("id")
                .and_then(Value::as_str)
                .filter(|id| !id.trim().is_empty())
            else {
                continue;
            };
            let members = cluster
                .get("members")
                .and_then(Value::as_array)
                .map(|members| {
                    members
                        .iter()
                        .filter_map(Value::as_str)
                        .map(str::to_string)
                        .collect()
                })
                .unwrap_or_default();
            clusters.push(GraphClusterView {
                id: id.to_string(),
                label: cluster
                    .get("label")
                    .and_then(Value::as_str)
                    .map(str::to_string),
                members,
            });
        }
    }

    // Initial positions: the two oracle laws (graph-view.tsx:1300-1320,
    // module docs). The seed law sees a ledger map filtered to the
    // projected nodes — the oracle builds it from `snapshot.nodes`
    // only (:1301-1305) — so ghost entries neither count as stored nor
    // widen the ring's bounding box, and a ledger naming none of the
    // nodes falls through to the bootstrap settle exactly as the
    // oracle's `positions.size > 0` check does (:1306).
    if !nodes.is_empty() {
        let node_ids: Vec<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut ledger: HashMap<String, CorePosition> = node_ids
            .iter()
            .filter_map(|id| {
                positions
                    .get(id)
                    .map(|&(x, y)| (id.clone(), CorePosition { x, y }))
            })
            .collect();
        if !ledger.is_empty() {
            // Partial/full ledger: render-time straggler ring
            // (graph-view.tsx:185-219). Stored points are never
            // overwritten; the returned seeded ids drive
            // `has_stored_position`.
            let seeded = seed_missing_node_positions(&node_ids, &mut ledger);
            let seeded_ids: HashSet<&str> = seeded.iter().map(String::as_str).collect();
            for node in &mut nodes {
                if let Some(point) = ledger.get(&node.id) {
                    node.position = (point.x, point.y);
                    node.has_stored_position = !seeded_ids.contains(node.id.as_str());
                }
            }
        } else {
            // Absent/empty ledger: one synchronous bootstrap settle
            // with an empty previous and no options (the oracle call
            // at graph-view.tsx:1320 passes no clusters/depth/etc.).
            // Projected edges already have dangling endpoints dropped,
            // so the settle's `NodeNotFound` error is unreachable; on
            // Err the origin placeholders stand — this projection
            // never fails.
            let layout_edges: Vec<CoreGraphEdge> = edges
                .iter()
                .map(|e| CoreGraphEdge {
                    from: e.from.clone(),
                    to: e.to.clone(),
                })
                .collect();
            if let Ok(settled) =
                incremental_layout(&node_ids, &layout_edges, &HashMap::new(), &[])
            {
                let settled: HashMap<String, CorePosition> = settled.into_iter().collect();
                for node in &mut nodes {
                    if let Some(point) = settled.get(&node.id) {
                        node.position = (point.x, point.y);
                        node.has_stored_position = false;
                    }
                }
            }
        }
    }

    GraphScene {
        nodes,
        edges,
        clusters,
    }
}

// ─── Fit transform (pure) ───────────────────────────────────────────────────

/// World → screen mapping for one bounded box: `screen = world·scale +
/// offset`, origin at the element's top-left (before the canvas bounds
/// origin is added in prepaint). Uniform scale (min axis) so the graph
/// letterboxes instead of distorting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphFit {
    pub scale: f64,
    pub offset_x: f64,
    pub offset_y: f64,
}

impl GraphFit {
    /// Map a world point to element-relative screen coordinates (px).
    pub fn map(&self, point: (f64, f64)) -> (f32, f32) {
        (
            (point.0 * self.scale + self.offset_x) as f32,
            (point.1 * self.scale + self.offset_y) as f32,
        )
    }
}

/// Fit world `bounds` (`min_x, min_y, max_x, max_y`) into a
/// `width × height` box with a world-space pad (5% of the larger extent,
/// at least two node radii) so discs and labels are not clipped at the
/// edges. Degenerate inputs never produce NaN/inf: a zero-extent axis
/// is ignored, a point graph gets scale 1 centered, and a non-positive
/// box yields scale 0 at the origin.
pub fn fit_graph(bounds: (f64, f64, f64, f64), width: f32, height: f32) -> GraphFit {
    let (min_x, min_y, max_x, max_y) = bounds;
    let width = if width.is_finite() && width > 0.0 {
        f64::from(width)
    } else {
        0.0
    };
    let height = if height.is_finite() && height > 0.0 {
        f64::from(height)
    } else {
        0.0
    };
    if width <= 0.0 || height <= 0.0 {
        return GraphFit {
            scale: 0.0,
            offset_x: 0.0,
            offset_y: 0.0,
        };
    }
    let extent_x = (max_x - min_x).abs();
    let extent_y = (max_y - min_y).abs();
    let pad = (extent_x.max(extent_y) * 0.05).max(NODE_RADIUS_WORLD * 2.0);
    let world_w = extent_x + pad * 2.0;
    let world_h = extent_y + pad * 2.0;
    let scale = match (world_w > 0.0, world_h > 0.0) {
        (true, true) => (width / world_w).min(height / world_h),
        (true, false) => width / world_w,
        (false, true) => height / world_h,
        (false, false) => 1.0,
    };
    let scale = if scale.is_finite() && scale > 0.0 {
        scale
    } else {
        1.0
    };
    let center_x = (min_x + max_x) / 2.0;
    let center_y = (min_y + max_y) / 2.0;
    GraphFit {
        scale,
        offset_x: width / 2.0 - center_x * scale,
        offset_y: height / 2.0 - center_y * scale,
    }
}

/// Screen disc radius for a fit scale: the world radius scaled, clamped
/// so discs stay visible at fit zoom and bounded when zoomed into a
/// tiny graph.
pub fn node_radius_px(scale: f64) -> f32 {
    let scaled = NODE_RADIUS_WORLD * scale;
    let scaled = if scaled.is_finite() && scaled > 0.0 {
        scaled as f32
    } else {
        NODE_RADIUS_MIN_PX
    };
    scaled.clamp(NODE_RADIUS_MIN_PX, NODE_RADIUS_MAX_PX)
}

/// Ellipsize `label` to at most `max_chars` chars (chars, not bytes, so
/// multi-byte labels survive). Phase-1 single-line stand-in for the
/// oracle's label wrapping (module docs).
pub fn truncate_label(label: &str, max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut chars = label.chars();
    let truncated: String = chars.by_ref().take(max_chars).collect();
    if truncated.chars().count() < label.chars().count() {
        let mut out: String = truncated.chars().take(max_chars - 1).collect();
        out.push('…');
        out
    } else {
        truncated
    }
}

// ─── Arrow geometry (pure, screen space) ────────────────────────────────────

/// One edge's screen-space geometry: shaft endpoints plus, for headed
/// edges, the arrowhead tip and base corners. parity: the
/// `arrowGeometry` result consumed at `graph-canvas.ts:1290-1303`
/// (shaft into the imp center headless; arrowhead tip on the target
/// disc edge).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ArrowGeometry {
    pub shaft_from: (f32, f32),
    pub shaft_to: (f32, f32),
    pub tip: (f32, f32),
    pub left: (f32, f32),
    pub right: (f32, f32),
}

/// Compute arrow geometry in element-relative px between screen points
/// `from`/`to`, insetting each end by `kind.start_inset(radius_px)` /
/// `kind.end_inset(radius_px)` and sizing the head at
/// [`ARROWHEAD_LENGTH_PX`] × [`ARROWHEAD_WIDTH_PX`]. Returns `None` for
/// a zero-length shaft (self-loop or fully inset) — the oracle skips
/// such an edge the same way (`if (!g) continue`).
pub fn arrow_geometry(
    from: (f32, f32),
    to: (f32, f32),
    kind: GraphEdgeKind,
    radius_px: f32,
    head_len: f32,
    head_width: f32,
) -> Option<ArrowGeometry> {
    let radius = f64::from(radius_px.max(0.0));
    let start_inset = kind.start_inset(radius);
    let end_inset = kind.end_inset(radius);
    let dx = f64::from(to.0 - from.0);
    let dy = f64::from(to.1 - from.1);
    let len = (dx * dx + dy * dy).sqrt();
    if !(len.is_finite() && len > 0.0) || len <= start_inset + end_inset {
        return None;
    }
    let (ux, uy) = (dx / len, dy / len);
    let at = |dist: f64| -> (f32, f32) {
        (
            (f64::from(from.0) + ux * dist) as f32,
            (f64::from(from.1) + uy * dist) as f32,
        )
    };
    let tip = at(len - end_inset);
    let shaft_from = at(start_inset);
    let shaft_to = if kind.has_arrowhead() {
        at(len - end_inset - f64::from(head_len.max(0.0)))
    } else {
        tip
    };
    let base_dist = len - end_inset - f64::from(head_len.max(0.0));
    let base = at(base_dist);
    let half_w = f64::from(head_width.max(0.0)) / 2.0;
    let left = (
        (f64::from(base.0) - uy * half_w) as f32,
        (f64::from(base.1) + ux * half_w) as f32,
    );
    let right = (
        (f64::from(base.0) + uy * half_w) as f32,
        (f64::from(base.1) - ux * half_w) as f32,
    );
    Some(ArrowGeometry {
        shaft_from,
        shaft_to,
        tip,
        left,
        right,
    })
}

// ─── Element ────────────────────────────────────────────────────────────────

/// Callbacks the graph element invokes. The future app_view wiring backs
/// `on_node_click` with a `cx.listener` closure setting the selected
/// node; plain `Fn` is what GPUI `div` handlers accept without a view
/// context (stage precedent, `stage.rs` `StageCallbacks`).
#[derive(Clone)]
pub struct GraphCallbacks {
    /// A proposition node was clicked (hit div). Implication nodes are
    /// never picked (oracle, `graph-canvas.ts:1091`).
    pub on_node_click: Arc<dyn Fn(String) + Send + Sync>,
}

impl GraphCallbacks {
    /// Inert callbacks (preview/tests before wiring).
    pub fn noop() -> Self {
        Self {
            on_node_click: Arc::new(|_| {}),
        }
    }
}

/// One prepared paint op (mermaid replay precedent, `mermaid_plugin.rs`
/// `PaintOp`).
enum PaintOp {
    Path(Path, Hsla),
    Text(ShapedLine, Point<Pixels>, Pixels),
}

/// Circle contour as two arc halves (mermaid `ellipse_cmds` shape),
/// filled.
fn fill_disc(ops: &mut Vec<PaintOp>, center: Point<Pixels>, radius: f32, color: Hsla) {
    let diameter = point(px(radius), px(radius));
    let mut b = PathBuilder::fill();
    b.move_to(point(center.x + px(radius), center.y));
    b.arc_to(
        diameter,
        px(0.0),
        false,
        true,
        point(center.x - px(radius), center.y),
    );
    b.arc_to(
        diameter,
        px(0.0),
        false,
        true,
        point(center.x + px(radius), center.y),
    );
    b.close();
    if let Ok(path) = b.build() {
        ops.push(PaintOp::Path(path, color));
    }
}

/// Circle contour stroked (the phase-1 selection ring).
fn stroke_disc(
    ops: &mut Vec<PaintOp>,
    center: Point<Pixels>,
    radius: f32,
    width: f32,
    color: Hsla,
) {
    let diameter = point(px(radius), px(radius));
    let opts = StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    };
    let mut b = PathBuilder::default().with_style(PathStyle::Stroke(opts));
    b.move_to(point(center.x + px(radius), center.y));
    b.arc_to(
        diameter,
        px(0.0),
        false,
        true,
        point(center.x - px(radius), center.y),
    );
    b.arc_to(
        diameter,
        px(0.0),
        false,
        true,
        point(center.x + px(radius), center.y),
    );
    b.close();
    if let Ok(path) = b.build() {
        ops.push(PaintOp::Path(path, color));
    }
}

/// Stroke one straight shaft between two element-relative points.
fn stroke_line(ops: &mut Vec<PaintOp>, from: (f32, f32), to: (f32, f32), width: f32, color: Hsla) {
    let opts = StrokeOptions {
        line_width: width,
        line_cap: LineCap::Round,
        line_join: LineJoin::Round,
        miter_limit: 4.0,
    };
    let mut b = PathBuilder::default().with_style(PathStyle::Stroke(opts));
    b.move_to(point(px(from.0), px(from.1)));
    b.line_to(point(px(to.0), px(to.1)));
    if let Ok(path) = b.build() {
        ops.push(PaintOp::Path(path, color));
    }
}

/// Fill one arrowhead triangle (tip, left, right).
fn fill_triangle(
    ops: &mut Vec<PaintOp>,
    tip: (f32, f32),
    left: (f32, f32),
    right: (f32, f32),
    color: Hsla,
) {
    let mut b = PathBuilder::fill();
    b.move_to(point(px(tip.0), px(tip.1)));
    b.line_to(point(px(left.0), px(left.1)));
    b.line_to(point(px(right.0), px(right.1)));
    b.close();
    if let Ok(path) = b.build() {
        ops.push(PaintOp::Path(path, color));
    }
}

/// Build the paint list for one frame: edges first (shafts + heads),
/// then proposition discs (+ selection ring), then implication
/// junction dots, then labels — the oracle draw order (spec 06 §2.5:
/// hulls → edges → nodes → labels; hulls are phase 2 here).
fn prepare_ops(
    scene: &GraphScene,
    fit: GraphFit,
    bounds: Bounds<Pixels>,
    window: &mut Window,
    theme: &LhTheme,
    selected_id: Option<&str>,
) -> Vec<PaintOp> {
    let origin = (f32::from(bounds.origin.x), f32::from(bounds.origin.y));
    let to_screen = |world: (f64, f64)| -> Point<Pixels> {
        let (x, y) = fit.map(world);
        point(px(origin.0 + x), px(origin.1 + y))
    };
    let radius_px = node_radius_px(fit.scale);
    let edge_color = theme.text_muted.opacity(0.85);
    let node_color = theme.text;
    let label_color = theme.text_muted;
    let by_id: HashMap<&str, &GraphNodeView> =
        scene.nodes.iter().map(|n| (n.id.as_str(), n)).collect();

    let mut ops: Vec<PaintOp> = Vec::new();

    for edge in &scene.edges {
        let (Some(a), Some(b)) = (by_id.get(edge.from.as_str()), by_id.get(edge.to.as_str()))
        else {
            continue;
        };
        let a_screen = fit.map(a.position);
        let b_screen = fit.map(b.position);
        let Some(geo) = arrow_geometry(
            a_screen,
            b_screen,
            edge.kind,
            radius_px,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        ) else {
            continue;
        };
        stroke_line(
            &mut ops,
            geo.shaft_from,
            geo.shaft_to,
            EDGE_WIDTH_PX,
            edge_color,
        );
        if edge.kind.has_arrowhead() {
            fill_triangle(&mut ops, geo.tip, geo.left, geo.right, edge_color);
        }
    }

    // Proposition discs. Implication nodes get no disc (pure geometry).
    for node in &scene.nodes {
        if node.is_implication {
            continue;
        }
        let center = to_screen(node.position);
        fill_disc(&mut ops, center, radius_px, node_color);
        if selected_id == Some(node.id.as_str()) {
            stroke_disc(&mut ops, center, radius_px + 3.5, 1.5, theme.lh_accent);
        }
    }

    // Implication junctions: a 2px convergence dot marks where the
    // headless shafts meet (the oracle draws no disc; the dot keeps the
    // junction point visible at fit zoom — phase-1 affordance).
    for node in &scene.nodes {
        if !node.is_implication {
            continue;
        }
        fill_disc(&mut ops, to_screen(node.position), 2.0, edge_color);
    }

    // Labels: proposition nodes only, single line, to the right of the
    // disc (phase-1 stand-in for the oracle's wrapped world labels).
    let mut font = font(theme.prose_font.to_string());
    font.weight = FontWeight::MEDIUM;
    let font_size = px(LABEL_SIZE_PX);
    for node in &scene.nodes {
        if node.is_implication {
            continue;
        }
        let text = truncate_label(&node.label, LABEL_MAX_CHARS);
        if text.is_empty() {
            continue;
        }
        let center = to_screen(node.position);
        let run = TextRun {
            len: text.len(),
            font: font.clone(),
            color: label_color,
            background_color: None,
            underline: None,
            strikethrough: None,
        };
        let line = window
            .text_system()
            .shape_line(text.into(), font_size, &[run], None);
        let ascent = f32::from(line.ascent);
        let descent = f32::from(line.descent);
        let x = f32::from(center.x) + radius_px + 4.0;
        let baseline = f32::from(center.y) + (ascent - descent) / 2.0;
        let line_height = px((ascent + descent).max(LABEL_SIZE_PX));
        ops.push(PaintOp::Text(
            line,
            point(px(x), px(baseline - ascent)),
            line_height,
        ));
    }

    ops
}

/// Render an empty graph: the oracle home empty state
/// (`graph-view.tsx:1516-1527`), sized to the component box.
fn render_empty_graph(theme: &LhTheme, width: f32, height: f32) -> AnyElement {
    let muted = theme.text_muted;
    v_flex()
        .w(px(width))
        .h(px(height))
        .items_center()
        .justify_center()
        .gap(px(12.0))
        .child(
            Icon::new(LucideIcon::Waypoints)
                .size(px(40.0))
                .text_color(muted.opacity(0.4)),
        )
        .child(
            div()
                .font_family(theme.prose_font.clone())
                .text_size(px(18.0))
                .font_weight(FontWeight::MEDIUM)
                .text_color(theme.text)
                .child(EMPTY_GRAPH_TITLE),
        )
        .child(
            v_flex()
                .items_center()
                .font_family(theme.prose_font.clone())
                .child(
                    div()
                        .text_size(px(14.0))
                        .text_color(muted)
                        .child(EMPTY_GRAPH_BODY),
                )
                .child(
                    div()
                        .mt_1()
                        .text_size(px(12.0))
                        .text_color(muted)
                        .child(EMPTY_GRAPH_HINT),
                ),
        )
        .into_any_element()
}

/// Render the read-only graph canvas for `scene` in the default bounded
/// box ([`DEFAULT_GRAPH_WIDTH`] × [`DEFAULT_GRAPH_HEIGHT`]). An empty
/// scene renders the oracle empty state instead.
///
/// `selected_id` rings the matching proposition disc. Clicks on
/// proposition nodes invoke `callbacks.on_node_click` with the node id
/// (hit divs, module docs); implication nodes are never clickable.
///
/// Future seam (next wave): pass the stage viewport's box instead of
/// the default and let the stage own pan/zoom around this canvas; the
/// fit transform here is the at-rest (fit) camera.
pub fn render_graph_scene(
    scene: &GraphScene,
    theme: &LhTheme,
    selected_id: Option<&str>,
    callbacks: &GraphCallbacks,
) -> AnyElement {
    render_graph_scene_sized(
        scene,
        theme,
        selected_id,
        callbacks,
        DEFAULT_GRAPH_WIDTH,
        DEFAULT_GRAPH_HEIGHT,
    )
}

/// [`render_graph_scene`] in an explicit bounded box (px, clamped to a
/// sane minimum so a degenerate caller box cannot produce negative
/// geometry).
pub fn render_graph_scene_sized(
    scene: &GraphScene,
    theme: &LhTheme,
    selected_id: Option<&str>,
    callbacks: &GraphCallbacks,
    width: f32,
    height: f32,
) -> AnyElement {
    let width = if width.is_finite() && width > 0.0 {
        width.max(240.0)
    } else {
        DEFAULT_GRAPH_WIDTH
    };
    let height = if height.is_finite() && height > 0.0 {
        height.max(160.0)
    } else {
        DEFAULT_GRAPH_HEIGHT
    };

    if scene.is_empty() {
        return render_empty_graph(theme, width, height);
    }

    let bounds = scene.world_bounds().unwrap_or((0.0, 0.0, 0.0, 0.0));
    let fit = fit_graph(bounds, width, height);
    let radius_px = node_radius_px(fit.scale);
    let hit_radius = radius_px + PICKING_PAD_PX;
    let accent = theme.lh_accent;

    let scene_arc = Arc::new(scene.clone());
    let theme_snapshot = theme.clone();
    let selected_owned: Option<String> = selected_id.map(str::to_string);
    let canvas_el = canvas(
        {
            let scene_arc = scene_arc.clone();
            let selected_owned = selected_owned.clone();
            move |b, window, _cx| {
                prepare_ops(
                    &scene_arc,
                    fit,
                    b,
                    window,
                    &theme_snapshot,
                    selected_owned.as_deref(),
                )
            }
        },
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
    .h_full();

    let mut container = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .overflow_hidden()
        .rounded(px(12.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .child(canvas_el);

    // Invisible hit divs over proposition nodes (implication nodes are
    // never picked). Element-relative coords come from the same fit
    // transform the canvas paints with.
    for (idx, node) in scene.nodes.iter().enumerate() {
        if node.is_implication {
            continue;
        }
        let (cx, cy) = fit.map(node.position);
        let on_click = callbacks.on_node_click.clone();
        let node_id = node.id.clone();
        container = container.child(
            div()
                .id(ElementId::Name(format!("graph-node-hit-{idx}").into()))
                .absolute()
                .left(px(cx - hit_radius))
                .top(px(cy - hit_radius))
                .size(px(hit_radius * 2.0))
                .rounded_full()
                .bg(gpui_kit::transparent_black())
                .cursor_pointer()
                .hover(move |s| s.bg(accent.opacity(0.25)))
                .on_click(move |_, _, _| on_click(node_id.clone())),
        );
    }

    container.into_any_element()
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would also pull the parent's
    // `gpui_kit::*` glob into scope, whose `test` macro (gpui::test)
    // shadows the builtin `#[test]` and recurses past the limit.
    use serde_json::Value;

    use super::{
        ARROWHEAD_LENGTH_PX, ARROWHEAD_WIDTH_PX, GraphEdgeKind, NODE_RADIUS_MAX_PX,
        NODE_RADIUS_MIN_PX, NODE_RADIUS_WORLD, arrow_geometry, fit_graph, node_radius_px,
        project_graph_view, truncate_label,
    };

    /// Parse a JSON literal fixture (text, not `json!`, to stay under
    /// the macro recursion limit in this binary crate).
    fn j(text: &str) -> Value {
        serde_json::from_str(text).expect("fixture parses")
    }

    /// A payload shaped like real `graph_view` output
    /// (`graph_read.rs:246-270`): view nodes incl. one derived imp node
    /// (`arg_…` named `⟹`), direct + imp edges, positions ledger for
    /// two of three nodes, one cluster with a null label.
    fn sample_payload() -> Value {
        // Parsed from text (not `json!`) to stay under the macro
        // recursion limit; same shape/nesting as `graph_view` output.
        serde_json::from_str::<Value>(r#"{
            "nodes": [
                {
                    "id": "n_aaa", "name": "Primary key",
                    "statement": "A row is picked out by its values.",
                    "aliases": [],
                    "createdAt": "2026-09-30T14:51:12.437Z",
                    "provenance": [
                        {"chatId": "chat_1", "messageId": "m1"},
                        {"chatId": "chat_1", "messageId": "m2"},
                        {"chatId": "src_notes", "messageId": ""}
                    ]
                },
                {
                    "id": "n_bbb", "name": "Foreign key",
                    "statement": "References are values, not pointers.",
                    "aliases": ["References are values"],
                    "createdAt": "2026-09-30T14:51:12.437Z",
                    "provenance": [{"chatId": "chat_1", "messageId": "m3"}]
                },
                {
                    "id": "arg_ccc", "name": "\u27f9",
                    "statement": "Foreign key \u2192 Primary key",
                    "aliases": [],
                    "createdAt": "2026-09-30T14:51:12.437Z",
                    "provenance": [{"chatId": "chat_1", "messageId": ""}]
                }
            ],
            "propositions": [
                {"id": "n_aaa", "name": "Primary key", "statement": "A row is picked out by its values.", "aliases": [], "createdAt": "2026-09-30T14:51:12.437Z", "provenance": []},
                {"id": "n_bbb", "name": "Foreign key", "statement": "References are values, not pointers.", "aliases": [], "createdAt": "2026-09-30T14:51:12.437Z", "provenance": []}
            ],
            "edges": [
                {"from": "n_aaa", "to": "arg_ccc"},
                {"from": "arg_ccc", "to": "n_bbb"},
                {"from": "n_bbb", "to": "n_aaa"}
            ],
            "logicalEdges": [{"from": "n_aaa", "to": "n_bbb"}],
            "impLinks": [{"id": "arg_ccc", "premises": ["n_aaa"], "conclusion": "n_bbb"}],
            "chains": [],
            "sessions": {"chat_1": "Databases"},
            "fileSources": {"src_notes": "notes/db.md"},
            "nodeSessions": {"n_aaa": ["chat_1", "src_notes"]},
            "clusters": [
                {"id": "chat_1", "label": "Databases", "members": ["n_aaa", "n_bbb"]},
                {"id": "src_notes", "label": null, "members": ["n_aaa"]}
            ],
            "positions": {
                "n_aaa": {"x": -100.0, "y": 50.0},
                "n_bbb": {"x": 200.0, "y": -60.0}
            }
        }"#).expect("sample payload parses")
    }

    #[test]
    fn projection_extracts_nodes_edges_clusters_and_positions() {
        // parity: graph_read.rs:246-270 build order; spec 04 §2.14.
        let scene = project_graph_view(&sample_payload());
        assert_eq!(scene.nodes.len(), 3);
        assert_eq!(scene.edges.len(), 3);
        assert_eq!(scene.clusters.len(), 2);

        let a = scene.node("n_aaa").expect("n_aaa");
        assert_eq!(a.label, "Primary key");
        assert_eq!(a.statement, "A row is picked out by its values.");
        // Provenance chat ids deduped, first-seen order.
        assert_eq!(
            a.session_ids,
            vec!["chat_1".to_string(), "src_notes".to_string()]
        );
        assert_eq!(a.position, (-100.0, 50.0));
        assert!(a.has_stored_position);
        assert!(!a.is_implication);

        let imp = scene.node("arg_ccc").expect("imp");
        assert!(imp.is_implication);
        // No stored position for the imp node in this fixture: the
        // straggler ring must still place it (finite, off-centre).
        assert!(!imp.has_stored_position);
        assert!(imp.position.0.is_finite() && imp.position.1.is_finite());
        assert_ne!(imp.position, (50.0, -5.0)); // centroid of the 2 stored

        assert_eq!(scene.edges[0].kind, GraphEdgeKind::IntoImplication);
        assert_eq!(scene.edges[1].kind, GraphEdgeKind::FromImplication);
        assert_eq!(scene.edges[2].kind, GraphEdgeKind::Direct);

        assert_eq!(scene.clusters[0].label.as_deref(), Some("Databases"));
        assert_eq!(scene.clusters[1].label, None);
        assert_eq!(
            scene.clusters[0].members,
            vec!["n_aaa".to_string(), "n_bbb".to_string()]
        );

        // logicalEdges are layout input, not canvas edges: the direct
        // n_bbb→n_aaa edge above is from `edges`, and no edge here was
        // synthesized from logicalEdges/impLinks.
        assert!(
            scene
                .edges
                .iter()
                .all(|e| e.from != "n_aaa" || e.to != "n_bbb")
        );
    }

    #[test]
    fn projection_empty_graph_shapes() {
        // parity: graph_view on empty ledgers ships empty arrays and
        // omits `positions` (graph_read.rs:266-269).
        for payload in [
            j(r#"{}"#),
            j(r#"{"nodes": []}"#),
            j(r#"{"nodes": [], "edges": [], "clusters": []}"#),
            j(r#"null"#),
            j(r#"[]"#),
            j(r#""nope""#),
        ] {
            let scene = project_graph_view(&payload);
            assert!(scene.is_empty(), "payload {payload} must project empty");
            assert_eq!(scene.world_bounds(), None);
        }
    }

    #[test]
    fn projection_label_falls_back_to_id() {
        let payload = j(r#"{
            "nodes": [
                {"id": "n_noname"},
                {"id": "n_blank", "name": "   "},
                {"id": "n_null", "name": null},
                {"id": "n_num", "name": 42},
                {"id": "n_ok", "name": "Index"}
            ]
        }"#);
        let scene = project_graph_view(&payload);
        assert_eq!(scene.nodes.len(), 5);
        assert_eq!(scene.node("n_noname").unwrap().label, "n_noname");
        assert_eq!(scene.node("n_blank").unwrap().label, "n_blank");
        assert_eq!(scene.node("n_null").unwrap().label, "n_null");
        assert_eq!(scene.node("n_num").unwrap().label, "n_num");
        assert_eq!(scene.node("n_ok").unwrap().label, "Index");
        // Missing statement defaults to empty, never panics.
        assert_eq!(scene.node("n_noname").unwrap().statement, "");
    }

    #[test]
    fn projection_skips_garbage_and_duplicate_nodes() {
        let payload = j(r#"{
            "nodes": [
                "not-an-object",
                7,
                null,
                {"name": "missing id"},
                {"id": ""},
                {"id": "  "},
                {"id": "n_one", "name": "One"},
                {"id": "n_one", "name": "One again"},
                {"id": "n_two", "name": "Two"}
            ],
            "edges": [
                {"from": "n_one"},                       
                {"to": "n_two"},                         
                {"from": "n_one", "to": "n_ghost"},      
                {"from": "n_ghost", "to": "n_two"},      
                {"from": "", "to": "n_two"},             
                {"from": "n_one", "to": "n_two"},        
                "junk"
            ],
            "clusters": [
                "junk",
                {"label": "no id", "members": []},
                {"id": "chat_1", "label": 7, "members": ["n_one", 3, null, "n_two"]}
            ]
        }"#);
        let scene = project_graph_view(&payload);
        assert_eq!(scene.nodes.len(), 2);
        // First occurrence wins.
        assert_eq!(scene.node("n_one").unwrap().label, "One");
        assert_eq!(scene.edges.len(), 1);
        assert_eq!(
            (scene.edges[0].from.as_str(), scene.edges[0].to.as_str()),
            ("n_one", "n_two")
        );
        assert_eq!(scene.clusters.len(), 1);
        assert_eq!(scene.clusters[0].label, None);
        assert_eq!(
            scene.clusters[0].members,
            vec!["n_one".to_string(), "n_two".to_string()]
        );
    }

    #[test]
    fn projection_falls_back_to_propositions_when_nodes_absent() {
        let payload = j(r#"{
            "propositions": [
                {"id": "n_p", "name": "Prop"}
            ],
            "edges": [{"from": "n_p", "to": "n_p"}]
        }"#);
        let scene = project_graph_view(&payload);
        assert_eq!(scene.nodes.len(), 1);
        assert_eq!(scene.node("n_p").unwrap().label, "Prop");
        // Non-array `nodes` also falls back.
        let payload2 = j(r#"{
            "nodes": {"bogus": true},
            "propositions": [{"id": "n_p", "name": "Prop"}]
        }"#);
        assert_eq!(project_graph_view(&payload2).nodes.len(), 1);
        // But an explicit empty `nodes` array does NOT fall back.
        let payload3 = j(r#"{
            "nodes": [],
            "propositions": [{"id": "n_p", "name": "Prop"}]
        }"#);
        assert!(project_graph_view(&payload3).is_empty());
    }

    #[test]
    fn projection_empty_ledger_bootstraps_via_incremental_layout() {
        // parity: graph-view.tsx:1316-1320 — an absent ledger runs ONE
        // synchronous `incrementalLayout(nodes, edges, new Map())` with
        // no options; Rust: `lh_core::layout::incremental_layout` with
        // empty `previous` and no clusters. Same input → identical
        // output (seeded, deterministic).
        let payload = j(r#"{
            "nodes": [
                {"id": "n_a", "name": "A"},
                {"id": "n_b", "name": "B"},
                {"id": "n_c", "name": "C"}
            ],
            "edges": [
                {"from": "n_a", "to": "n_b"},
                {"from": "n_b", "to": "n_c"}
            ]
        }"#);
        let scene = project_graph_view(&payload);
        let again = project_graph_view(&payload);
        assert_eq!(scene, again);

        let expected = lh_core::layout::incremental_layout(
            &["n_a".to_string(), "n_b".to_string(), "n_c".to_string()],
            &[
                lh_core::graph::GraphEdge {
                    from: "n_a".to_string(),
                    to: "n_b".to_string(),
                },
                lh_core::graph::GraphEdge {
                    from: "n_b".to_string(),
                    to: "n_c".to_string(),
                },
            ],
            &std::collections::HashMap::new(),
            &[],
        )
        .expect("bootstrap settles");
        let expected: std::collections::HashMap<String, lh_core::graph::Position> =
            expected.into_iter().collect();
        for node in &scene.nodes {
            assert!(!node.has_stored_position, "{}", node.id);
            assert!(node.position.0.is_finite() && node.position.1.is_finite());
            let p = expected[&node.id];
            assert_eq!(node.position, (p.x, p.y), "{}", node.id);
        }

        // A ledger naming only ghost ids filters to empty at the
        // oracle's node join (graph-view.tsx:1301-1306) and therefore
        // bootstraps identically.
        let ghost = j(r#"{
            "nodes": [
                {"id": "n_a", "name": "A"},
                {"id": "n_b", "name": "B"},
                {"id": "n_c", "name": "C"}
            ],
            "edges": [
                {"from": "n_a", "to": "n_b"},
                {"from": "n_b", "to": "n_c"}
            ],
            "positions": {"n_ghost": {"x": 5.0, "y": 5.0}}
        }"#);
        assert_eq!(project_graph_view(&ghost), scene);
    }

    #[test]
    fn projection_straggler_ring_matches_pinned_oracle_spots() {
        // parity: graph-view.tsx:185-219 (`seedMissingNodePositions`)
        // + graph-rename-labels.test.ts:67-120; pinned values are the
        // lh-core `graph_initial_layout` test expectations for the
        // same TS scenario (n1/n2 stored, n_new/n_newer stragglers).
        let payload = j(r#"{
            "nodes": [
                {"id": "n1", "name": "One"},
                {"id": "n2", "name": "Two"},
                {"id": "n_new", "name": "New"},
                {"id": "n_newer", "name": "Newer"}
            ],
            "positions": {
                "n1": {"x": -100.0, "y": 0.0},
                "n2": {"x": 100.0, "y": 40.0},
                "n_ghost": {"x": 10000.0, "y": 10000.0}
            }
        }"#);
        let scene = project_graph_view(&payload);

        // Stored points untouched (and the ghost entry must not widen
        // the ring bbox — the oracle filters the ledger by node id
        // first, graph-view.tsx:1301-1305).
        let n1 = scene.node("n1").unwrap();
        assert!(n1.has_stored_position);
        assert_eq!(n1.position, (-100.0, 0.0));
        let n2 = scene.node("n2").unwrap();
        assert!(n2.has_stored_position);
        assert_eq!(n2.position, (100.0, 40.0));

        // Pinned ring spots: bbox centre (0, 20), radius 160.
        let close = |actual: (f64, f64), expected: (f64, f64), id: &str| {
            assert!(
                (actual.0 - expected.0).abs() < 1e-9,
                "{id}.x got {} want {}",
                actual.0,
                expected.0
            );
            assert!(
                (actual.1 - expected.1).abs() < 1e-9,
                "{id}.y got {} want {}",
                actual.1,
                expected.1
            );
        };
        let new = scene.node("n_new").unwrap();
        assert!(!new.has_stored_position);
        close(new.position, (88.99875726933732, 152.96323252882195), "n_new");
        let newer = scene.node("n_newer").unwrap();
        assert!(!newer.has_stored_position);
        close(
            newer.position,
            (-142.87703336666402, 92.01495217203977),
            "n_newer",
        );
    }

    #[test]
    fn projection_invalid_position_entries_seed_like_missing() {
        use std::collections::HashMap;

        use lh_core::graph::Position;

        // Invalid stored entries count as missing; valid ones are kept
        // verbatim. Golden fixture shape (`positions.json` at
        // learnharness/tests/fixtures/golden-data/graph/positions.json:
        // {"x": -452.69…, "y": -589.35…}).
        let payload = j(r#"{
            "nodes": [
                {"id": "n_good", "name": "Good"},
                {"id": "n_str", "name": "Str"},
                {"id": "n_half", "name": "Half"},
                {"id": "n_arr", "name": "Arr"}
            ],
            "positions": {
                "n_good": {"x": -452.69105982104526, "y": -589.3541178844017},
                "n_str": {"x": "1", "y": 2.0},
                "n_half": {"x": 1.0},
                "n_arr": [1.0, 2.0],
                "n_ghost": {"x": 0.0, "y": 0.0}
            }
        }"#);
        let scene = project_graph_view(&payload);
        let good = scene.node("n_good").unwrap();
        assert!(good.has_stored_position);
        assert_eq!(good.position, (-452.69105982104526, -589.3541178844017));

        // Expected ring from the lh-core law over the single filtered
        // stored point (ghost excluded), same inputs ⇒ exact equality.
        let ids: Vec<String> = ["n_good", "n_str", "n_half", "n_arr"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let mut expected_map: HashMap<String, Position> = [(
            "n_good".to_string(),
            Position {
                x: -452.69105982104526,
                y: -589.3541178844017,
            },
        )]
        .into_iter()
        .collect();
        let seeded =
            lh_core::graph_initial_layout::seed_missing_node_positions(&ids, &mut expected_map);
        assert_eq!(seeded, ["n_str", "n_half", "n_arr"]);

        for id in ["n_str", "n_half", "n_arr"] {
            let node = scene.node(id).unwrap();
            assert!(!node.has_stored_position, "{id} must seed");
            assert!(node.position.0.is_finite() && node.position.1.is_finite());
            assert_ne!(node.position, good.position);
            let p = expected_map[id];
            assert_eq!(node.position, (p.x, p.y), "{id} on the seeded ring");
        }
    }

    #[test]
    fn projection_imp_detection_by_id_and_name() {
        // parity: isImpNodeId = id.startsWith("arg_")
        // (graph-canvas.ts:105); the derived imp node is also named ⟹
        // (lh_core derive_view).
        let payload = j(r#"{
            "nodes": [
                {"id": "arg_x", "name": "anything"},
                {"id": "n_y", "name": "⟹"},
                {"id": "n_z", "name": "Proposition"},
                {"id": "arg", "name": "missing underscore"}
            ]
        }"#);
        let scene = project_graph_view(&payload);
        assert!(scene.node("arg_x").unwrap().is_implication);
        assert!(scene.node("n_y").unwrap().is_implication);
        assert!(!scene.node("n_z").unwrap().is_implication);
        assert!(!scene.node("arg").unwrap().is_implication);
    }

    #[test]
    fn fit_centers_point_and_bounds_graph_inside_box() {
        // Single point: scale 1, centered.
        let fit = fit_graph((10.0, 20.0, 10.0, 20.0), 800.0, 600.0);
        assert_eq!(fit.map((10.0, 20.0)), (400.0, 300.0));

        // Wide graph: both corners land inside the box, graph centered.
        let fit = fit_graph((-1000.0, -100.0, 1000.0, 100.0), 800.0, 600.0);
        let (x0, y0) = fit.map((-1000.0, -100.0));
        let (x1, y1) = fit.map((1000.0, 100.0));
        assert!(x0 >= 0.0 && y0 >= 0.0 && x1 <= 800.0 && y1 <= 600.0);
        assert!(((x0 + x1) / 2.0 - 400.0).abs() < 0.01);
        assert!(((y0 + y1) / 2.0 - 300.0).abs() < 0.01);
        assert!(fit.scale > 0.0 && fit.scale.is_finite());

        // Zero-size box never yields NaN/inf.
        let fit = fit_graph((0.0, 0.0, 5.0, 5.0), 0.0, 0.0);
        assert_eq!(fit.scale, 0.0);
        let (x, y) = fit.map((3.0, 4.0));
        assert!(x.is_finite() && y.is_finite());
    }

    #[test]
    fn radius_clamp_and_label_truncation() {
        assert_eq!(node_radius_px(0.0), NODE_RADIUS_MIN_PX);
        assert_eq!(node_radius_px(f64::NAN), NODE_RADIUS_MIN_PX);
        assert_eq!(node_radius_px(1e9), NODE_RADIUS_MAX_PX);
        assert!((node_radius_px(1.0) - NODE_RADIUS_WORLD as f32).abs() < 0.01);

        assert_eq!(truncate_label("Index", 32), "Index");
        let long = "Relational model (Information Principle)";
        let cut = truncate_label(long, 32);
        assert_eq!(cut.chars().count(), 32);
        assert!(cut.ends_with('…'));
        // Multi-byte chars are never split.
        let uni = truncate_label("⟹⟹⟹⟹⟹", 4);
        assert_eq!(uni, "⟹⟹⟹…");
        assert_eq!(truncate_label("abc", 0), "");
        assert_eq!(truncate_label("abc", 1), "…");
    }

    #[test]
    fn arrow_geometry_oracle_insets() {
        // Direct edge: shaft inset by the disc radius at both ends,
        // arrowhead tip ON the target disc edge, head behind the tip.
        let geo = arrow_geometry(
            (0.0, 0.0),
            (100.0, 0.0),
            GraphEdgeKind::Direct,
            10.0,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        )
        .expect("geometry");
        assert_eq!(geo.shaft_from, (10.0, 0.0));
        assert_eq!(geo.tip, (90.0, 0.0));
        assert_eq!(geo.shaft_to.0, 90.0 - ARROWHEAD_LENGTH_PX);
        assert_eq!(geo.left.1 - geo.right.1, ARROWHEAD_WIDTH_PX);
        assert_eq!(geo.left.0, geo.right.0);

        // Into implication: headless, shaft runs to the imp center.
        let geo = arrow_geometry(
            (0.0, 0.0),
            (100.0, 0.0),
            GraphEdgeKind::IntoImplication,
            10.0,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        )
        .expect("geometry");
        assert_eq!(geo.shaft_from, (10.0, 0.0));
        assert_eq!(geo.shaft_to, geo.tip);
        assert_eq!(geo.tip, (100.0, 0.0));
        assert!(!GraphEdgeKind::IntoImplication.has_arrowhead());

        // Out of implication: starts at the imp center, headed.
        let geo = arrow_geometry(
            (0.0, 0.0),
            (100.0, 0.0),
            GraphEdgeKind::FromImplication,
            10.0,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        )
        .expect("geometry");
        assert_eq!(geo.shaft_from, (0.0, 0.0));
        assert_eq!(geo.tip, (90.0, 0.0));
        assert!(GraphEdgeKind::FromImplication.has_arrowhead());

        // Degenerate: coincident points and fully-inset shafts skip.
        assert!(
            arrow_geometry(
                (5.0, 5.0),
                (5.0, 5.0),
                GraphEdgeKind::Direct,
                10.0,
                ARROWHEAD_LENGTH_PX,
                ARROWHEAD_WIDTH_PX,
            )
            .is_none()
        );
        assert!(
            arrow_geometry(
                (0.0, 0.0),
                (15.0, 0.0),
                GraphEdgeKind::Direct,
                10.0,
                ARROWHEAD_LENGTH_PX,
                ARROWHEAD_WIDTH_PX,
            )
            .is_none()
        );
    }

    #[test]
    fn world_bounds_and_lookup() {
        let scene = project_graph_view(&sample_payload());
        let (min_x, min_y, max_x, max_y) = scene.world_bounds().expect("bounds");
        assert!(min_x <= -100.0 && max_x >= 200.0);
        assert!(min_y <= -60.0 && max_y >= 50.0);
        assert!(scene.node("n_nope").is_none());
    }
}
