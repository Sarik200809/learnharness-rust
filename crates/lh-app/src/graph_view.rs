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
//! - Camera (phase 2, GCAM): [`GraphCameraState`] owns `{k, x, y}`
//!   (`screen = world·k + (x, y)`) beside the app's graph state. At rest
//!   (untouched) it equals [`fit_graph`] exactly — the fit transform is
//!   the at-rest camera and the fallback before the first real size.
//!   Oracle law (`graph-canvas.ts`): `scaleExtent [0.02, 40]` (`:698`);
//!   wheel zoom-to-cursor with d3-zoom's own sensitivity
//!   `delta = -deltaY * (deltaMode === 1 ? 0.05 : deltaMode ? 1 : 0.002)`,
//!   target `k` clamped to the extent (`:942-946`), glide-anchored at
//!   the cursor (`:1210-1212`); dblclick zoom DISABLED (`:708`);
//!   `hasFit` — fit once on first real size / first non-empty data,
//!   never refit over a user/restored camera (`:789,750,895-907`);
//!   resize with a fitted camera CENTER-ANCHORS (same world point under
//!   the new center, same `k`) instead of refitting (`:747-761`).
//!   Interactions land on the graph container (wheel + background drag
//!   pan; node hit divs stop mousedown propagation so a node press
//!   never starts a pan — the Rust graph has no node-drag physics, so
//!   the oracle's node-drag branch `graph-canvas.ts:990-1012` has no
//!   Rust counterpart and node clicks stay plain clicks). Any applied
//!   camera change dismisses the detail card like the oracle's
//!   `onCameraMove` (`graph-view.tsx:1400-1404`): user wheel/pan AND
//!   the resize center-anchor / first fit, which the oracle also
//!   applies through d3-zoom so the zoom event (and dismissal) fires
//!   "exactly as with any other camera change" (`graph-canvas.ts:754-755`,
//!   `:1214-1215`). Persistence: the oracle stores the camera per-device
//!   in `localStorage["lh.graph.camera.v1"]`
//!   (`graph-view.tsx:128,1334-1368`), deliberately NOT the settings
//!   ledger; no per-device KV seam exists in lh-app yet, so the Rust
//!   camera is transient per app session (recorded deviation
//!   candidate; [`GraphCamera::validated`] keeps the oracle restore
//!   validation ready for a future seam). Remaining gaps: label
//!   wrapping / the labelZoom ladder panel, and camera persistence.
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
//! - Selection is shown as an accent ring on the canvas plus the node
//!   detail card ([`render_node_detail`]). Phase 3b anchors the card
//!   below the clicked node via the pure [`detail_card_position`] law
//!   (gap 12, margin 8, flip above near the bottom, horizontal clamp —
//!   `observeNodeCardPosition`, `graph-view.tsx:941-964`), computed
//!   from the current effective camera transform (fit at rest; the
//!   oracle's camera-move dismissal, `:1400-1404`, is wired in GCAM —
//!   wheel/pan/resize-anchor camera moves clear the selection via the
//!   camera callbacks in `app_view.rs`). Card height comes from the
//!   pure [`detail_card_size_estimate`] (the oracle measures the real
//!   card with a `ResizeObserver`, `:960-962`; the estimate can err
//!   near the flip threshold — a recorded deviation candidate).
//!   Dismissals: empty-stage click (`:1382`, the background hit layer
//!   in [`render_graph_scene_sized`]) and a Rust-only X button (kept
//!   from 3a; the oracle card has none) plus a Rust-only Esc close
//!   (root key handler in `app_view.rs`, after dictation/stage).
//!   Session rows navigate to their chat (the oracle's
//!   `propositionSessionHref` message anchor,
//!   `src/core/session-navigation.ts:23-26`, has no Rust equivalent —
//!   there is no message-id scroll-to yet, so navigation is chat-only).
//!   Markdown rendering of name/statement remains a later wave.
//! - Error states are the caller's: `graph_view()` returning `Err` never
//!   reaches this module.
//!
//! Hit-testing choice: GPUI `canvas` elements receive no mouse events and
//! there is no bounds hook at element-construction time, so — as the
//! brief allows — each proposition node gets an invisible absolutely
//! positioned `div` over the canvas, sized disc + the oracle's
//! `PICKING_PAD = 10` (`graph-canvas.ts:317`). Because the component is a
//! fixed bounded box, the effective camera transform (and therefore
//! every hit div) is computable at construction time from the
//! app-owned [`GraphCameraState`]; a measuring canvas inside the
//! container (stage idiom) feeds real bounds back for wheel-focus
//! conversion and the resize lifecycle.

#![allow(dead_code)]

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use gpui_kit::assets::IconName as LucideIcon;
use gpui_kit::component::{h_flex, v_flex, Icon};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::Value;

use lh_core::graph::{GraphEdge as CoreGraphEdge, Position as CorePosition};
use lh_core::graph_initial_layout::seed_missing_node_positions;
use lh_core::layout::incremental_layout;

use crate::stage::{bounds_snapshot, scroll_delta_y_line, viewport_focus, StageBoundsSlot};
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
/// Detail-card width (px). parity: `w-80` (`graph-view.tsx:1674`).
pub const DETAIL_CARD_WIDTH_PX: f32 = 320.0;
/// Detail-card sources heading. parity: `graph-view.tsx:1679`.
pub const DETAIL_SESSIONS_HEADING: &str = "Sessions";
/// Detail-card empty-sources line. parity: `graph-view.tsx:1708`.
pub const DETAIL_NO_SESSIONS: &str = "No sessions recorded.";
/// Placement margin (px) kept from every container edge. parity:
/// `margin = 8` (`graph-view.tsx:945`), also the `1rem` inset in
/// `max-w-[calc(100%-1rem)]` terms of the oracle card (`:1674`).
pub const DETAIL_CARD_MARGIN_PX: f32 = 8.0;
/// Vertical gap (px) between the anchor node and the card. parity:
/// `gap = 12` (`graph-view.tsx:946`).
pub const DETAIL_CARD_GAP_PX: f32 = 12.0;
/// Card padding (px, each side). parity: `p-4` (`graph-view.tsx:1674`).
pub const DETAIL_CARD_PADDING_PX: f32 = 16.0;
/// Name line height (px). parity: `text-sm` at leading 1.375
/// (`graph-view.tsx:925`; `.lh-prose-size`/leading overrides).
pub const DETAIL_NAME_LINE_HEIGHT_PX: f32 = 19.25;
/// Statement line height (px). parity: `text-xs` at leading 1.625
/// (`graph-view.tsx:931`).
pub const DETAIL_STATEMENT_LINE_HEIGHT_PX: f32 = 19.5;
/// Approx chars per wrapped name line at 14px in the card's name
/// column (Ru: card content 286px, minus the close button 14px + gap
/// 8px ⇒ ~264px at ~7px/char). Estimate only — see
/// [`detail_card_height_estimate`].
pub const DETAIL_NAME_CHARS_PER_LINE: usize = 37;
/// Approx chars per wrapped statement line at 12px across the card
/// content column (286px at ~6px/char). Estimate only.
pub const DETAIL_STATEMENT_CHARS_PER_LINE: usize = 47;
/// Margin above the sources block (px). parity: `mt-3`
/// (`graph-view.tsx:1678,1708`).
pub const DETAIL_SOURCES_MARGIN_PX: f32 = 12.0;
/// Gap (px) between the sources heading and rows, and between rows.
/// parity: `gap-1` (`graph-view.tsx:1678`).
pub const DETAIL_SOURCE_GAP_PX: f32 = 4.0;
/// Approx height of one sources heading / empty-sources line at
/// `text-xs` with the default line height. Estimate only.
pub const DETAIL_SOURCES_LINE_HEIGHT_PX: f32 = 16.0;
/// Approx height of one source row: `py-1.5` (12px) plus one
/// `text-sm` line (~20px), single-line truncated. Estimate only.
pub const DETAIL_SOURCE_ROW_HEIGHT_PX: f32 = 32.0;

// ─── Projection ─────────────────────────────────────────────────────────────

/// Whether a detail-card source is a real session or an imported file.
/// parity: the two render branches at `graph-view.tsx:1683-1704`
/// (file = static path entry, session = deep-linkable provenance).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphSourceKind {
    /// A chat id resolved through the payload `sessions` map (label =
    /// chat title, falling back to the id — `graph-view.tsx:1701`).
    Session,
    /// A notes-source id resolved through `fileSources` (label = the
    /// file path — `graph-view.tsx:1688`).
    File,
}

/// One resolved provenance source for the detail card: its raw id, the
/// display label (session title or file path, id when unresolved), and
/// its kind. parity: `snapshot.nodeSessions[node.id]` joined with the
/// `sessions`/`fileSources` maps (`graph-view.tsx:1378,1680-1704`;
/// `graphSnapshot` `nodeSessions` law, `core/graph.ts:553-557`).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphSourceView {
    pub id: String,
    pub label: String,
    pub kind: GraphSourceKind,
}

/// One canvas node. `label` is the node's `name`, falling back to the id
/// when the name is missing/blank/non-string (a tolerant-projection rule
/// for this phase; `graph_view` itself always ships a string name).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphNodeView {
    pub id: String,
    pub label: String,
    pub statement: String,
    /// Extractor aliases as shipped (string entries verbatim, payload
    /// order). Projected for the detail model; the oracle card does NOT
    /// render aliases (`graph-view.tsx:1676` shows name/statement only),
    /// so this is a phase-3b seam, not card copy.
    pub aliases: Vec<String>,
    /// Provenance source ids (`chatId`s), first-seen order, deduped.
    /// The unfiltered provenance list; the card's "Sessions" entries are
    /// [`GraphNodeView::sources`] (resolved + known-filtered when the
    /// payload carries the maps, oracle `nodeSessions` law).
    pub session_ids: Vec<String>,
    /// Resolved detail-card sources (see [`GraphSourceView`]).
    pub sources: Vec<GraphSourceView>,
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

    /// Distinct proposition neighbours of `id`, first-seen order along
    /// the scene's edge list. Two propositions are neighbours when a
    /// direct edge joins them or they share an implication junction
    /// (premise/conclusion co-members of one `arg_` node — the canvas
    /// fan-out of one logical chain, `derive_view`). Self-loops never
    /// list the node itself. For an implication id, returns the
    /// propositions touching it; unknown ids return empty. The oracle
    /// card shows no neighbours (`graph-view.tsx:1676-1709`); this is
    /// the pure seam phase 3b builds on.
    pub fn neighbor_ids(&self, id: &str) -> Vec<String> {
        fn link(map: &mut HashMap<String, Vec<String>>, a: &str, b: &str) {
            if a == b {
                return;
            }
            for (from, to) in [(a, b), (b, a)] {
                let entry = map.entry(from.to_string()).or_default();
                if !entry.iter().any(|n| n == to) {
                    entry.push(to.to_string());
                }
            }
        }
        let by_id: HashMap<&str, &GraphNodeView> =
            self.nodes.iter().map(|n| (n.id.as_str(), n)).collect();
        let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
        // Propositions touching each implication node, encounter order.
        let mut imp_order: Vec<String> = Vec::new();
        let mut imp_props: HashMap<String, Vec<String>> = HashMap::new();
        for edge in &self.edges {
            let prop = |node_id: &str| {
                by_id
                    .get(node_id)
                    .map(|n| !n.is_implication)
                    .unwrap_or(false)
            };
            match edge.kind {
                GraphEdgeKind::Direct => {
                    if prop(&edge.from) && prop(&edge.to) {
                        link(&mut adjacency, &edge.from, &edge.to);
                    }
                }
                GraphEdgeKind::IntoImplication => {
                    let entry = imp_props.entry(edge.to.clone()).or_default();
                    if imp_order.iter().all(|i| i != &edge.to) {
                        imp_order.push(edge.to.clone());
                    }
                    if prop(&edge.from) && !entry.iter().any(|n| n == &edge.from) {
                        entry.push(edge.from.clone());
                    }
                }
                GraphEdgeKind::FromImplication => {
                    let entry = imp_props.entry(edge.from.clone()).or_default();
                    if imp_order.iter().all(|i| i != &edge.from) {
                        imp_order.push(edge.from.clone());
                    }
                    if prop(&edge.to) && !entry.iter().any(|n| n == &edge.to) {
                        entry.push(edge.to.clone());
                    }
                }
            }
        }
        if let Some(props) = imp_props.get(id) {
            return props.clone();
        }
        for imp_id in &imp_order {
            let props = &imp_props[imp_id];
            for (i, a) in props.iter().enumerate() {
                for b in &props[i + 1..] {
                    link(&mut adjacency, a, b);
                }
            }
        }
        adjacency.get(id).cloned().unwrap_or_default()
    }

    /// The detail-card model for `id`: `None` when the id is unknown or
    /// names an implication node (implication nodes are pure geometry,
    /// never picked — `graph-canvas.ts:1091`). Pure projection of the
    /// node plus its resolved sources and proposition neighbours.
    /// parity: the `Selection` the oracle builds on click
    /// (`graph-view.tsx:245-253,1372-1380`) — node + `nodeSessions`
    /// source ids; the anchor is a placement concern (phase 3b).
    pub fn node_detail(&self, id: &str) -> Option<GraphNodeDetail> {
        let node = self.node(id)?;
        if node.is_implication {
            return None;
        }
        let neighbor_ids = self.neighbor_ids(id);
        let neighbor_labels = neighbor_ids
            .iter()
            .filter_map(|nid| self.node(nid))
            .map(|n| n.label.clone())
            .collect();
        Some(GraphNodeDetail {
            id: node.id.clone(),
            name: node.label.clone(),
            statement: node.statement.clone(),
            aliases: node.aliases.clone(),
            sources: node.sources.clone(),
            neighbor_ids,
            neighbor_labels,
        })
    }
}

/// The pure detail-card model (see [`GraphScene::node_detail`]). The
/// oracle card renders `name`, `statement` and `sources` only
/// (`graph-view.tsx:1676-1709`); `aliases` and the neighbour lists are
/// projected seams with no card copy yet.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphNodeDetail {
    pub id: String,
    /// Node display name (the node's `name`, id fallback applied at
    /// projection). parity: `selected.node.name` (`graph-view.tsx:1676`).
    pub name: String,
    /// Full statement text, unwrapped on the card.
    /// parity: `selected.node.statement` (`graph-view.tsx:1676`).
    pub statement: String,
    /// Extractor aliases (projected; not rendered — see struct docs).
    pub aliases: Vec<String>,
    /// Resolved provenance sources, card order (`nodeSessions` order).
    pub sources: Vec<GraphSourceView>,
    /// Distinct neighbouring proposition ids (see
    /// [`GraphScene::neighbor_ids`]; not rendered yet).
    pub neighbor_ids: Vec<String>,
    /// Neighbour display labels, parallel to `neighbor_ids`.
    pub neighbor_labels: Vec<String>,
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
/// runs. Extra payload keys are ignored. Detail sources (phase 3a)
/// resolve through `sessions`/`fileSources`/`nodeSessions` when
/// present (see the map parsing in the body); non-object maps and
/// non-string entries degrade to empty/id labels, never a failure.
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

    // Detail-card source maps (phase 3a): `sessions` (chat id → title)
    // and `fileSources` (notes id → file path) resolve labels;
    // `nodeSessions` (node id → known source ids) is the oracle card's
    // source list verbatim (`graph-view.tsx:1378`;
    // `core/graph.ts:538-557`). Non-object/non-string entries are
    // dropped (tolerant projection; the server always ships strings).
    let string_map = |key: &str| -> HashMap<String, String> {
        root.get(key)
            .and_then(Value::as_object)
            .map(|map| {
                map.iter()
                    .filter_map(|(id, v)| v.as_str().map(|s| (id.clone(), s.to_string())))
                    .collect()
            })
            .unwrap_or_default()
    };
    let session_titles = string_map("sessions");
    let file_sources = string_map("fileSources");
    let node_sessions_present = root
        .get("nodeSessions")
        .and_then(Value::as_object)
        .is_some();
    let node_sessions: HashMap<String, Vec<String>> = root
        .get("nodeSessions")
        .and_then(Value::as_object)
        .map(|map| {
            map.iter()
                .map(|(node_id, v)| {
                    let ids = v
                        .as_array()
                        .map(|arr| {
                            arr.iter()
                                .filter_map(Value::as_str)
                                .filter(|s| !s.is_empty())
                                .map(str::to_string)
                                .collect()
                        })
                        .unwrap_or_default();
                    (node_id.clone(), ids)
                })
                .collect()
        })
        .unwrap_or_default();
    // Fallback filtering (only when `nodeSessions` is absent entirely):
    // provenance ids resolve to known sources when either label map is
    // present, mirroring the server's known-only filter
    // (`core/graph.ts:555`); with no maps at all nothing can be
    // filtered, so provenance ids stand with id labels.
    let any_source_map = root.get("sessions").and_then(Value::as_object).is_some()
        || root.get("fileSources").and_then(Value::as_object).is_some();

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
        // Aliases: string entries verbatim (phase-3a detail seam; the
        // server's merged `getGraph` aliases ride the payload as-is).
        let aliases: Vec<String> = node
            .get("aliases")
            .and_then(Value::as_array)
            .map(|arr| {
                arr.iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect()
            })
            .unwrap_or_default();
        // Resolved card sources: `nodeSessions` when the payload
        // carries the map (oracle law — a node absent from it has no
        // sources, `graph-view.tsx:1378` `?? []`), else the provenance
        // fallback above. Ids dedupe first-seen; file wins the kind
        // when an id somehow sits in both maps (the oracle render
        // checks `fileSources` first, `graph-view.tsx:1683`).
        let source_ids: Vec<String> = if node_sessions_present {
            node_sessions.get(id).cloned().unwrap_or_default()
        } else {
            session_ids
                .iter()
                .filter(|sid| {
                    !any_source_map
                        || session_titles.contains_key(sid.as_str())
                        || file_sources.contains_key(sid.as_str())
                })
                .cloned()
                .collect()
        };
        let mut sources: Vec<GraphSourceView> = Vec::new();
        for sid in source_ids {
            if sources.iter().any(|s| s.id == sid) {
                continue;
            }
            let (label, kind) = if let Some(path) = file_sources.get(&sid) {
                (path.clone(), GraphSourceKind::File)
            } else if let Some(title) = session_titles.get(&sid) {
                (title.clone(), GraphSourceKind::Session)
            } else {
                (sid.clone(), GraphSourceKind::Session)
            };
            sources.push(GraphSourceView {
                id: sid,
                label,
                kind,
            });
        }
        let is_implication = id.starts_with("arg_") || name == "⟹";
        nodes.push(GraphNodeView {
            id: id.to_string(),
            label,
            statement,
            aliases,
            session_ids,
            sources,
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
            if let Ok(settled) = incremental_layout(&node_ids, &layout_edges, &HashMap::new(), &[])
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

// ─── Graph camera (GCAM, pure) ──────────────────────────────────────────────
// parity: `GraphCanvasRenderer` camera law in
// `learnharness/components/graph-canvas.ts` (d3-zoom behavior `:697-711`,
// custom wheel `:940-951`, glide anchor `:1199-1221`, `fit()` `:895-907`,
// ResizeObserver `:740-768`, `hasFit` `:592-593`) and the persistence /
// restore validation in `components/graph-view.tsx:128,1338-1352`. The
// GPUI element has no rAF loop, so wheel zoom applies the glide's
// endpoint instantly (same cursor-anchored final transform); pan is
// 1:1 from drag deltas exactly as d3-zoom's drag translates.

/// d3-zoom `scaleExtent` lower bound. parity:
/// `graph-canvas.ts:698` (also the wheel clamp `:946`).
pub const CAMERA_MIN_K: f64 = 0.02;
/// d3-zoom `scaleExtent` upper bound. parity:
/// `graph-canvas.ts:698` (also the wheel clamp `:946`).
pub const CAMERA_MAX_K: f64 = 40.0;
/// Pointer travel (px) past which a press becomes a drag/pan rather
/// than a click. parity: `CLICK_SLOP` (`graph-canvas.ts:320`), applied
/// at `:960` (node drag) and `:1050` (background click-vs-pan).
pub const CLICK_SLOP_PX: f64 = 4.0;
/// Minimum viewport side (px) for a fit — the oracle refuses to fit
/// into an unlaid-out canvas. parity: `fit()` guard
/// (`graph-canvas.ts:899`) and `refreshFitZoom` (`:916`).
pub const CAMERA_FIT_MIN_PX: f64 = 10.0;

/// Wheel sensitivity by DOM `deltaMode`: line mode (`1`) scales by
/// 0.05, any other nonzero mode (page) by 1, pixel mode (`0`) by
/// 0.002. parity: `graph-canvas.ts:942`.
pub fn graph_wheel_rate(delta_mode: u32) -> f64 {
    if delta_mode == 1 {
        0.05
    } else if delta_mode != 0 {
        1.0
    } else {
        0.002
    }
}

/// Wheel zoom factor for one wheel event: `exp(-deltaY * rate)`.
/// parity: d3-zoom's own sensitivity as pinned at
/// `graph-canvas.ts:939-946` (`delta = -e.deltaY * rate`, then
/// `k * exp(delta)`); the oracle's `node_modules/d3-zoom` is not
/// vendored in this repo, so the renderer's own formula is the pin.
/// GPUI `ScrollDelta` has no page mode: `Lines` maps to mode 1 and
/// `Pixels` to mode 0 (see [`graph_wheel_factor`]).
pub fn graph_wheel_factor_mode(delta_y: f64, delta_mode: u32) -> f64 {
    (-delta_y * graph_wheel_rate(delta_mode)).exp()
}

/// GPUI-facing wheel factor: line-mode deltas use the `deltaMode === 1`
/// rate, pixel deltas the pixel rate. parity: `graph-canvas.ts:942`
/// (see [`graph_wheel_factor_mode`]).
pub fn graph_wheel_factor(delta_y: f64, line_mode: bool) -> f64 {
    graph_wheel_factor_mode(delta_y, if line_mode { 1 } else { 0 })
}

/// One camera transform `{k, x, y}`: `screen = world·k + (x, y)`,
/// element-relative px. parity: d3-zoom's `ZoomTransform`
/// (`graph-canvas.ts:591,736,759,905,1218`) and the persisted shape
/// (`graph-view.tsx:128`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GraphCamera {
    pub k: f64,
    pub x: f64,
    pub y: f64,
}

impl GraphCamera {
    /// Restore validation: `k` finite and `> 0`, `x`/`y` finite —
    /// anything else is rejected so the caller falls back to fit.
    /// parity: constructor `initialCamera` check
    /// (`graph-canvas.ts:728-731`) and the localStorage parse check
    /// (`graph-view.tsx:1343-1348`). Note the extent clamp is NOT
    /// applied here (the oracle validates `k > 0` only).
    pub fn validated(k: f64, x: f64, y: f64) -> Option<Self> {
        if k.is_finite() && k > 0.0 && x.is_finite() && y.is_finite() {
            Some(Self { k, x, y })
        } else {
            None
        }
    }

    /// Camera from a fit transform (the at-rest camera).
    pub fn from_fit(fit: GraphFit) -> Self {
        Self {
            k: fit.scale,
            x: fit.offset_x,
            y: fit.offset_y,
        }
    }

    /// This camera as the screen-mapping [`GraphFit`] the paint path
    /// consumes (`scale = k`, offsets = `x`/`y`).
    pub fn to_fit(self) -> GraphFit {
        GraphFit {
            scale: self.k,
            offset_x: self.x,
            offset_y: self.y,
        }
    }

    /// Map a world point to element-relative screen px.
    pub fn map(&self, point: (f64, f64)) -> (f32, f32) {
        self.to_fit().map(point)
    }

    /// Inverse map: the world point under a screen point. A degenerate
    /// `k` (zero-fit box) has no inverse; `(0, 0)` is returned rather
    /// than NaN geometry downstream.
    pub fn world_at(&self, screen: (f64, f64)) -> (f64, f64) {
        if self.k.is_finite() && self.k > 0.0 {
            ((screen.0 - self.x) / self.k, (screen.1 - self.y) / self.k)
        } else {
            (0.0, 0.0)
        }
    }

    /// Translate the camera by a screen-space drag delta (1:1 — d3-zoom
    /// pan). Returns true when the camera actually moved. Non-finite
    /// deltas never move.
    pub fn pan_by(&mut self, dx: f64, dy: f64) -> bool {
        if !dx.is_finite() || !dy.is_finite() || (dx == 0.0 && dy == 0.0) {
            return false;
        }
        let (next_x, next_y) = (self.x + dx, self.y + dy);
        if next_x.is_finite() && next_y.is_finite() {
            self.x = next_x;
            self.y = next_y;
            true
        } else {
            false
        }
    }

    /// Wheel zoom anchored at the cursor (`focus`, element-relative
    /// px): the world point under the cursor stays under it. The new
    /// `k` is clamped to [`CAMERA_MIN_K`, `CAMERA_MAX_K`]. parity:
    /// wheel target (`graph-canvas.ts:944-947`) applied through the
    /// glide anchor `x = tx - (tx - x)·(k'/k)` (`:1210-1212`) — this
    /// applies that endpoint in one step (no rAF glide in GPUI).
    /// Returns true when the camera actually changed.
    pub fn zoom_to_cursor(&mut self, focus: (f64, f64), delta_y: f64, line_mode: bool) -> bool {
        if !focus.0.is_finite()
            || !focus.1.is_finite()
            || !delta_y.is_finite()
            || !(self.k.is_finite() && self.k > 0.0)
        {
            return false;
        }
        let factor = graph_wheel_factor(delta_y, line_mode);
        let new_k = (self.k * factor).clamp(CAMERA_MIN_K, CAMERA_MAX_K);
        if !new_k.is_finite() || new_k == self.k {
            return false;
        }
        let scale = new_k / self.k;
        let new_x = focus.0 - (focus.0 - self.x) * scale;
        let new_y = focus.1 - (focus.1 - self.y) * scale;
        if new_x.is_finite() && new_y.is_finite() {
            self.k = new_k;
            self.x = new_x;
            self.y = new_y;
            true
        } else {
            false
        }
    }
}

/// What a resize sync did to the camera, so the caller can fire the
/// oracle's camera-move side effects (detail-card dismissal) exactly
/// when a transform was applied through the zoom behavior. parity:
/// every `zoomBehavior.transform` application dispatches the zoom
/// event → `onCameraMove` (`graph-canvas.ts:699-703`), including the
/// first `fit()` (`:903-906`) and the resize center-anchor (`:757-760`,
/// "d3 state, persistence, card-dismiss all agree", `:754-755`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GraphCameraResizeOutcome {
    /// No camera yet and the new size fit the graph (`hasFit` set).
    Fitted,
    /// A fitted camera was center-anchored to the new size (same `k`,
    /// world point under the center preserved) — never a refit.
    CenterAnchored,
    /// Nothing applied (same size, too-small size, or no data yet).
    Unchanged,
}

impl GraphCameraResizeOutcome {
    /// True when a camera transform was applied — the oracle fires
    /// `onCameraMove` (dismissal + persistence) for both applied
    /// outcomes. parity: `graph-canvas.ts:703,754-755,1214-1215`.
    pub fn camera_move_fires(self) -> bool {
        !matches!(self, GraphCameraResizeOutcome::Unchanged)
    }
}

/// In-flight background drag (window coords; only deltas are used).
#[derive(Debug, Clone, Copy, PartialEq)]
struct GraphDragState {
    /// Press point (window px).
    down: (f64, f64),
    /// Last move point (window px).
    last: (f64, f64),
}

/// App-owned graph camera state: the fitted/restored/user camera plus
/// the lifecycle flags the oracle keeps on the renderer (`hasFit`,
/// last-synced viewport size) and the transient drag. Constructed
/// unfit: the effective transform falls back to [`fit_graph`] until
/// the first real size fits it — at rest the paint is therefore
/// byte-identical to the pre-camera fit-only renderer.
#[derive(Debug, Clone, PartialEq)]
pub struct GraphCameraState {
    camera: Option<GraphCamera>,
    has_fit: bool,
    user_adjusted: bool,
    viewport_w: f64,
    viewport_h: f64,
    drag: Option<GraphDragState>,
}

impl Default for GraphCameraState {
    fn default() -> Self {
        Self::new()
    }
}

impl GraphCameraState {
    /// Unfit state: no camera, no fit yet, zero viewport (the oracle
    /// renderer's constructor state before the first ResizeObserver
    /// callback, `graph-canvas.ts:591-598`).
    pub fn new() -> Self {
        Self {
            camera: None,
            has_fit: false,
            user_adjusted: false,
            viewport_w: 0.0,
            viewport_h: 0.0,
            drag: None,
        }
    }

    /// Restored-camera state (oracle `initialCamera`: `hasFit` set so
    /// neither resize nor new data re-fits over it,
    /// `graph-canvas.ts:727-738`). The viewport stays zero until the
    /// first size sync, which then keeps the camera verbatim (the
    /// oracle's `prevW > 0` guard, `:756`).
    pub fn restored(camera: GraphCamera) -> Self {
        Self {
            camera: Some(camera),
            has_fit: true,
            user_adjusted: true,
            viewport_w: 0.0,
            viewport_h: 0.0,
            drag: None,
        }
    }

    /// Restored state from raw parts via [`GraphCamera::validated`]:
    /// invalid input yields the unfit state (fit fallback). parity:
    /// `graph-view.tsx:1343-1352` (corrupt entry → renderer fits).
    pub fn restored_validated(k: f64, x: f64, y: f64) -> Self {
        match GraphCamera::validated(k, x, y) {
            Some(camera) => Self::restored(camera),
            None => Self::new(),
        }
    }

    /// The live camera, if fitted/restored/user-applied.
    pub fn camera(&self) -> Option<GraphCamera> {
        self.camera
    }

    /// True once a fit (or restore) has happened — the oracle's
    /// `hasFit` (`graph-canvas.ts:593`).
    pub fn has_fit(&self) -> bool {
        self.has_fit
    }

    /// True when the user (or a restore) moved the camera — a resize
    /// then center-anchors instead of refitting.
    pub fn user_adjusted(&self) -> bool {
        self.user_adjusted
    }

    /// True while a background drag is in flight (cursor affordance).
    pub fn is_dragging(&self) -> bool {
        self.drag.is_some()
    }

    /// The transform to paint/hit-test with: the live camera when
    /// present, else the fit of `bounds` into `width × height` — the
    /// pre-GCAM fit-only mapping, so an untouched camera paints
    /// exactly as before.
    pub fn effective_fit(&self, bounds: (f64, f64, f64, f64), width: f32, height: f32) -> GraphFit {
        match self.camera {
            Some(camera) => camera.to_fit(),
            None => fit_graph(bounds, width, height),
        }
    }

    /// Fit once, when neither a restored/user camera nor a prior fit
    /// exists and the box is real (`>= 10px` a side). parity: `fit()`
    /// (`graph-canvas.ts:895-907`) as called from `setData` (`:789`)
    /// and the ResizeObserver (`:750`). Returns true when fitted.
    /// The fitting box is the component box, and the fit itself is
    /// [`fit_graph`] (the Rust at-rest camera — see module docs).
    pub fn ensure_fit(&mut self, bounds: (f64, f64, f64, f64), width: f64, height: f64) -> bool {
        if self.has_fit || self.camera.is_some() {
            return false;
        }
        if !(width >= CAMERA_FIT_MIN_PX && height >= CAMERA_FIT_MIN_PX) {
            return false;
        }
        self.camera = Some(GraphCamera::from_fit(fit_graph(
            bounds,
            width as f32,
            height as f32,
        )));
        self.has_fit = true;
        true
    }

    /// Resize lifecycle for a newly measured viewport size. parity:
    /// the ResizeObserver callback (`graph-canvas.ts:740-768`):
    /// capture the world point under the PRE-resize center, sync the
    /// size, then fit when `!hasFit`, else center-anchor the same
    /// world point under the new center at the same `k`. A user camera
    /// is therefore never refit, only re-anchored. `bounds` is the
    /// current world bbox (only needed for the first fit).
    pub fn on_resize(
        &mut self,
        new_w: f64,
        new_h: f64,
        bounds: Option<(f64, f64, f64, f64)>,
    ) -> GraphCameraResizeOutcome {
        if !(new_w.is_finite() && new_h.is_finite() && new_w > 0.0 && new_h > 0.0) {
            return GraphCameraResizeOutcome::Unchanged;
        }
        let (prev_w, prev_h) = (self.viewport_w, self.viewport_h);
        let outcome = if !self.has_fit {
            match bounds {
                Some(bounds) if self.ensure_fit(bounds, new_w, new_h) => {
                    GraphCameraResizeOutcome::Fitted
                }
                _ => GraphCameraResizeOutcome::Unchanged,
            }
        } else if prev_w > 0.0 && prev_h > 0.0 && (new_w != prev_w || new_h != prev_h) {
            match self.camera {
                Some(mut camera) => {
                    // World point under the pre-resize center
                    // (`(prevW/2 - tx)/k`, `:747-748`), re-anchored
                    // under the new center (`:759`).
                    let world = camera.world_at((prev_w / 2.0, prev_h / 2.0));
                    camera.x = new_w / 2.0 - world.0 * camera.k;
                    camera.y = new_h / 2.0 - world.1 * camera.k;
                    if camera.x.is_finite() && camera.y.is_finite() {
                        self.camera = Some(camera);
                        GraphCameraResizeOutcome::CenterAnchored
                    } else {
                        GraphCameraResizeOutcome::Unchanged
                    }
                }
                None => GraphCameraResizeOutcome::Unchanged,
            }
        } else {
            GraphCameraResizeOutcome::Unchanged
        };
        self.viewport_w = new_w;
        self.viewport_h = new_h;
        outcome
    }

    /// Begin a background drag at a window point. parity: empty-stage
    /// `pointerdown` (`graph-canvas.ts:1013-1014`) — node presses never
    /// reach here (node hit divs stop mousedown propagation, the
    /// `preventDefault` equivalent of `:990-996` for the pan path).
    /// A drag also cancels any pending wheel glide in the oracle;
    /// the instant GPUI wheel has no glide to cancel.
    pub fn drag_start(&mut self, x: f64, y: f64) {
        if x.is_finite() && y.is_finite() {
            self.drag = Some(GraphDragState {
                down: (x, y),
                last: (x, y),
            });
        }
    }

    /// Continue a background drag: pan by the 1:1 delta since the last
    /// move point (d3-zoom drag translate). Returns true when the
    /// camera moved (the caller fires the camera-move dismissal).
    /// parity: d3-zoom pan via the zoom event (`graph-canvas.ts:699-703`).
    pub fn drag_move(&mut self, x: f64, y: f64) -> bool {
        let Some(drag) = self.drag.as_mut() else {
            return false;
        };
        if !x.is_finite() || !y.is_finite() {
            return false;
        }
        let (dx, dy) = (x - drag.last.0, y - drag.last.1);
        drag.last = (x, y);
        self.pan_by(dx, dy)
    }

    /// End a background drag. Returns true when a drag was active and
    /// travelled past [`CLICK_SLOP_PX`] — the oracle's click-vs-pan
    /// suppression test (`graph-canvas.ts:1048-1050`). (In GPUI the
    /// trailing background click still fires, but any pan past slop
    /// already dismissed the selection via the camera-move path, so
    /// its stage-click clear is a no-op — observable equivalence.)
    pub fn drag_end(&mut self) -> bool {
        match self.drag.take() {
            Some(drag) => {
                let travelled = ((drag.last.0 - drag.down.0).powi(2)
                    + (drag.last.1 - drag.down.1).powi(2))
                .sqrt();
                travelled > CLICK_SLOP_PX
            }
            None => false,
        }
    }

    /// Pan the camera by a screen delta (user move). Returns true
    /// when the camera moved; a move marks the camera user-adjusted
    /// (and fitted, since a move can only start from the fit/restore
    /// camera the caller materialized via [`Self::ensure_fit`]).
    pub fn pan_by(&mut self, dx: f64, dy: f64) -> bool {
        let moved = match self.camera.as_mut() {
            Some(camera) => camera.pan_by(dx, dy),
            None => false,
        };
        if moved {
            self.has_fit = true;
            self.user_adjusted = true;
        }
        moved
    }

    /// Wheel zoom-to-cursor (user move). `focus` is element-relative
    /// px. Returns true when the camera changed (extent-clamped
    /// no-ops at the bounds return false).
    pub fn wheel(&mut self, focus: (f64, f64), delta_y: f64, line_mode: bool) -> bool {
        let moved = match self.camera.as_mut() {
            Some(camera) => camera.zoom_to_cursor(focus, delta_y, line_mode),
            None => false,
        };
        if moved {
            self.has_fit = true;
            self.user_adjusted = true;
        }
        moved
    }
}

// ─── Detail-card placement (pure, phase 3b) ─────────────────────────────────

/// Greedy word-wrap line count for `text` at `chars_per_line` chars
/// (chars, not bytes), counting each explicit `\n` paragraph
/// separately (an empty paragraph is one blank line). A single word
/// longer than a line occupies `ceil(len / cap)` lines. Estimate
/// input only — the real card wraps by shaped text, not chars.
pub fn wrapped_line_count(text: &str, chars_per_line: usize) -> usize {
    let cap = chars_per_line.max(1);
    let mut total = 0usize;
    for paragraph in text.split('\n') {
        let mut lines = 1usize;
        let mut cur = 0usize; // chars on the current line (0 = fresh)
        for word in paragraph.split_whitespace() {
            let len = word.chars().count();
            if cur == 0 {
                if len > cap {
                    // Long word spans multiple lines from a fresh line;
                    // the last partial line keeps the remainder.
                    let extra = (len - 1) / cap;
                    lines += extra;
                    cur = len - extra * cap;
                } else {
                    cur = len;
                }
                continue;
            }
            if cur + 1 + len <= cap {
                cur += 1 + len;
            } else {
                lines += 1;
                if len > cap {
                    let extra = (len - 1) / cap;
                    lines += extra;
                    cur = len - extra * cap;
                } else {
                    cur = len;
                }
            }
        }
        total += lines;
    }
    total.max(1)
}

/// Estimated wrapped height (px) of the detail card for `detail`,
/// mirroring [`render_node_detail`]'s layout constants. The oracle
/// places against the card's *measured* height and re-places on
/// resize (`observeNodeCardPosition`, `graph-view.tsx:941-964`); GPUI
/// construction has no measured height, so Home places against this
/// estimate. Near the flip threshold an estimate error can flip (or
/// not) against the oracle — a recorded deviation candidate; a
/// measured two-pass height is the follow-up if it bites.
pub fn detail_card_height_estimate(detail: &GraphNodeDetail) -> f32 {
    // p-4 padding (top+bottom) + 1px borders (top+bottom).
    let mut h = DETAIL_CARD_PADDING_PX * 2.0 + 2.0;
    h += wrapped_line_count(&detail.name, DETAIL_NAME_CHARS_PER_LINE) as f32
        * DETAIL_NAME_LINE_HEIGHT_PX;
    if !detail.statement.is_empty() {
        h += 4.0; // mt-1 above the statement
        h += wrapped_line_count(&detail.statement, DETAIL_STATEMENT_CHARS_PER_LINE) as f32
            * DETAIL_STATEMENT_LINE_HEIGHT_PX;
    }
    h += DETAIL_SOURCES_MARGIN_PX; // mt-3
    if detail.sources.is_empty() {
        h += DETAIL_SOURCES_LINE_HEIGHT_PX;
    } else {
        h += DETAIL_SOURCES_LINE_HEIGHT_PX; // "Sessions" heading
        let n = detail.sources.len() as f32;
        h += n * DETAIL_SOURCE_ROW_HEIGHT_PX;
        h += n * DETAIL_SOURCE_GAP_PX; // heading→row and row→row gaps
    }
    h
}

/// Estimated `(width, height)` of the detail card: fixed oracle width
/// `w-80` (320px, [`DETAIL_CARD_WIDTH_PX`]) and the estimated height.
pub fn detail_card_size_estimate(detail: &GraphNodeDetail) -> (f32, f32) {
    (
        DETAIL_CARD_WIDTH_PX,
        detail_card_height_estimate(detail),
    )
}

/// Anchored detail-card position (top-left, element-relative px):
/// centered horizontally on `node_screen_pos`, placed
/// [`DETAIL_CARD_GAP_PX`] below it, flipped above when the card would
/// cross `container_h - margin`, and clamped to the margin on both
/// axes. Exact mirror of the oracle law:
///
/// ```text
/// left = min(max(anchor.x - width/2, 8),
///            max(container.clientWidth  - width  - 8, 8))
/// top  = anchor.y + 12
/// if top + height > container.clientHeight - 8 {
///     top = max(anchor.y - 12 - height, 8)
/// }
/// ```
///
/// parity: `observeNodeCardPosition` (`graph-view.tsx:941-964`,
/// pinned by `tests/render-graph-chrome.test.tsx:159-194`). Inputs are
/// sanitized like [`fit_graph`] (non-finite/negative sizes read as 0)
/// so a degenerate caller cannot produce NaN geometry; for sane
/// inputs the law above is exact, including the strict `>` flip test.
pub fn detail_card_position(
    node_screen_pos: (f32, f32),
    card_size: (f32, f32),
    container_size: (f32, f32),
) -> (f32, f32) {
    let sane = |v: f32| if v.is_finite() && v > 0.0 { v } else { 0.0 };
    let (card_w, card_h) = (sane(card_size.0), sane(card_size.1));
    let (cont_w, cont_h) = (sane(container_size.0), sane(container_size.1));
    let (ax, ay) = (
        if node_screen_pos.0.is_finite() {
            node_screen_pos.0
        } else {
            0.0
        },
        if node_screen_pos.1.is_finite() {
            node_screen_pos.1
        } else {
            0.0
        },
    );
    let margin = DETAIL_CARD_MARGIN_PX;
    let gap = DETAIL_CARD_GAP_PX;
    let left = (ax - card_w / 2.0)
        .max(margin)
        .min((cont_w - card_w - margin).max(margin));
    let mut top = ay + gap;
    if top + card_h > cont_h - margin {
        top = (ay - gap - card_h).max(margin);
    }
    (left, top)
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
    /// The detail card's close button was clicked (phase 3a; the
    /// oracle card has no close button — it dismisses on empty-stage
    /// click / camera move, `graph-view.tsx:1382,1400-1404` — so this
    /// is the corner-mounted card's only dismiss affordance). The
    /// `&mut App` parameter mirrors `StageCallbacks::on_close`
    /// (`stage.rs`): the `div` handler already receives one, so the
    /// home wiring backs this with a `WeakEntity` update clearing the
    /// selection without a view `Context` at the click site.
    pub on_detail_close: Arc<dyn Fn(&mut App) + Send + Sync>,
    /// A session source row on the detail card was clicked (phase
    /// 3b): the chat id to open. parity: the oracle's deep-link
    /// `Link` (`graph-view.tsx:1696-1702`, href from
    /// `propositionSessionHref`, `src/core/session-navigation.ts:23-26`
    /// — whose message anchor has no Rust scroll-to yet, so this
    /// opens the chat only). The `&mut Window`/`&mut App` pair mirrors
    /// the stage seam extended with the window `select_chat` needs
    /// (`app_view.rs` navigation takes both); Home backs this with
    /// `WeakEntity::update_in`. File rows stay inert (oracle static).
    pub on_session_open: Arc<dyn Fn(String, &mut Window, &mut App) + Send + Sync>,
    /// The empty stage (canvas background, no node) was clicked
    /// (phase 3b): dismiss the detail card. parity:
    /// `onStageClick: () => setSelected(null)` (`graph-view.tsx:1382`).
    pub on_stage_click: Arc<dyn Fn(&mut App) + Send + Sync>,
    // ─── graph camera (GCAM) ─── wheel/pan/size callbacks, mirroring
    // the stage seams (`stage.rs` `StageCallbacks`): positions are
    // window coords for drags (deltas only), viewport-local for the
    // wheel focus (converted through `measure_bounds`, the oracle's
    // `clientX - rect.left`, `graph-canvas.ts:1073-1076`). The app
    // backs these with WeakEntity updates mutating its
    // `GraphCameraState` and clearing the selection on any applied
    // camera move — the oracle's `onCameraMove`
    // (`graph-view.tsx:1400-1404`; no ctx-node menu exists in Rust).
    /// Wheel over the graph: `(focus_x, focus_y, delta_y, line_mode)`.
    /// parity: custom wheel (`graph-canvas.ts:940-951`); dblclick zoom
    /// stays disabled (no handler is wired, `:708`).
    pub on_wheel: Arc<dyn Fn(f64, f64, f64, bool, &mut App) + Send + Sync>,
    /// Background drag press (window point) — starts a pan.
    pub on_drag_start: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync>,
    /// Background drag move (window point) — pans 1:1.
    pub on_drag_move: Arc<dyn Fn(f64, f64, &mut App) + Send + Sync>,
    /// Background drag release (also on release-out, stage precedent).
    pub on_drag_end: Arc<dyn Fn(&mut App) + Send + Sync>,
    /// Measuring-canvas bounds slot (stage idiom): the container's
    /// window bounds for wheel-focus conversion and resize sync.
    /// `None` disables size feedback (focus falls back to window
    /// coords, resize never syncs — preview/tests).
    pub measure_bounds: Option<StageBoundsSlot>,
    /// Fired (window, app) when the measuring canvas records changed
    /// bounds — the app syncs the camera resize lifecycle from the
    /// slot snapshot (stage `on_measure_changed` precedent). The
    /// measuring canvas fires it only on change (repaint-loop guard).
    pub on_measure_changed: Arc<dyn Fn(&mut Window, &mut App) + Send + Sync>,
}

impl GraphCallbacks {
    /// Inert callbacks (preview/tests before wiring).
    pub fn noop() -> Self {
        Self {
            on_node_click: Arc::new(|_| {}),
            on_detail_close: Arc::new(|_| {}),
            on_session_open: Arc::new(|_, _, _| {}),
            on_stage_click: Arc::new(|_| {}),
            on_wheel: Arc::new(|_, _, _, _, _| {}),
            on_drag_start: Arc::new(|_, _, _| {}),
            on_drag_move: Arc::new(|_, _, _| {}),
            on_drag_end: Arc::new(|_| {}),
            measure_bounds: None,
            on_measure_changed: Arc::new(|_, _| {}),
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
/// The fit transform is the at-rest (fit) camera; pan/zoom state
/// lives in the app-owned [`GraphCameraState`] (see
/// [`render_graph_scene_camera`]).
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
/// geometry), painting with the fit camera (no live camera state).
/// Kept for previews/tests; the app renders through
/// [`render_graph_scene_camera`] so wheel/pan mutate shared state.
pub fn render_graph_scene_sized(
    scene: &GraphScene,
    theme: &LhTheme,
    selected_id: Option<&str>,
    callbacks: &GraphCallbacks,
    width: f32,
    height: f32,
) -> AnyElement {
    render_graph_scene_camera(
        scene,
        theme,
        selected_id,
        callbacks,
        width,
        height,
        &GraphCameraState::new(),
    )
}

/// [`render_graph_scene_sized`] with the app-owned camera state
/// (GCAM): the paint/hit transform is `camera.effective_fit(...)`
/// (live camera when fitted/restored/user-moved, else the fit — the
/// untouched mapping is identical), node disc radius follows the
/// camera `k` ([`node_radius_px`]), and the container carries the
/// wheel/drag listeners plus the measuring canvas. parity:
/// `graph-canvas.ts:697-711` (zoom behavior; dblclick disabled),
/// `:940-951` (wheel), `:982-1054` (pointer down/up, click slop).
pub fn render_graph_scene_camera(
    scene: &GraphScene,
    theme: &LhTheme,
    selected_id: Option<&str>,
    callbacks: &GraphCallbacks,
    width: f32,
    height: f32,
    camera: &GraphCameraState,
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
    // GCAM: live camera when present, else the fit (identical mapping
    // at rest — `GraphCameraState::effective_fit`).
    let fit = camera.effective_fit(bounds, width, height);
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

    // ─── graph camera (GCAM) ─── container listeners. Wheel/drag
    // bubble here from every child (canvas, background, hit divs);
    // a press starting on a node never arrives because the hit divs
    // stop mousedown propagation (below) — the oracle's node-press
    // `preventDefault` pan guard (`graph-canvas.ts:990-996`) applied
    // to the pan path (Rust has no node-drag physics). dblclick zoom
    // is deliberately NOT wired (oracle disables it, `:708`). Drag
    // positions are window coords (stage precedent — deltas only);
    // the wheel focus is viewport-local via the measuring slot.
    let on_wheel = callbacks.on_wheel.clone();
    let wheel_slot = callbacks.measure_bounds.clone();
    let on_drag_start = callbacks.on_drag_start.clone();
    let on_drag_move = callbacks.on_drag_move.clone();
    let on_drag_end = callbacks.on_drag_end.clone();
    let on_drag_end_out = callbacks.on_drag_end.clone();
    let mut container = div()
        .relative()
        .w(px(width))
        .h(px(height))
        .overflow_hidden()
        .rounded(px(12.0))
        .border_1()
        .border_color(theme.border)
        .bg(theme.background)
        .when(camera.is_dragging(), |el| el.cursor_grabbing())
        .when(!camera.is_dragging(), |el| el.cursor_grab())
        .on_scroll(move |event, _, cx| {
            let (dy, line_mode) = scroll_delta_y_line(&event.delta);
            let bounds = wheel_slot
                .as_ref()
                .map(|slot| bounds_snapshot(slot))
                .unwrap_or_default();
            let (fx, fy) = viewport_focus(
                &bounds,
                f32::from(event.position.x) as f64,
                f32::from(event.position.y) as f64,
            );
            on_wheel(fx, fy, dy, line_mode, cx);
        })
        .on_mouse_down(MouseButton::Left, move |event, _, cx| {
            on_drag_start(
                f32::from(event.position.x) as f64,
                f32::from(event.position.y) as f64,
                cx,
            );
        })
        .on_mouse_move(move |event, _, cx| {
            on_drag_move(
                f32::from(event.position.x) as f64,
                f32::from(event.position.y) as f64,
                cx,
            );
        })
        .on_mouse_up(MouseButton::Left, move |_, _, cx| on_drag_end(cx))
        .on_mouse_up_out(MouseButton::Left, move |_, _, cx| on_drag_end_out(cx))
        .child(canvas_el);

    // ─── graph camera (GCAM) ─── measuring canvas (stage idiom,
    // `stage.rs` `stage_element`): absolute inset-0, paints nothing,
    // records container bounds into the app's slot and fires
    // `on_measure_changed` only on change — the app syncs the resize
    // lifecycle (fit-once / center-anchor) from the slot snapshot.
    // Change-only firing is the repaint-loop guard (`StageBounds::record`).
    if let Some(slot) = callbacks.measure_bounds.clone() {
        let on_changed = callbacks.on_measure_changed.clone();
        container = container.child(
            div()
                .absolute()
                .left(px(0.0))
                .top(px(0.0))
                .right(px(0.0))
                .bottom(px(0.0))
                .child(
                    canvas(
                        move |bounds, window, cx| {
                            let changed = {
                                let mut guard =
                                    slot.lock().unwrap_or_else(|poisoned| poisoned.into_inner());
                                guard.record(
                                    f32::from(bounds.origin.x) as f64,
                                    f32::from(bounds.origin.y) as f64,
                                    f32::from(bounds.size.width) as f64,
                                    f32::from(bounds.size.height) as f64,
                                )
                            };
                            if changed {
                                on_changed(window, cx);
                            }
                        },
                        |_, _, _, _| {},
                    )
                    .w_full()
                    .h_full(),
                ),
        );
    }

    // Empty-stage click layer (phase 3b): an absolute div BELOW the
    // node hit divs but above the canvas. GPUI hit-testing picks the
    // topmost element under the cursor and bubbles through ancestors
    // only (siblings never see each other's events — the same
    // layering the settings/transcript card stop-propagation guards
    // rely on), so a click missing every disc lands here and a node
    // click lands on its hit div instead; both then bubble to the
    // Home ancestor listener, which drains node clicks and finds the
    // slot empty after a stage click. Node hit divs therefore must
    // NOT stop propagation on click (that would starve the drain).
    // parity: `onStageClick` (`graph-view.tsx:1382`).
    let on_stage_click = callbacks.on_stage_click.clone();
    container = container.child(
        div()
            .id("graph-stage-background")
            .absolute()
            .left(px(0.0))
            .top(px(0.0))
            .right(px(0.0))
            .bottom(px(0.0))
            .bg(gpui_kit::transparent_black())
            .on_click(move |_, _, cx| on_stage_click(cx)),
    );

    // Invisible hit divs over proposition nodes (implication nodes are
    // never picked). Element-relative coords come from the same
    // effective camera transform the canvas paints with. GCAM: the
    // mousedown stop-propagation keeps a node press from bubbling to
    // the container's pan start (oracle node-press guard,
    // `graph-canvas.ts:990-996`); it does NOT stop the click, so the
    // Home drain above still sees node clicks.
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
                .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
                .on_click(move |_, _, _| on_click(node_id.clone())),
        );
    }

    container.into_any_element()
}

// ─── Node detail card (phase 3a GUI3; phase 3b GUI3B links) ─────────────────

/// Render the node detail card for `node_id`, or `None` when the id is
/// unknown or names an implication node ([`GraphScene::node_detail`]).
///
/// Layout/copy mirror the oracle card (`graph-view.tsx:1665-1711`):
/// `w-80` (320px) rounded-xl bordered card on the card surface with
/// shadow, `p-4`. Name first (`text-sm` medium, leading 1.375 —
/// `NodeCardText`, `:920-937`), then the statement (`mt-1`, `text-xs`
/// muted, leading 1.625) when non-empty — plain wrapped text (the
/// oracle renders both through Markdown `ToolContentResponse`,
/// `graph-view.tsx:920-937`; that renderer reuse is a later wave).
/// Sources follow (`mt-3`):
/// [`DETAIL_SESSIONS_HEADING`] over one row per resolved source —
/// file sources static with a `FileText` icon (`size-3.5`, muted),
/// session sources foreground rows invoking
/// `callbacks.on_session_open` with the chat id (the oracle's
/// deep-link `Link`, `graph-view.tsx:1696-1702`; chat-only here —
/// the oracle's message anchor has no Rust scroll-to yet) — or
/// [`DETAIL_NO_SESSIONS`] when none resolve. Aliases and neighbours
/// are projected on the model but, as in the oracle, not rendered.
///
/// Placement is the caller's: Home anchors this card below the
/// clicked node with [`detail_card_position`] (flipping above near
/// the bottom, `observeNodeCardPosition` `:941-964`) inside a wrapper
/// sharing the canvas's origin. The X close button (top-right of the
/// name row) is a Rust-only affordance invoking
/// `callbacks.on_detail_close` (kept from phase 3a; the oracle card
/// has no close button and dismisses via empty-stage click / camera
/// move, `:1382,1400-1404` — empty-stage click is wired in 3b, camera
/// move in GCAM). Clicks inside the card
/// stop propagating so they never re-drain a node click.
pub fn render_node_detail(
    scene: &GraphScene,
    node_id: &str,
    theme: &LhTheme,
    callbacks: &GraphCallbacks,
) -> Option<AnyElement> {
    let detail = scene.node_detail(node_id)?;
    let muted = theme.text_muted;
    let fg = theme.text;
    let hover_bg = theme.hover_surface;
    let on_close = callbacks.on_detail_close.clone();

    // Name row: name wraps in the flex-1 slot; the close button keeps
    // its shrink-0 corner without overlapping wrapped lines.
    let mut card = v_flex()
        .w(px(DETAIL_CARD_WIDTH_PX))
        .p(px(16.0)) // p-4
        .rounded(px(12.0)) // rounded-xl
        .border_1()
        .border_color(theme.border)
        .bg(theme.surface)
        .shadow(vec![BoxShadow {
            // shadow-lg stand-in (oracle `shadow-lg`, :1674).
            color: rgba(0x0000_002e).into(),
            offset: point(px(0.0), px(4.0)),
            blur_radius: px(12.0),
            spread_radius: px(0.0),
            inset: false,
        }])
        .font_family(theme.prose_font.clone())
        // Card clicks never reach the graph region behind (settings
        // modal precedent, `settings.rs` frame): `v_flex` has no
        // `on_click`, and mousedown-stop is what its frame uses.
        .on_any_mouse_down(|_, _, cx| cx.stop_propagation())
        .child(
            h_flex()
                .items_start()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(px(14.0)) // text-sm
                        .line_height(px(19.25)) // leading 1.375
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(fg)
                        .child(detail.name.clone()),
                )
                .child(
                    div()
                        .id("graph-detail-close")
                        .flex_shrink_0()
                        .cursor_pointer()
                        .text_color(muted)
                        .hover(move |s| s.text_color(fg))
                        .on_click(move |_, _, cx| on_close(cx))
                        .child(Icon::new(LucideIcon::X).size(px(14.0))),
                ),
        );

    if !detail.statement.is_empty() {
        card = card.child(
            div()
                .mt_1()
                .text_size(px(12.0)) // text-xs
                .line_height(px(19.5)) // leading 1.625
                .text_color(muted)
                .child(detail.statement.clone()),
        );
    }

    if detail.sources.is_empty() {
        card = card.child(
            div()
                .mt(px(12.0)) // mt-3
                .text_size(px(12.0))
                .text_color(muted)
                .child(DETAIL_NO_SESSIONS),
        );
    } else {
        let mut list = v_flex()
            .mt(px(12.0))
            .gap(px(4.0)) // gap-1
            .child(
                div()
                    .text_size(px(12.0))
                    .text_color(muted)
                    .child(DETAIL_SESSIONS_HEADING),
            );
        for (idx, source) in detail.sources.iter().enumerate() {
            let row = match source.kind {
                GraphSourceKind::File => h_flex()
                    .items_center()
                    .gap(px(6.0)) // gap-1.5
                    .child(
                        Icon::new(LucideIcon::FileText)
                            .size(px(14.0)) // size-3.5
                            .text_color(muted),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .px(px(8.0)) // px-2
                            .py(px(6.0)) // py-1.5
                            .text_size(px(14.0))
                            .text_color(muted)
                            .child(source.label.clone()),
                    ),
                // Session row (phase 3b): clickable deep-link stand-in
                // (oracle `Link`, `graph-view.tsx:1696-1702`). The card's
                // mousedown stop-propagation does not block this click
                // (close-button precedent), and the handler opens the
                // chat via `on_session_open` — chat-only, as the oracle's
                // `propositionSessionHref` message anchor
                // (`session-navigation.ts:23-26`) has no Rust scroll-to.
                GraphSourceKind::Session => {
                    let on_session_open = callbacks.on_session_open.clone();
                    let chat_id = source.id.clone();
                    h_flex().items_center().gap(px(6.0)).child(
                        div()
                            .id(ElementId::Name(
                                format!("graph-detail-session-{idx}").into(),
                            ))
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .cursor_pointer()
                            .rounded(px(6.0)) // rounded-md
                            .px(px(8.0))
                            .py(px(6.0))
                            .text_size(px(14.0))
                            .text_color(fg)
                            .hover(move |s| s.bg(hover_bg))
                            .on_click(move |_, window, cx| {
                                on_session_open(chat_id.clone(), window, cx)
                            })
                            .child(source.label.clone()),
                    )
                }
            };
            list = list.child(row);
        }
        card = card.child(list);
    }

    Some(card.into_any_element())
}

#[cfg(test)]
mod tests {
    // Explicit imports only: `use super::*` would also pull the parent's
    // `gpui_kit::*` glob into scope, whose `test` macro (gpui::test)
    // shadows the builtin `#[test]` and recurses past the limit.
    use serde_json::Value;

    use super::{
        arrow_geometry, detail_card_height_estimate, detail_card_position,
        detail_card_size_estimate, fit_graph, node_radius_px, project_graph_view,
        graph_wheel_factor, graph_wheel_factor_mode, render_node_detail, truncate_label,
        wrapped_line_count, GraphCamera, GraphCameraResizeOutcome, GraphCameraState,
        GraphCallbacks, GraphEdgeKind, GraphNodeDetail, GraphSourceKind, GraphSourceView,
        ARROWHEAD_LENGTH_PX, CAMERA_MAX_K, CAMERA_MIN_K,
        ARROWHEAD_WIDTH_PX, DETAIL_CARD_WIDTH_PX, DETAIL_NAME_LINE_HEIGHT_PX,
        DETAIL_NO_SESSIONS, DETAIL_SESSIONS_HEADING, NODE_RADIUS_MAX_PX, NODE_RADIUS_MIN_PX,
        NODE_RADIUS_WORLD,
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
        assert!(scene
            .edges
            .iter()
            .all(|e| e.from != "n_aaa" || e.to != "n_bbb"));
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
        close(
            new.position,
            (88.99875726933732, 152.96323252882195),
            "n_new",
        );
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
        assert!(arrow_geometry(
            (5.0, 5.0),
            (5.0, 5.0),
            GraphEdgeKind::Direct,
            10.0,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        )
        .is_none());
        assert!(arrow_geometry(
            (0.0, 0.0),
            (15.0, 0.0),
            GraphEdgeKind::Direct,
            10.0,
            ARROWHEAD_LENGTH_PX,
            ARROWHEAD_WIDTH_PX,
        )
        .is_none());
    }

    #[test]
    fn world_bounds_and_lookup() {
        let scene = project_graph_view(&sample_payload());
        let (min_x, min_y, max_x, max_y) = scene.world_bounds().expect("bounds");
        assert!(min_x <= -100.0 && max_x >= 200.0);
        assert!(min_y <= -60.0 && max_y >= 50.0);
        assert!(scene.node("n_nope").is_none());
    }

    // ─── node detail (GUI3) ─────────────────────────────────────────

    #[test]
    fn detail_extracts_aliases_sources_and_neighbors() {
        // parity: oracle card sources = `nodeSessions[node.id] ?? []`
        // resolved via `sessions`/`fileSources`
        // (graph-view.tsx:1378,1680-1704; core/graph.ts:553-557).
        let scene = project_graph_view(&sample_payload());

        let b = scene.node("n_bbb").expect("n_bbb");
        assert_eq!(b.aliases, vec!["References are values".to_string()]);
        let a = scene.node("n_aaa").expect("n_aaa");
        assert!(a.aliases.is_empty());
        assert_eq!(a.sources.len(), 2);
        assert_eq!(a.sources[0].id, "chat_1");
        assert_eq!(a.sources[0].label, "Databases");
        assert_eq!(a.sources[0].kind, GraphSourceKind::Session);
        assert_eq!(a.sources[1].id, "src_notes");
        assert_eq!(a.sources[1].label, "notes/db.md");
        assert_eq!(a.sources[1].kind, GraphSourceKind::File);
        // `nodeSessions` is the law when present: n_bbb is absent from
        // it, so its card sources are empty even though provenance
        // names chat_1.
        assert!(b.sources.is_empty());
        assert_eq!(b.session_ids, vec!["chat_1".to_string()]);

        let detail = scene.node_detail("n_aaa").expect("detail");
        assert_eq!(detail.name, "Primary key");
        assert_eq!(detail.statement, "A row is picked out by its values.");
        assert_eq!(detail.sources.len(), 2);
        // Neighbours through the implication junction AND the direct
        // edge collapse to the one other proposition, either direction.
        assert_eq!(detail.neighbor_ids, vec!["n_bbb".to_string()]);
        assert_eq!(detail.neighbor_labels, vec!["Foreign key".to_string()]);
        let detail_b = scene.node_detail("n_bbb").expect("detail b");
        assert_eq!(detail_b.neighbor_ids, vec!["n_aaa".to_string()]);
        assert_eq!(detail_b.aliases, vec!["References are values".to_string()]);
    }

    #[test]
    fn detail_sources_fallback_filters_to_known_when_maps_present() {
        // No `nodeSessions`: provenance ids resolve through the label
        // maps, known-only (`core/graph.ts:555`); the deleted chat
        // drops out.
        let payload = j(r#"{
            "nodes": [
                {"id": "n_a", "name": "A", "provenance": [
                    {"chatId": "chat_1", "messageId": "m1"},
                    {"chatId": "src_x", "messageId": ""},
                    {"chatId": "chat_gone", "messageId": "m9"}
                ]}
            ],
            "sessions": {"chat_1": "Databases"},
            "fileSources": {"src_x": "notes/db.md"}
        }"#);
        let scene = project_graph_view(&payload);
        let sources = &scene.node("n_a").unwrap().sources;
        assert_eq!(sources.len(), 2);
        assert_eq!(sources[0].label, "Databases");
        assert_eq!(sources[0].kind, GraphSourceKind::Session);
        assert_eq!(sources[1].label, "notes/db.md");
        assert_eq!(sources[1].kind, GraphSourceKind::File);

        // No maps at all: nothing can be filtered or titled, so the
        // provenance ids stand with id labels (tolerant fallback).
        let bare = j(r#"{
            "nodes": [
                {"id": "n_a", "name": "A", "provenance": [
                    {"chatId": "chat_1", "messageId": "m1"}
                ]}
            ]
        }"#);
        let scene = project_graph_view(&bare);
        let sources = &scene.node("n_a").unwrap().sources;
        assert_eq!(sources.len(), 1);
        assert_eq!(sources[0].label, "chat_1");
        assert_eq!(sources[0].kind, GraphSourceKind::Session);
    }

    #[test]
    fn detail_sparse_node_model_has_name_only() {
        // Card-model law for a sparse node: name always present
        // (statement/sources/aliases/neighbours empty), so the card
        // renders the name plus "No sessions recorded."
        // (graph-view.tsx:1708).
        let payload = j(r#"{"nodes": [{"id": "n_solo", "name": "Solo"}]}"#);
        let scene = project_graph_view(&payload);
        let detail = scene.node_detail("n_solo").expect("sparse detail");
        assert_eq!(detail.name, "Solo");
        assert_eq!(detail.statement, "");
        assert!(detail.aliases.is_empty());
        assert!(detail.sources.is_empty());
        assert!(detail.neighbor_ids.is_empty());
        assert!(detail.neighbor_labels.is_empty());
        assert_eq!(DETAIL_SESSIONS_HEADING, "Sessions");
        assert_eq!(DETAIL_NO_SESSIONS, "No sessions recorded.");
    }

    #[test]
    fn detail_none_for_unknown_and_implication_ids() {
        // parity: implication nodes are never picked
        // (graph-canvas.ts:1091); unknown ids resolve to nothing.
        let scene = project_graph_view(&sample_payload());
        assert!(scene.node_detail("n_ghost").is_none());
        assert!(scene.node_detail("arg_ccc").is_none());
        assert!(scene.neighbor_ids("n_ghost").is_empty());

        // The element seam agrees: no card for either.
        use gpui_kit::{FontWeight, Hsla, SharedString};

        use crate::theme::LhTheme;
        let ink = Hsla::default();
        let theme = LhTheme {
            mode: lh_core::themes::ThemeMode::Dark,
            background: ink,
            surface: ink,
            hover_surface: ink,
            border: ink,
            text: ink,
            text_muted: ink,
            lh_accent: ink,
            lh_line_strong: ink,
            lh_ink_strong: ink,
            lh_ink_italic: ink,
            lh_ink_code: ink,
            lh_error: ink,
            lh_success: ink,
            lh_warning: ink,
            code_bg: ink,
            prose_font: SharedString::from("sans"),
            mono_font: SharedString::from("mono"),
            title_font: SharedString::from("serif"),
            prose_size: 14.0,
            heading_weight: FontWeight::NORMAL,
            session_name_serif: false,
            compact_session_list: false,
            transcript_max_rem: None,
            expand_agent_thinking: false,
            expand_user_thinking: false,
        };
        let callbacks = GraphCallbacks::noop();
        assert!(render_node_detail(&scene, "n_ghost", &theme, &callbacks).is_none());
        assert!(render_node_detail(&scene, "arg_ccc", &theme, &callbacks).is_none());
        assert!(render_node_detail(&scene, "n_aaa", &theme, &callbacks).is_some());
    }

    // ─── anchored placement (GUI3B) ─────────────────────────────────

    #[test]
    fn detail_card_position_matches_oracle_cases() {
        // parity: observeNodeCardPosition (graph-view.tsx:941-964),
        // pinned by render-graph-chrome.test.tsx:159-194 (card
        // 320 wide; container 600x560 unless noted).
        // Flip above near the bottom (:159-161): 500+12+164 > 560-8.
        assert_eq!(
            detail_card_position((300.0, 500.0), (320.0, 164.0), (600.0, 560.0)),
            (140.0, 324.0)
        );
        // Taller late content re-flips with the same 12px gap (:164-167).
        assert_eq!(
            detail_card_position((300.0, 500.0), (320.0, 308.0), (600.0, 560.0)),
            (140.0, 180.0)
        );
        // Narrower container keeps the horizontal clamp (:168-170).
        assert_eq!(
            detail_card_position((300.0, 500.0), (320.0, 308.0), (360.0, 560.0)),
            (32.0, 180.0)
        );
        // Taller container has room below again (:171-173).
        assert_eq!(
            detail_card_position((300.0, 500.0), (320.0, 308.0), (600.0, 900.0)),
            (140.0, 512.0)
        );
        // Left-edge clamp + initial below placement (:188-189).
        assert_eq!(
            detail_card_position((10.0, 30.0), (320.0, 100.0), (600.0, 560.0)),
            (8.0, 42.0)
        );
        // Right-edge clamp + oversized content top-margin clamp (:192-194).
        assert_eq!(
            detail_card_position((590.0, 500.0), (320.0, 700.0), (600.0, 560.0)),
            (272.0, 8.0)
        );
    }

    #[test]
    fn detail_card_position_flip_boundary_is_strict() {
        // The flip test is strict `>` (graph-view.tsx:952): a card
        // whose bottom lands exactly on container_h - margin stays
        // below; one pixel further flips.
        // top = 440+12 = 452; 452+100 == 560-8 ⇒ stays.
        assert_eq!(
            detail_card_position((300.0, 440.0), (320.0, 100.0), (600.0, 560.0)),
            (140.0, 452.0)
        );
        // 453+100 > 552 ⇒ flips to 441-12-100 = 329.
        assert_eq!(
            detail_card_position((300.0, 441.0), (320.0, 100.0), (600.0, 560.0)),
            (140.0, 329.0)
        );
        // Degenerate inputs never produce NaN (fit_graph tolerance).
        let (x, y) = detail_card_position((f32::NAN, 10.0), (320.0, 100.0), (600.0, 560.0));
        assert!(x.is_finite() && y.is_finite());
        assert_eq!(
            detail_card_position((300.0, 30.0), (320.0, 100.0), (0.0, 0.0)),
            (8.0, 8.0)
        );
    }

    fn bare_detail(name: &str, statement: &str, source_count: usize) -> GraphNodeDetail {
        GraphNodeDetail {
            id: "n_x".to_string(),
            name: name.to_string(),
            statement: statement.to_string(),
            aliases: Vec::new(),
            sources: (0..source_count)
                .map(|i| GraphSourceView {
                    id: format!("chat_{i}"),
                    label: format!("Chat {i}"),
                    kind: GraphSourceKind::Session,
                })
                .collect(),
            neighbor_ids: Vec::new(),
            neighbor_labels: Vec::new(),
        }
    }

    #[test]
    fn wrapped_line_count_word_and_paragraph_law() {
        assert_eq!(wrapped_line_count("Solo", 37), 1);
        assert_eq!(wrapped_line_count("", 37), 1);
        // Exact fit stays one line; one space-word over wraps.
        assert_eq!(wrapped_line_count("aa bb", 5), 1);
        assert_eq!(wrapped_line_count("aa bb cc", 5), 2);
        // A word longer than the line spans ceil(len/cap) lines.
        assert_eq!(wrapped_line_count("abcdefghij", 4), 3);
        // Explicit paragraphs count separately (blank para = 1).
        assert_eq!(wrapped_line_count("one\n\ntwo words here", 11), 4);
        // Multi-byte chars count as chars, never split.
        assert_eq!(wrapped_line_count("⟹⟹⟹⟹⟹", 2), 3);
    }

    #[test]
    fn detail_card_size_estimate_grows_with_content() {
        // Width is the oracle w-80 card width, always.
        let sparse = bare_detail("Solo", "", 0);
        let (w, h) = detail_card_size_estimate(&sparse);
        assert_eq!(w, DETAIL_CARD_WIDTH_PX);
        // Sparse: padding 32 + border 2 + one name line + mt-3 + one
        // empty-sources line.
        assert!(
            (h - (34.0 + DETAIL_NAME_LINE_HEIGHT_PX + 12.0 + 16.0)).abs() < 0.01,
            "sparse height {h}"
        );
        // A long statement and more sources only grow the estimate
        // (the flip decision's input; cf. oracle re-measure at
        // render-graph-chrome.test.tsx:164-167).
        let long_statement = "word ".repeat(120);
        let rich = bare_detail("A much longer proposition name than before", &long_statement, 3);
        assert!(detail_card_height_estimate(&rich) > h);
        let one_source = bare_detail("Solo", "", 1);
        assert!(detail_card_height_estimate(&one_source) > h);
    }

    // ─── graph camera (GCAM) ────────────────────────────────────────

    const CAM_TEST_BOUNDS: (f64, f64, f64, f64) = (-400.0, -200.0, 600.0, 300.0);

    /// A fitted state at 800×600 over [`CAM_TEST_BOUNDS`].
    fn fitted_camera_state() -> GraphCameraState {
        let mut state = GraphCameraState::new();
        assert!(state.ensure_fit(CAM_TEST_BOUNDS, 800.0, 600.0));
        state
    }

    #[test]
    fn camera_rest_state_equals_fit_transform() {
        // parity: untouched camera == fit (graph-canvas.ts:895-907 fit;
        // Rust at-rest camera is `fit_graph`). Several boxes incl.
        // single-point and degenerate ones: the unfit state's
        // effective transform IS the fit, and after `ensure_fit` the
        // stored camera maps identically.
        for &(bounds, w, h) in &[
            (CAM_TEST_BOUNDS, 800.0f32, 600.0f32),
            ((10.0, 20.0, 10.0, 20.0), 800.0, 600.0), // single point
            ((-1000.0, -100.0, 1000.0, 100.0), 960.0, 600.0),
            ((0.0, 0.0, 5.0, 5.0), 240.0, 160.0),
            ((3.0, -7.0, 3.0, 500.0), 640.0, 480.0), // zero-extent axis
        ] {
            let fit = fit_graph(bounds, w, h);
            let state = GraphCameraState::new();
            assert_eq!(state.effective_fit(bounds, w, h), fit);
            let mut fitted = GraphCameraState::new();
            assert!(fitted.ensure_fit(bounds, f64::from(w), f64::from(h)));
            assert_eq!(fitted.effective_fit(bounds, w, h), fit);
            for point in [(bounds.0, bounds.1), (bounds.2, bounds.3), (0.0, 0.0)] {
                assert_eq!(fitted.camera().unwrap().map(point), fit.map(point));
            }
        }
        // Degenerate box: fit scale 0; effective mapping stays finite.
        let fit = fit_graph(CAM_TEST_BOUNDS, 0.0, 0.0);
        assert_eq!(GraphCameraState::new().effective_fit(CAM_TEST_BOUNDS, 0.0, 0.0), fit);
        assert_eq!(fit.scale, 0.0);
    }

    #[test]
    fn camera_wheel_factor_pins_oracle_sensitivity() {
        // parity: graph-canvas.ts:942 — delta = -deltaY * rate,
        // k' = k * exp(delta); rate 0.05 line / 1 page / 0.002 pixel.
        assert_eq!(graph_wheel_factor_mode(100.0, 0), (-100.0 * 0.002f64).exp());
        assert_eq!(graph_wheel_factor_mode(3.0, 1), (-3.0 * 0.05f64).exp());
        assert_eq!(graph_wheel_factor_mode(1.5, 2), (-1.5f64).exp());
        assert_eq!(graph_wheel_factor(-120.0, false), (120.0 * 0.002f64).exp());
        assert_eq!(graph_wheel_factor(-2.0, true), (2.0 * 0.05f64).exp());
        // Direction: scroll down (deltaY > 0) zooms out, up zooms in.
        assert!(graph_wheel_factor(120.0, false) < 1.0);
        assert!(graph_wheel_factor(-120.0, false) > 1.0);
    }

    #[test]
    fn camera_wheel_zooms_to_cursor_and_clamps_extent() {
        // parity: cursor anchor (graph-canvas.ts:1210-1212 glide
        // endpoint) + scaleExtent [0.02, 40] (:698, :946).
        let mut state = fitted_camera_state();
        let cam0 = state.camera().unwrap();
        let focus = (250.0, 170.0);
        let world_before = cam0.world_at(focus);
        assert!(state.wheel(focus, -240.0, false));
        let cam1 = state.camera().unwrap();
        let expected_k = (cam0.k * (240.0 * 0.002f64).exp()).clamp(CAMERA_MIN_K, CAMERA_MAX_K);
        assert!((cam1.k - expected_k).abs() < 1e-12, "k {} vs {expected_k}", cam1.k);
        // World point under the cursor is invariant (fp tolerance
        // 1e-9 world units at this scale).
        let world_after = cam1.world_at(focus);
        assert!((world_after.0 - world_before.0).abs() < 1e-9);
        assert!((world_after.1 - world_before.1).abs() < 1e-9);
        assert!(state.user_adjusted() && state.has_fit());

        // Zooming in past the extent stops at exactly 40 …
        assert!(state.wheel(focus, -1.0e6, false));
        assert_eq!(state.camera().unwrap().k, CAMERA_MAX_K);
        // … and at the bound a further zoom-in is a no-op (no move).
        assert!(!state.wheel(focus, -100.0, false));
        assert_eq!(state.camera().unwrap().k, CAMERA_MAX_K);
        // Zooming out past the lower extent stops at exactly 0.02.
        assert!(state.wheel(focus, 1.0e6, false));
        assert_eq!(state.camera().unwrap().k, CAMERA_MIN_K);
        assert!(!state.wheel(focus, 100.0, false));
        // Zero delta never moves (no spurious camera-move dismissal).
        assert!(!state.wheel(focus, 0.0, false));
        // Disc radius follows the camera k (clamped px law).
        assert_eq!(node_radius_px(state.camera().unwrap().k), NODE_RADIUS_MIN_PX);
        assert_eq!(node_radius_px(CAMERA_MAX_K), NODE_RADIUS_MAX_PX);
    }

    #[test]
    fn camera_drag_pan_translates_one_to_one() {
        // parity: d3-zoom drag pan (graph-canvas.ts:697-703 zoom event
        // on drag); click-vs-pan slop CLICK_SLOP=4 (:1050).
        let mut state = fitted_camera_state();
        let cam0 = state.camera().unwrap();
        state.drag_start(100.0, 100.0);
        assert!(state.is_dragging());
        assert!(state.drag_move(130.0, 60.0)); // +30, -40
        let cam1 = state.camera().unwrap();
        assert_eq!(cam1.x - cam0.x, 30.0);
        assert_eq!(cam1.y - cam0.y, -40.0);
        assert_eq!(cam1.k, cam0.k);
        // Second move is incremental from the last point, not the press.
        assert!(state.drag_move(125.0, 75.0)); // -5, +15
        let cam2 = state.camera().unwrap();
        assert_eq!(cam2.x - cam1.x, -5.0);
        assert_eq!(cam2.y - cam1.y, 15.0);
        // Travelled past slop ⇒ the release reads as a pan, not a click.
        assert!(state.drag_end());
        assert!(!state.is_dragging());
        // A sub-slop press/release is a click (no pan, end = false).
        state.drag_start(50.0, 50.0);
        assert!(state.drag_move(51.0, 51.0)); // d3 pans immediately, even sub-slop
        assert!(!state.drag_end());
        // Moves with no active drag are inert.
        assert!(!state.drag_move(999.0, 999.0));
        assert!(!state.drag_end());
        // Zero pan never reports a move.
        assert!(!state.pan_by(0.0, 0.0));
        assert!(!state.pan_by(f64::NAN, 1.0));
    }

    #[test]
    fn camera_restored_validation_accepts_only_finite_positive_k() {
        // parity: graph-canvas.ts:728-731 + graph-view.tsx:1343-1348.
        assert!(GraphCamera::validated(1.5, 10.0, -20.0).is_some());
        assert!(GraphCamera::validated(0.0, 0.0, 0.0).is_none());
        assert!(GraphCamera::validated(-1.0, 0.0, 0.0).is_none());
        assert!(GraphCamera::validated(f64::NAN, 0.0, 0.0).is_none());
        assert!(GraphCamera::validated(f64::INFINITY, 0.0, 0.0).is_none());
        assert!(GraphCamera::validated(1.0, f64::NAN, 0.0).is_none());
        assert!(GraphCamera::validated(1.0, 0.0, f64::INFINITY).is_none());
        // Valid restore: has_fit (resize/data never refit over it).
        let restored = GraphCameraState::restored_validated(2.0, 30.0, -40.0);
        assert_eq!(
            restored.camera(),
            Some(GraphCamera {
                k: 2.0,
                x: 30.0,
                y: -40.0
            })
        );
        assert!(restored.has_fit() && restored.user_adjusted());
        // Invalid restore → unfit state → fit fallback.
        for (k, x, y) in [(0.0, 0.0, 0.0), (f64::NAN, 1.0, 2.0), (1.0, f64::INFINITY, 0.0)] {
            let state = GraphCameraState::restored_validated(k, x, y);
            assert_eq!(state.camera(), None);
            assert!(!state.has_fit());
            assert_eq!(
                state.effective_fit(CAM_TEST_BOUNDS, 800.0, 600.0),
                fit_graph(CAM_TEST_BOUNDS, 800.0, 600.0)
            );
        }
    }

    #[test]
    fn camera_resize_fits_once_then_center_anchors() {
        // parity: ResizeObserver (graph-canvas.ts:740-768) — !hasFit
        // fits; fitted cameras center-anchor (same world point under
        // the center, same k), never refit. fit() refuses <10px
        // viewports (:899).
        let mut state = GraphCameraState::new();
        // Too-small first size: no fit yet.
        assert_eq!(
            state.on_resize(5.0, 5.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Unchanged
        );
        assert_eq!(state.camera(), None);
        // First real size fits exactly like `fit_graph`.
        assert_eq!(
            state.on_resize(800.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Fitted
        );
        let fitted = state.camera().unwrap();
        assert_eq!(fitted, GraphCamera::from_fit(fit_graph(CAM_TEST_BOUNDS, 800.0, 600.0)));
        assert!(state.has_fit() && !state.user_adjusted());
        // Same size again: nothing applied.
        assert_eq!(
            state.on_resize(800.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Unchanged
        );
        // User zooms in; a resize must NOT refit — it center-anchors:
        // k preserved, world point under the center preserved.
        assert!(state.wheel((400.0, 300.0), -300.0, false));
        let user_cam = state.camera().unwrap();
        let center_world_before = user_cam.world_at((400.0, 300.0));
        assert_eq!(
            state.on_resize(1000.0, 700.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::CenterAnchored
        );
        let resized = state.camera().unwrap();
        assert_eq!(resized.k, user_cam.k);
        let center_world_after = resized.world_at((500.0, 350.0));
        assert!((center_world_after.0 - center_world_before.0).abs() < 1e-9);
        assert!((center_world_after.1 - center_world_before.1).abs() < 1e-9);
        // Restored camera + first size sync: kept verbatim (prev
        // viewport 0 — the oracle's `prevW > 0` guard, :756).
        let mut restored = GraphCameraState::restored_validated(3.0, 11.0, 22.0);
        assert_eq!(
            restored.on_resize(800.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Unchanged
        );
        assert_eq!(
            restored.camera(),
            Some(GraphCamera {
                k: 3.0,
                x: 11.0,
                y: 22.0
            })
        );
        // … and thereafter resizes center-anchor it like any fitted camera.
        assert_eq!(
            restored.on_resize(900.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::CenterAnchored
        );
        assert_eq!(restored.camera().unwrap().k, 3.0);
        // No data yet (empty graph): no fit, no anchor change.
        let mut empty = GraphCameraState::new();
        assert_eq!(
            empty.on_resize(800.0, 600.0, None),
            GraphCameraResizeOutcome::Unchanged
        );
        assert_eq!(empty.camera(), None);
    }

    #[test]
    fn camera_move_outcomes_match_oracle_dismissal_law() {
        // parity: onCameraMove fires for every transform applied
        // through d3-zoom (graph-canvas.ts:699-703) — user wheel/pan
        // AND the resize fit/center-anchor (:754-755,900-906) — and
        // graph-view dismisses selection + ctx menu there
        // (graph-view.tsx:1400-1404). User ops report `moved`; resize
        // reports via `camera_move_fires`.
        let mut state = fitted_camera_state();
        assert!(state.wheel((400.0, 300.0), -120.0, false)); // user wheel fires
        assert!(state.pan_by(5.0, 0.0)); // user pan fires
        assert!(!state.wheel((400.0, 300.0), 0.0, false)); // no-op: silent
        assert!(GraphCameraResizeOutcome::Fitted.camera_move_fires());
        assert!(GraphCameraResizeOutcome::CenterAnchored.camera_move_fires());
        assert!(!GraphCameraResizeOutcome::Unchanged.camera_move_fires());
        // fit-once via resize reports Fitted (fires); a repeat size
        // reports Unchanged (silent).
        let mut fresh = GraphCameraState::new();
        assert_eq!(
            fresh.on_resize(800.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Fitted
        );
        assert_eq!(
            fresh.on_resize(800.0, 600.0, Some(CAM_TEST_BOUNDS)),
            GraphCameraResizeOutcome::Unchanged
        );
        // Unfit state: wheel/pan before materializing a camera are
        // inert (the app ensures the fit first from current bounds).
        let mut unfit = GraphCameraState::new();
        assert!(!unfit.wheel((10.0, 10.0), -100.0, false));
        assert!(!unfit.pan_by(10.0, 0.0));
        assert_eq!(unfit.camera(), None);
    }
}
