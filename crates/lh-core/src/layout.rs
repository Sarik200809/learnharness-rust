//! The layout engine — d3-force, everywhere (DECIDED 2026-09-13 in TS).
//!
//! TS: `src/core/layout.ts` (`createGraphSimulation`, `incrementalLayout`)
//! over the published `d3-force@3.0.0` + `d3-quadtree@3.0.1` sources
//! (`link.js`, `manyBody.js`, `lcg.js`, `jiggle.js`, `simulation.js`,
//! `x.js`/`y.js`, quadtree `cover`/`add`/`visit`/`visitAfter`), and
//! `src/core/layout-settle.ts` (the warm-start settle composition, whose
//! pure core — `getGraph` → `deriveView` → partition → `incrementalLayout`
//! — the tests below pin; the store-facing settle lives outside lh-core).
//! Spec 04; PORT-PLAN "Layout design": settle is off-mode only in S1+S2.
//!
//! Determinism discipline (PORT-PLAN layout section): no FMA (plain
//! `*`/`+`), sequential loops only (no rayon/parallel reduction — every
//! f64 accumulation follows TS order), hash maps are lookup-only
//! (insertion-ordered `Vec`s carry every order-sensitive walk), and
//! expression shapes are verbatim left-associative transcriptions of the
//! JS they mirror. The d3 LCG and the link/charge `jiggle` draws form ONE
//! continuous sequence per simulation (link force before charge force
//! each tick, never reseeded).
//!
//! Scope (S3): the depth modes (`vertical`/`radial`) are implemented in
//! [`create_graph_simulation`] (inference depths via Tarjan SCC
//! condensation, mode-projected gravity/clusterPull, the depth row/ring
//! force, and the imp midpoint anchor) and in
//! [`run_layout_simulation`] (the incremental settle with depth-aware
//! seeding/re-blend). [`incremental_layout`] keeps its S2 off-mode-only
//! signature (the server settle passes no depth anchor) and remains
//! bit-identical to S2.
//!
//! Known ≤1 ulp divergence risks vs V8: `f64::hypot` (rim radius,
//! radial depth/cluster projections), `f64::cos`/`sin` (rim seeds,
//! radial re-blend), `f64::atan2` (radial re-blend) — libm vs V8's
//! implementations can differ by 1 ulp, which only affects fresh
//! rim-seed placement and then decays under the anchor re-blend. The
//! off-mode settle (all nodes anchored) uses no transcendentals at
//! all: link/charge/gravity/cluster math is `+ - * / sqrt` only, and
//! `sqrt` is IEEE-exact; the vertical depth path likewise (the
//! differential tests below measure Δ = 0 there, and ≤ 1.5e-13 on the
//! radial vectors, against the allowed Tier-2 1e-6).

use std::collections::{BTreeSet, HashMap, HashSet};
use std::fmt;

use crate::graph::{GraphEdge, ImpLink, Position};
use crate::question::seeded_random;
use crate::session_clusters::BirthSessionCluster;

// ─── constants (layout.ts:220-250) ───────────────────────────────────────────

/// Link spring rest length (world units). TS: `LINK_DISTANCE`
/// (`layout.ts:220`).
pub const LINK_DISTANCE: f64 = 40.0;
/// Many-body repulsion strength (negative). TS: `CHARGE_STRENGTH`
/// (`layout.ts:229`).
pub const CHARGE_STRENGTH: f64 = -240.0;
/// Per-tick anchor re-blend: fraction of an anchored node's displacement
/// from its anchor that survives each tick. TS: `ANCHOR_RETENTION`
/// (`layout.ts:236`).
pub const ANCHOR_RETENTION: f64 = 0.85;
/// Gravity strength once an anchored core exists. TS:
/// `INCREMENTAL_GRAVITY` (`layout.ts:246`).
pub const INCREMENTAL_GRAVITY: f64 = 0.12;
/// Gravity strength on the cold bootstrap (no anchored core). TS:
/// `BOOTSTRAP_GRAVITY` (`layout.ts:243`).
pub const BOOTSTRAP_GRAVITY: f64 = 0.2;
/// Default cluster-centroid pull strength (tuned by replay). TS:
/// `CLUSTER_PULL_STRENGTH` (`layout.ts:250`).
pub const CLUSTER_PULL_STRENGTH: f64 = 0.15;
/// d3's default alpha decay, the literal the merge settle uses
/// (~300 ticks to anneal). TS: `options.alphaDecay ?? 0.0228`
/// (`layout.ts:297`).
pub const DEFAULT_ALPHA_DECAY: f64 = 0.0228;
/// d3's default velocity decay (friction). TS:
/// `options.velocityDecay ?? 0.4` (`layout.ts:298`); the simulation
/// integrates with the retention `1.0 - velocity_decay`, computed once
/// at creation (d3 `simulation.js`: `velocityDecay` getter returns
/// `1 - velocityDecay`, the stepper multiplies by the retention).
pub const DEFAULT_VELOCITY_DECAY: f64 = 0.4;
/// Ticks per incremental settle. TS: `options.ticks ?? 300`
/// (`layout.ts:548`).
pub const SETTLE_TICKS: usize = 300;
/// Implication-node id prefix: links touching one get half rest length.
/// TS: `IMP_ID_PREFIX` (`layout.ts:226`).
const IMP_ID_PREFIX: &str = "arg_";

// ─── errors ──────────────────────────────────────────────────────────────────

/// Layout failures. A dangling link endpoint is a typed error here
/// (delegated Q4) where d3 throws `node not found: <id>` during force
/// initialization (`link.js` `find`); the id reported is the first
/// missing endpoint in edge order, source before target per link.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LayoutError {
    /// A link endpoint names no node in the simulation.
    NodeNotFound(String),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // d3-force link.js `find`: `throw new Error("node not found: " + nodeId)`
            LayoutError::NodeNotFound(id) => write!(f, "node not found: {id}"),
        }
    }
}

impl std::error::Error for LayoutError {}

// ─── API shapes (layout.ts:38-218) ───────────────────────────────────────────

/// A node the simulation mutates (`x`/`y`/`vx`/`vy`; `fx`/`fy` = pinned).
/// TS: `LayoutNode extends SimulationNodeDatum` (`layout.ts:39-41`).
#[derive(Debug, Clone, PartialEq)]
pub struct SimNode {
    pub id: String,
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    /// Pinned x (`fx` in d3): when present the node is placed here each
    /// tick and its velocity zeroed.
    pub fx: Option<f64>,
    /// Pinned y (`fy` in d3).
    pub fy: Option<f64>,
    /// Position in the simulation's node array, assigned at creation
    /// (d3 `simulation.js` `initializeNodes`).
    pub index: usize,
}

impl SimNode {
    /// An unpinned node at rest (`vx = vy = 0`, the state
    /// `incrementalLayout` seeds).
    pub fn new(id: &str, x: f64, y: f64) -> Self {
        Self {
            id: id.to_string(),
            x,
            y,
            vx: 0.0,
            vy: 0.0,
            fx: None,
            fy: None,
            index: 0,
        }
    }
}

/// How the inference rank is expressed spatially. TS: `DepthAnchorMode`
/// (`layout.ts:54`). All three modes are implemented (S3): `Off` is the
/// free layout; `Vertical`/`Radial` drive the depth force in
/// [`create_graph_simulation`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthAnchorMode {
    #[default]
    Off,
    Vertical,
    Radial,
}

/// Inference-depth anchoring parameters. TS: `DepthAnchor`
/// (`layout.ts:56-67`).
#[derive(Debug, Clone, PartialEq)]
pub struct DepthAnchor {
    pub mode: DepthAnchorMode,
    /// Anchor pull toward the level (same units as clusterPull).
    pub strength: f64,
    /// Distance between consecutive inference levels (world units).
    pub spacing: f64,
    /// Baseline point: vertical uses `.y` as the depth-0 line; radial
    /// uses the full point as the ring center. TS default `(0, 0)`.
    pub center: Option<Position>,
    /// Inner ring radius (radial only; depth-0 nodes sit at this ring).
    pub base_radius: Option<f64>,
}

/// Inference depth per node: the longest chain of directed edges from a
/// base node. TS: `inferenceDepths` (`layout.ts:76-160`).
///
/// CYCLE-SAFE: Tarjan SCC condensation collapses each strongly connected
/// component to one super-node, ranks the (always acyclic) condensation,
/// and every cycle member shares its component's depth — mutual support
/// reads as equal footing. Edges are directed premise → conclusion
/// (the logical edge list's shape); self-loops and endpoints naming no
/// node in `node_ids` are skipped, and a node touched by no (valid)
/// edge is depth 0. The walk is the TS iterative Tarjan verbatim,
/// carried on node indices (valid ids in first-occurrence order,
/// adjacency in edge order) so every order-sensitive step matches;
/// the result is a lookup map, one entry per distinct node id.
///
/// Determinism note: a component's depth is the longest-path length in
/// the condensation DAG, independent of discovery order, so the
/// predecessor sets' iteration order cannot affect any value (integer
/// max is exact and commutative). They are `BTreeSet`s regardless, so
/// the walk itself is fully deterministic.
pub fn inference_depths(node_ids: &[String], edges: &[GraphEdge]) -> HashMap<String, i64> {
    // `valid` (layout.ts:80): the node ids, insertion-ordered, deduped.
    let mut valid_ids: Vec<String> = Vec::new();
    let mut valid_index: HashMap<String, usize> = HashMap::new();
    for id in node_ids {
        if !valid_index.contains_key(id) {
            valid_index.insert(id.clone(), valid_ids.len());
            valid_ids.push(id.clone());
        }
    }
    let n = valid_ids.len();

    // Adjacency over valid, non-self-loop edges, in edge order
    // (layout.ts:81-87).
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for e in edges {
        if e.from == e.to {
            continue;
        }
        let (Some(&from), Some(&to)) = (valid_index.get(&e.from), valid_index.get(&e.to)) else {
            continue;
        };
        adj[from].push(to);
    }

    // Iterative Tarjan SCC (layout.ts:89-140), verbatim on indices.
    let mut num: Vec<Option<usize>> = vec![None; n];
    let mut low: Vec<usize> = vec![0; n];
    let mut on_stack = vec![false; n];
    let mut stack: Vec<usize> = Vec::new();
    let mut comp: Vec<Option<usize>> = vec![None; n];
    let mut counter = 0usize;
    let mut comp_count = 0usize;
    for start in 0..n {
        if num[start].is_some() {
            continue;
        }
        num[start] = Some(counter);
        low[start] = counter;
        counter += 1;
        stack.push(start);
        on_stack[start] = true;
        let mut work: Vec<(usize, usize)> = vec![(start, 0)];
        while let Some(&(v, frame_idx)) = work.last() {
            if frame_idx < adj[v].len() {
                if let Some(frame) = work.last_mut() {
                    frame.1 += 1;
                }
                let w = adj[v][frame_idx];
                if num[w].is_none() {
                    num[w] = Some(counter);
                    low[w] = counter;
                    counter += 1;
                    stack.push(w);
                    on_stack[w] = true;
                    work.push((w, 0));
                } else if on_stack[w] {
                    if let Some(nw) = num[w] {
                        low[v] = low[v].min(nw);
                    }
                }
            } else {
                work.pop();
                if let Some(nv) = num[v] {
                    if low[v] == nv {
                        while let Some(w) = stack.pop() {
                            on_stack[w] = false;
                            comp[w] = Some(comp_count);
                            if w == v {
                                break;
                            }
                        }
                        comp_count += 1;
                    }
                }
                if let Some(&(parent, _)) = work.last() {
                    low[parent] = low[parent].min(low[v]);
                }
            }
        }
    }

    // Condensation predecessors (layout.ts:144-150): component `b`
    // gains predecessor `a` for each `a -> b` edge crossing components.
    // A BTreeSet mirrors the JS `Set` dedup; iteration order is sorted,
    // and the integer max below is order-independent besides.
    let mut preds: Vec<BTreeSet<usize>> = vec![BTreeSet::new(); comp_count];
    for e in edges {
        let (Some(a), Some(b)) = (
            valid_index.get(&e.from).and_then(|&i| comp[i]),
            valid_index.get(&e.to).and_then(|&i| comp[i]),
        ) else {
            continue;
        };
        if a == b {
            continue;
        }
        preds[b].insert(a);
    }

    // Longest path over the condensation. Tarjan emits sinks first, so
    // descending comp index = topological order (sources first)
    // (layout.ts:151-156).
    let mut depth = vec![0i64; comp_count];
    for c in (0..comp_count).rev() {
        let mut d = 0i64;
        for &p in &preds[c] {
            d = d.max(depth[p] + 1);
        }
        depth[c] = d;
    }

    // One entry per node id (layout.ts:157-159); an id Tarjan never
    // reached would read 0, as the JS `?? 0` does.
    let mut out: HashMap<String, i64> = HashMap::new();
    for (i, id) in valid_ids.iter().enumerate() {
        let d = comp[i].map(|c| depth[c]).unwrap_or(0);
        out.insert(id.clone(), d);
    }
    out
}

/// Center-of-mass gravity: d3 `forceX`/`forceY` toward `(x, y)` with the
/// given per-node strength. TS: `SimOptions.gravity` combined with
/// `forceX(g.x).strength(g.strength)` / `forceY(g.y).strength(...)`
/// (`layout.ts:172, 371-373`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Gravity {
    pub x: f64,
    pub y: f64,
    pub strength: f64,
}

/// The cluster centroid pull: members of each cluster accelerate toward
/// their own cluster's centroid. TS: `SimOptions.clusterPull`
/// (`layout.ts:199-202`); strength 0 or no clusters = force off.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterPullOptions {
    pub clusters: Vec<BirthSessionCluster>,
    pub strength: f64,
}

/// Options for [`create_graph_simulation`]. TS: `SimOptions`
/// (`layout.ts:162-203`). `logical_edges`/`imp_links` feed only the
/// depth pass (computed when the mode is not `Off`); springs always run
/// over the drawn `edges`. `ticks`/`anchor_retention` are consumed only
/// by [`run_layout_simulation`] (TS carries them on
/// `IncrementalLayoutOptions`, `layout.ts:513-517`); `create_graph_simulation`
/// ignores them.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct SimOptions {
    /// Link spring rest length (world units); default [`LINK_DISTANCE`].
    pub link_distance: Option<f64>,
    /// Link spring stiffness MULTIPLIER (1 = d3's default
    /// 1/min(degree) stiffness).
    pub link_strength: Option<f64>,
    /// Many-body repulsion strength (negative); default
    /// [`CHARGE_STRENGTH`].
    pub charge_strength: Option<f64>,
    /// Center-of-mass gravity.
    pub gravity: Option<Gravity>,
    /// Alpha decay per tick; default [`DEFAULT_ALPHA_DECAY`].
    pub alpha_decay: Option<f64>,
    /// Velocity damping per tick; default [`DEFAULT_VELOCITY_DECAY`].
    pub velocity_decay: Option<f64>,
    /// Inference-depth anchoring. Off by default.
    pub depth_anchor: Option<DepthAnchor>,
    /// Ticks for [`run_layout_simulation`]; default [`SETTLE_TICKS`].
    /// Ignored by [`create_graph_simulation`].
    pub ticks: Option<usize>,
    /// Per-tick anchor re-blend retention for [`run_layout_simulation`]
    /// (1 = fully pinned); default [`ANCHOR_RETENTION`]. Ignored by
    /// [`create_graph_simulation`].
    pub anchor_retention: Option<f64>,
    /// The LOGICAL edge list for the (S3) depth pass. Absent = `edges`.
    pub logical_edges: Option<Vec<GraphEdge>>,
    /// The derived imp nodes' chain linkage for the (S3) midpoint anchor.
    pub imp_links: Option<Vec<ImpLink>>,
    /// The cluster centroid pull (off when absent, strength 0, or no
    /// clusters).
    pub cluster_pull: Option<ClusterPullOptions>,
}

// ─── the shared LCG + jiggle (d3-force lcg.js / jiggle.js) ───────────────────

/// d3-force's `lcg()`: one continuous sequence per simulation, seeded
/// `s = 1`, never reseeded. `s = (1664525*s + 1013904223) % 2^32`, drawn
/// as `s / 2^32`. JS evaluates this in f64 (exact here: the product is
/// < 2^53); the u64 form is bit-identical.
#[derive(Debug, Clone)]
struct Lcg {
    state: u64,
}

impl Lcg {
    fn new() -> Self {
        Self { state: 1 }
    }

    fn next_f64(&mut self) -> f64 {
        self.state = (1_664_525 * self.state + 1_013_904_223) % 4_294_967_296;
        self.state as f64 / 4_294_967_296.0
    }

    /// d3-force `jiggle.js`: `(random() - 0.5) * 1e-6` — one draw.
    fn jiggle(&mut self) -> f64 {
        (self.next_f64() - 0.5) * 1e-6
    }
}

// ─── quadtree arena (d3-quadtree@3.0.1) ──────────────────────────────────────
//
// Literal port of the published sources into an index arena: `cover`
// (integer extent, doubling), `addAll` (extent = valid points, then
// `cover(x0, y0).cover(x1, y1)`, then adds in data order), `add`
// (descend/split/coincident-prepend), `visit` and `visitAfter` stack
// procedures. A JS internal node is an `Array(4)`; a leaf is
// `{data, next?}` — chained coincident leaves become consecutive arena
// cells linked by `next`. `x`/`y`/`value` are the properties
// `manyBody`'s accumulate attaches to each cell.

#[derive(Debug, Clone)]
struct QuadCell {
    internal: bool,
    children: [Option<usize>; 4],
    data: Option<usize>,
    next: Option<usize>,
    x: f64,
    y: f64,
    value: f64,
}

struct QuadTree {
    cells: Vec<QuadCell>,
    root: Option<usize>,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl QuadTree {
    fn empty() -> Self {
        Self {
            cells: Vec::new(),
            root: None,
            x0: f64::NAN,
            y0: f64::NAN,
            x1: f64::NAN,
            y1: f64::NAN,
        }
    }

    fn new_leaf(&mut self, data: usize) -> usize {
        self.cells.push(QuadCell {
            internal: false,
            children: [None; 4],
            data: Some(data),
            next: None,
            x: 0.0,
            y: 0.0,
            value: 0.0,
        });
        self.cells.len() - 1
    }

    fn new_internal(&mut self) -> usize {
        self.cells.push(QuadCell {
            internal: true,
            children: [None; 4],
            data: None,
            next: None,
            x: 0.0,
            y: 0.0,
            value: 0.0,
        });
        self.cells.len() - 1
    }

    /// `cover.js` verbatim, including the leaf-root quirk: when the
    /// doubling loop wraps the root but the root is a leaf
    /// (`this._root.length` falsy), the wrapper is discarded and only
    /// the extent grows.
    fn cover(&mut self, x: f64, y: f64) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let (mut x0, mut y0, mut x1, mut y1) = (self.x0, self.y0, self.x1, self.y1);
        if x0.is_nan() {
            // Integer extent so later doubling never shifts boundaries.
            x0 = x.floor();
            x1 = x0 + 1.0;
            y0 = y.floor();
            y1 = y0 + 1.0;
        } else {
            let span = x1 - x0;
            let mut z = if span == 0.0 || span.is_nan() {
                1.0
            } else {
                span
            };
            let mut node = self.root;
            let mut iterations = 0usize;
            while x0 > x || x >= x1 || y0 > y || y >= y1 {
                iterations += 1;
                if iterations > 1024 || !z.is_finite() {
                    break;
                }
                let i = (((y < y0) as usize) << 1) | (x < x0) as usize;
                let parent = self.new_internal();
                self.cells[parent].children[i] = node;
                node = Some(parent);
                z *= 2.0;
                if !z.is_finite() {
                    break;
                }
                match i {
                    0 => {
                        x1 = x0 + z;
                        y1 = y0 + z;
                    }
                    1 => {
                        x0 = x1 - z;
                        y1 = y0 + z;
                    }
                    2 => {
                        x1 = x0 + z;
                        y0 = y1 - z;
                    }
                    _ => {
                        x0 = x1 - z;
                        y0 = y1 - z;
                    }
                }
            }
            if let Some(root) = self.root {
                if self.cells[root].internal {
                    self.root = node;
                }
            }
        }
        self.x0 = x0;
        self.y0 = y0;
        self.x1 = x1;
        self.y1 = y1;
    }

    /// `add.js` `addAll`: points are `(x, y)` per data index; invalid
    /// (NaN-coordinate) points never enter the tree.
    fn add_all(&mut self, points: &[(f64, f64)]) {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for &(x, y) in points {
            if !x.is_finite() || !y.is_finite() {
                continue;
            }
            if x < x0 {
                x0 = x;
            }
            if x > x1 {
                x1 = x;
            }
            if y < y0 {
                y0 = y;
            }
            if y > y1 {
                y1 = y;
            }
        }
        if x0 > x1 || y0 > y1 {
            return;
        }
        self.cover(x0, y0);
        self.cover(x1, y1);
        for (i, &(x, y)) in points.iter().enumerate() {
            self.add_point(x, y, i, points);
        }
    }

    /// `add.js` `add(tree, x, y, d)` verbatim, with `parent`/`i` carried
    /// through the descent and the split loop exactly as in JS.
    fn add_point(&mut self, x: f64, y: f64, d: usize, points: &[(f64, f64)]) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let leaf = self.new_leaf(d);
        let Some(mut node) = self.root else {
            self.root = Some(leaf);
            return;
        };
        let (mut x0, mut y0, mut x1, mut y1) = (self.x0, self.y0, self.x1, self.y1);
        let mut parent: Option<usize> = None;
        let mut i: usize = 0;
        while self.cells[node].internal {
            let xm = (x0 + x1) / 2.0;
            let right = x >= xm;
            if right {
                x0 = xm;
            } else {
                x1 = xm;
            }
            let ym = (y0 + y1) / 2.0;
            let bottom = y >= ym;
            if bottom {
                y0 = ym;
            } else {
                y1 = ym;
            }
            i = ((bottom as usize) << 1) | (right as usize);
            parent = Some(node);
            match self.cells[node].children[i] {
                None => {
                    self.cells[node].children[i] = Some(leaf);
                    return;
                }
                Some(child) => node = child,
            }
        }
        // Exactly coincident with the existing leaf point? Prepend.
        let Some(existing) = self.cells[node].data else {
            return; // unreachable: descent only stops at a leaf
        };
        let (xp, yp) = points[existing];
        if x == xp && y == yp {
            self.cells[leaf].next = Some(node);
            match parent {
                Some(p) => self.cells[p].children[i] = Some(leaf),
                None => self.root = Some(leaf),
            }
            return;
        }
        // Split the leaf until old and new points separate (do/while).
        // Points 1 ulp apart (or a degenerate/deep split) can never
        // separate at f64 resolution: midpoints stop moving, so break
        // into the coincident-chain append instead of looping forever.
        let mut split_depth = 0usize;
        loop {
            split_depth += 1;
            let xm_probe = (x0 + x1) / 2.0;
            let ym_probe = (y0 + y1) / 2.0;
            if split_depth > 64
                || xm_probe == x0
                || xm_probe == x1
                || ym_probe == y0
                || ym_probe == y1
            {
                self.cells[leaf].next = Some(node);
                match parent {
                    Some(p) => self.cells[p].children[i] = Some(leaf),
                    None => self.root = Some(leaf),
                }
                return;
            }
            let new_parent = self.new_internal();
            match parent {
                Some(p) => self.cells[p].children[i] = Some(new_parent),
                None => self.root = Some(new_parent),
            }
            parent = Some(new_parent);
            let xm = (x0 + x1) / 2.0;
            let right = x >= xm;
            if right {
                x0 = xm;
            } else {
                x1 = xm;
            }
            let ym = (y0 + y1) / 2.0;
            let bottom = y >= ym;
            if bottom {
                y0 = ym;
            } else {
                y1 = ym;
            }
            let j = (((yp >= ym) as usize) << 1) | (xp >= xm) as usize;
            i = ((bottom as usize) << 1) | (right as usize);
            if i != j {
                let p = new_parent;
                self.cells[p].children[j] = Some(node);
                self.cells[p].children[i] = Some(leaf);
                return;
            }
        }
    }
}

// ─── the simulation ──────────────────────────────────────────────────────────

#[derive(Debug, Clone, Copy)]
struct ResolvedLink {
    source: usize,
    target: usize,
    strength: f64,
    bias: f64,
    distance: f64,
}

#[derive(Debug, Clone)]
struct ClusterPullState {
    /// Per-node cluster index (`-1` = unclustered), resolved once.
    node_cluster: Vec<i64>,
    k: usize,
    strength: f64,
}

/// The precomputed depth pass (present iff the mode is not `Off`):
/// per-node inference depths (f64 — imp midpoints sit on half-rows), the
/// orphan mask, and the depth force's constants. TS: `depthsComputed` +
/// `orphan` in `createGraphSimulation` (`layout.ts:320-369`), consumed
/// by the mode-projected gravity (`:371-395`), the projected
/// clusterPull (`:412-460`) and the depth force itself (`:463-509`).
/// The projections apply whenever the mode is non-off, even when
/// `strength <= 0` keeps the depth force itself off (`enabled`).
#[derive(Debug, Clone)]
struct DepthState {
    mode: DepthAnchorMode,
    /// Per-node depth scalar (0 when the rank map has no entry, the JS
    /// `depths.get(id) ?? 0`).
    values: Vec<f64>,
    /// Per-node orphan mask: no logical edges touch the node, and it is
    /// not an imp node carrying a midpoint anchor (the ORPHAN RULE).
    orphan: Vec<bool>,
    strength: f64,
    spacing: f64,
    center_x: f64,
    center_y: f64,
    base_radius: f64,
    /// The depth force registers only at `strength > 0`
    /// (`layout.ts:469`); the projections do not check this.
    enabled: bool,
}

/// A stopped d3 simulation over [`SimNode`]s: callers drive it manually
/// (`tick` per frame live, a bounded loop when settling). TS:
/// `createGraphSimulation`'s return (`layout.ts:258-511`) over
/// `forceSimulation` (`simulation.js`). Tick order (registration order):
/// link → charge → gravity (x/y pair off-mode, one mode-projected pass
/// otherwise) → clusterPull → depth, then velocity integration.
#[derive(Debug, Clone)]
pub struct GraphSimulation {
    /// The nodes, mutated in place (d3 semantics).
    pub nodes: Vec<SimNode>,
    links: Vec<ResolvedLink>,
    charge_strengths: Vec<f64>,
    gravity: Option<Gravity>,
    cluster_pull: Option<ClusterPullState>,
    depth: Option<DepthState>,
    alpha: f64,
    alpha_decay: f64,
    velocity_retention: f64,
    rng: Lcg,
}

impl GraphSimulation {
    /// The current annealing temperature (starts at 1; each tick moves
    /// it toward the 0 target by `alpha_decay`).
    pub fn alpha(&self) -> f64 {
        self.alpha
    }

    /// Advance one tick: decay alpha, apply every force in registration
    /// order, then integrate velocities into positions.
    pub fn tick(&mut self) {
        // simulation.js tick(): alpha += (alphaTarget - alpha) * alphaDecay, target 0.
        self.alpha += (0.0 - self.alpha) * self.alpha_decay;
        let alpha = self.alpha;
        self.apply_link(alpha);
        self.apply_charge(alpha);
        self.apply_gravity(alpha);
        self.apply_cluster_pull(alpha);
        self.apply_depth(alpha);
        // Velocity integration (`simulation.js`): pinned nodes snap to
        // fx/fy and zero their velocity; free nodes decay then move.
        let retention = self.velocity_retention;
        for node in &mut self.nodes {
            match node.fx {
                None => {
                    node.vx *= retention;
                    node.x += node.vx;
                }
                Some(fx) => {
                    node.x = fx;
                    node.vx = 0.0;
                }
            }
            match node.fy {
                None => {
                    node.vy *= retention;
                    node.y += node.vy;
                }
                Some(fy) => {
                    node.y = fy;
                    node.vy = 0.0;
                }
            }
        }
    }

    /// Advance `n` ticks.
    pub fn tick_n(&mut self, n: usize) {
        for _ in 0..n {
            self.tick();
        }
    }

    /// Current positions in node order, `{id, x, y}` per node.
    pub fn positions(&self) -> Vec<(String, Position)> {
        self.nodes
            .iter()
            .map(|n| (n.id.clone(), Position { x: n.x, y: n.y }))
            .collect()
    }

    /// `link.js` `force(alpha)` verbatim (iterations = 1): the falsy
    /// test is JS `||` — 0, -0 AND NaN all draw a jiggle, x before y.
    fn apply_link(&mut self, alpha: f64) {
        for li in 0..self.links.len() {
            let link = self.links[li];
            let (sx, sy, svx, svy) = {
                let s = &self.nodes[link.source];
                (s.x, s.y, s.vx, s.vy)
            };
            let (tx, ty, tvx, tvy) = {
                let t = &self.nodes[link.target];
                (t.x, t.y, t.vx, t.vy)
            };
            let mut x = tx + tvx - sx - svx;
            if x == 0.0 || x.is_nan() {
                x = self.rng.jiggle();
            }
            let mut y = ty + tvy - sy - svy;
            if y == 0.0 || y.is_nan() {
                y = self.rng.jiggle();
            }
            let mut l = (x * x + y * y).sqrt();
            l = (l - link.distance) / l * alpha * link.strength;
            x *= l;
            y *= l;
            let b = link.bias;
            let target = &mut self.nodes[link.target];
            target.vx -= x * b;
            target.vy -= y * b;
            let b = 1.0 - b;
            let source = &mut self.nodes[link.source];
            source.vx += x * b;
            source.vy += y * b;
        }
    }

    /// `manyBody.js` `force(alpha)`: rebuild the quadtree over current
    /// positions, `visitAfter(accumulate)`, then `visit(apply)` per node
    /// in array order. `distanceMin² = 1`, `distanceMax² = ∞`,
    /// `theta² = 0.81` (d3 defaults, untouched by layout.ts).
    fn apply_charge(&mut self, alpha: f64) {
        let points: Vec<(f64, f64)> = self.nodes.iter().map(|n| (n.x, n.y)).collect();
        let mut tree = QuadTree::empty();
        tree.add_all(&points);
        self.accumulate(&mut tree, &points);
        for i in 0..self.nodes.len() {
            self.charge_visit_node(&tree, i, alpha);
        }
    }

    /// `manyBody.js` `accumulate`, driven by the literal `visitAfter`
    /// stack procedure (push children 0,1,2,3; collect; callback in
    /// reverse-pop order — post-order).
    fn accumulate(&self, tree: &mut QuadTree, points: &[(f64, f64)]) {
        type Frame = (usize, f64, f64, f64, f64);
        let mut quads: Vec<Frame> = Vec::new();
        let mut next: Vec<Frame> = Vec::new();
        if let Some(root) = tree.root {
            quads.push((root, tree.x0, tree.y0, tree.x1, tree.y1));
        }
        while let Some((node, x0, y0, x1, y1)) = quads.pop() {
            if tree.cells[node].internal {
                let xm = (x0 + x1) / 2.0;
                let ym = (y0 + y1) / 2.0;
                let children = tree.cells[node].children;
                if let Some(c) = children[0] {
                    quads.push((c, x0, y0, xm, ym));
                }
                if let Some(c) = children[1] {
                    quads.push((c, xm, y0, x1, ym));
                }
                if let Some(c) = children[2] {
                    quads.push((c, x0, ym, xm, y1));
                }
                if let Some(c) = children[3] {
                    quads.push((c, xm, ym, x1, y1));
                }
            }
            next.push((node, x0, y0, x1, y1));
        }
        while let Some((node, _, _, _, _)) = next.pop() {
            if tree.cells[node].internal {
                // Internal: accumulate from child quadrants 0..3 in order.
                let mut strength = 0.0f64;
                let mut weight = 0.0f64;
                let mut x = 0.0f64;
                let mut y = 0.0f64;
                for i in 0..4 {
                    if let Some(c) = tree.cells[node].children[i] {
                        let child = &tree.cells[c];
                        let w = child.value.abs();
                        // JS: `if ((q = quad[i]) && (c = Math.abs(q.value)))`
                        if w != 0.0 && !w.is_nan() {
                            strength += child.value;
                            weight += w;
                            x += w * child.x;
                            y += w * child.y;
                        }
                    }
                }
                let cell = &mut tree.cells[node];
                cell.x = x / weight;
                cell.y = y / weight;
                cell.value = strength;
            } else {
                // Leaf: own point, and the coincident chain sums strengths.
                let Some(head) = tree.cells[node].data else {
                    continue; // unreachable: a leaf always carries data
                };
                tree.cells[node].x = points[head].0;
                tree.cells[node].y = points[head].1;
                let mut strength = 0.0f64;
                let mut q = Some(node);
                while let Some(cell_idx) = q {
                    let Some(data) = tree.cells[cell_idx].data else {
                        break;
                    };
                    strength += self.charge_strengths[data];
                    q = tree.cells[cell_idx].next;
                }
                tree.cells[node].value = strength;
            }
        }
    }

    /// `visit.js` for one query node: literal stack (push 3,2,1,0 so
    /// pop order is 0,1,2,3), prune when `apply` returns true.
    fn charge_visit_node(&mut self, tree: &QuadTree, node_idx: usize, alpha: f64) {
        type Frame = (usize, f64, f64, f64, f64);
        let mut quads: Vec<Frame> = Vec::new();
        if let Some(root) = tree.root {
            quads.push((root, tree.x0, tree.y0, tree.x1, tree.y1));
        }
        while let Some((node, x0, y0, x1, y1)) = quads.pop() {
            // JS apply(quad, x1, _, x2): frame x-bounds (x0, x1).
            let prune = self.charge_apply(tree, node, x0, x1, node_idx, alpha);
            if !prune && tree.cells[node].internal {
                let xm = (x0 + x1) / 2.0;
                let ym = (y0 + y1) / 2.0;
                let children = tree.cells[node].children;
                if let Some(c) = children[3] {
                    quads.push((c, xm, ym, x1, y1));
                }
                if let Some(c) = children[2] {
                    quads.push((c, x0, ym, xm, y1));
                }
                if let Some(c) = children[1] {
                    quads.push((c, xm, y0, x1, ym));
                }
                if let Some(c) = children[0] {
                    quads.push((c, x0, y0, xm, ym));
                }
            }
        }
    }

    /// `manyBody.js` `apply(quad, x1, _, x2)` verbatim. Returns true to
    /// prune (JS: `return true` on the Barnes-Hut path and on
    /// `!quad.value`; falsy otherwise). Jiggle here is strict-`=== 0`
    /// (no NaN case), x before y.
    fn charge_apply(
        &mut self,
        tree: &QuadTree,
        quad_idx: usize,
        x1: f64,
        x2: f64,
        node_idx: usize,
        alpha: f64,
    ) -> bool {
        let quad = &tree.cells[quad_idx];
        // `if (!quad.value) return true` — 0, -0 and NaN all prune.
        if quad.value == 0.0 || quad.value.is_nan() {
            return true;
        }
        let node = &self.nodes[node_idx];
        let mut x = quad.x - node.x;
        let mut y = quad.y - node.y;
        let w = x2 - x1;
        let mut l = x * x + y * y;
        let value = quad.value;
        // Barnes-Hut criterion: w²/theta² < l (theta² = 0.81).
        if w * w / 0.81 < l {
            if l < f64::INFINITY {
                if x == 0.0 {
                    x = self.rng.jiggle();
                    l += x * x;
                }
                if y == 0.0 {
                    y = self.rng.jiggle();
                    l += y * y;
                }
                if l < 1.0 {
                    l = (1.0 * l).sqrt();
                }
                let node = &mut self.nodes[node_idx];
                node.vx += x * value * alpha / l;
                node.vy += y * value * alpha / l;
            }
            return true;
        } else if quad.internal || l >= f64::INFINITY {
            return false;
        }
        // Direct leaf walk, with the close-range jiggle guard.
        if quad.data != Some(node_idx) || quad.next.is_some() {
            if x == 0.0 {
                x = self.rng.jiggle();
                l += x * x;
            }
            if y == 0.0 {
                y = self.rng.jiggle();
                l += y * y;
            }
            if l < 1.0 {
                l = (1.0 * l).sqrt();
            }
        }
        let mut q = Some(quad_idx);
        while let Some(cell_idx) = q {
            let cell = &tree.cells[cell_idx];
            let Some(data) = cell.data else { break };
            if data != node_idx {
                let w = self.charge_strengths[data] * alpha / l;
                let node = &mut self.nodes[node_idx];
                node.vx += x * w;
                node.vy += y * w;
            }
            q = cell.next;
        }
        false
    }

    /// Gravity, mode-projected (`layout.ts:370-395`).
    ///
    /// Off-mode: d3 `forceX` then `forceY` (`x.js`/`y.js`), two passes in
    /// node order; the per-node strength is the scalar `g.strength`, so
    /// `vx += (gx - x) * strength * alpha` left-associative.
    ///
    /// Non-off: ONE pass in node order with per-node branching (the TS
    /// custom force): `vertical` pulls x toward `g.x` for EVERY node
    /// (structured and orphan alike — the depth force owns y); `radial`
    /// pulls orphans fully toward `(g.x, g.y)` and structured nodes not
    /// at all (the rings own the radius). Arithmetic per node is exactly
    /// d3's `(g - pos) * strength * alpha`.
    fn apply_gravity(&mut self, alpha: f64) {
        let Some(g) = self.gravity else {
            return;
        };
        match &self.depth {
            None => {
                for node in &mut self.nodes {
                    node.vx += (g.x - node.x) * g.strength * alpha;
                }
                for node in &mut self.nodes {
                    node.vy += (g.y - node.y) * g.strength * alpha;
                }
            }
            Some(depth) => {
                let mode = depth.mode;
                for i in 0..self.nodes.len() {
                    let orphan = self.depth.as_ref().map(|d| d.orphan[i]).unwrap_or(false);
                    let node = &mut self.nodes[i];
                    if mode == DepthAnchorMode::Vertical {
                        node.vx += (g.x - node.x) * g.strength * alpha;
                    } else if orphan {
                        node.vx += (g.x - node.x) * g.strength * alpha;
                        node.vy += (g.y - node.y) * g.strength * alpha;
                    }
                    // radial + structured: nothing — the rings own the radius.
                }
            }
        }
    }

    /// The cluster centroid pull, mode-projected (`layout.ts:419-460`):
    /// two O(n) passes per tick — sums in node order, then pulls;
    /// clusters with fewer than 2 present members skip themselves.
    /// Orphans take the full 2D pull in any mode; structured nodes take
    /// x-only in `vertical` (the depth force owns y) and the tangential
    /// component only in `radial` (about the depth centre — the radial
    /// component would drag members off their rings). Off-mode (no
    /// depth state) is the full 2D pull.
    fn apply_cluster_pull(&mut self, alpha: f64) {
        let Some(cp) = &self.cluster_pull else {
            return;
        };
        let mut sum_x = vec![0.0f64; cp.k];
        let mut sum_y = vec![0.0f64; cp.k];
        let mut cnt = vec![0.0f64; cp.k];
        for (i, node) in self.nodes.iter().enumerate() {
            let ci = cp.node_cluster[i];
            if ci < 0 {
                continue;
            }
            let ci = ci as usize;
            sum_x[ci] += node.x;
            sum_y[ci] += node.y;
            cnt[ci] += 1.0;
        }
        let node_cluster = &cp.node_cluster;
        let strength = cp.strength;
        // Depth-mode scalars (copied out so the pull loop can borrow the
        // nodes mutably; `orphan[i]` is a Copy read per node).
        let (mode, ring_cx, ring_cy) = match &self.depth {
            Some(d) => (d.mode, d.center_x, d.center_y),
            None => (DepthAnchorMode::Off, 0.0, 0.0),
        };
        for i in 0..self.nodes.len() {
            let ci = node_cluster[i];
            if ci < 0 || cnt[ci as usize] < 2.0 {
                continue;
            }
            let ci = ci as usize;
            let orphan = self.depth.as_ref().map(|d| d.orphan[i]).unwrap_or(false);
            let node = &mut self.nodes[i];
            let px = node.x;
            let py = node.y;
            let ux = sum_x[ci] / cnt[ci] - px;
            let uy = sum_y[ci] / cnt[ci] - py;
            if orphan {
                // Orphans: full regular-view pull (the ORPHAN RULE).
                node.vx += ux * strength * alpha;
                node.vy += uy * strength * alpha;
            } else if mode == DepthAnchorMode::Vertical {
                node.vx += ux * strength * alpha;
            } else if mode == DepthAnchorMode::Radial {
                let rx = px - ring_cx;
                let ry = py - ring_cy;
                let r = rx.hypot(ry);
                if r > 1e-9 {
                    // Tangential component: u − (u·r̂)r̂
                    let dot = (ux * rx + uy * ry) / (r * r);
                    node.vx += (ux - dot * rx) * strength * alpha;
                    node.vy += (uy - dot * ry) * strength * alpha;
                }
            } else {
                node.vx += ux * strength * alpha;
                node.vy += uy * strength * alpha;
            }
        }
    }

    /// The inference-depth force (`layout.ts:477-508`): one O(n) pull
    /// pass per tick toward the node's level (`vertical`: the row
    /// `baseY - depth * spacing` on y only) or ring (`radial`: the
    /// radius `baseRadius + depth * spacing` along the node's current
    /// direction from the centre, with the deterministic +x nudge at
    /// the exact centre). Orphans skip. Registered only at positive
    /// strength (`enabled`); with the force off the projections in
    /// gravity/clusterPull still apply.
    fn apply_depth(&mut self, alpha: f64) {
        let Some(depth) = &self.depth else {
            return;
        };
        if !depth.enabled {
            return;
        }
        let mode = depth.mode;
        let strength = depth.strength;
        let spacing = depth.spacing;
        let center_x = depth.center_x;
        let center_y = depth.center_y;
        let base_radius = depth.base_radius;
        if mode == DepthAnchorMode::Vertical {
            let base_y = center_y;
            for i in 0..self.nodes.len() {
                let orphan = self.depth.as_ref().map(|d| d.orphan[i]).unwrap_or(false);
                if orphan {
                    continue;
                }
                let value = self.depth.as_ref().map(|d| d.values[i]).unwrap_or(0.0);
                let target_y = base_y - value * spacing;
                let node = &mut self.nodes[i];
                node.vy += (target_y - node.y) * strength * alpha;
            }
        } else if mode == DepthAnchorMode::Radial {
            for i in 0..self.nodes.len() {
                let orphan = self.depth.as_ref().map(|d| d.orphan[i]).unwrap_or(false);
                if orphan {
                    continue;
                }
                let value = self.depth.as_ref().map(|d| d.values[i]).unwrap_or(0.0);
                let node = &mut self.nodes[i];
                let dx = node.x - center_x;
                let dy = node.y - center_y;
                // Degenerate direction at the exact ring center: nudge
                // outward on a deterministic axis.
                let r = dx.hypot(dy);
                let ux = if r > 1e-9 { dx / r } else { 1.0 };
                let uy = if r > 1e-9 { dy / r } else { 0.0 };
                let target = base_radius + value * spacing;
                let mag = (target - r) * strength * alpha;
                node.vx += ux * mag;
                node.vy += uy * mag;
            }
        }
    }
}

/// Build a stopped simulation over `nodes` with the one TS force set:
/// link springs (rest [`LINK_DISTANCE`] or `link_distance`, halved for
/// links touching an `arg_` imp node; strength
/// `link_strength / min(degree)` with degree counted over the drawn
/// edges, self-loops counting twice), many-body charge, gravity
/// (mode-projected when a depth anchor is present), the cluster
/// centroid pull (likewise projected), and — at non-off depth with
/// strength > 0 — the depth row/ring force. TS: `createGraphSimulation`
/// (`layout.ts:258-511`).
///
/// # Errors
/// [`LayoutError::NodeNotFound`] on the first edge endpoint (edge
/// order, source before target) naming no node — d3's `find` throw.
pub fn create_graph_simulation(
    mut nodes: Vec<SimNode>,
    edges: &[GraphEdge],
    options: SimOptions,
) -> Result<GraphSimulation, LayoutError> {
    // simulation.js initializeNodes: index, fx/fy placement, the
    // phyllotaxis seed for undefined positions (unreachable through
    // SimNode's f64 fields unless a caller passes NaN), zero velocities.
    let initial_angle = std::f64::consts::PI * (3.0 - 5.0f64.sqrt());
    for (i, node) in nodes.iter_mut().enumerate() {
        node.index = i;
        // Non-finite pins are treated as absent (a ±Inf/NaN fx/fy would
        // otherwise seed an infinite quadtree extent).
        if matches!(node.fx, Some(v) if !v.is_finite()) {
            node.fx = None;
        }
        if matches!(node.fy, Some(v) if !v.is_finite()) {
            node.fy = None;
        }
        if let Some(fx) = node.fx {
            node.x = fx;
        }
        if let Some(fy) = node.fy {
            node.y = fy;
        }
        if !node.x.is_finite() || !node.y.is_finite() {
            let radius = 10.0 * ((i as f64) + 0.5).sqrt();
            // JS: initialRadius * Math.sqrt(0.5 + i) — same value.
            let angle = (i as f64) * initial_angle;
            node.x = radius * angle.cos();
            node.y = radius * angle.sin();
        }
        if !node.vx.is_finite() || !node.vy.is_finite() {
            node.vx = 0.0;
            node.vy = 0.0;
        }
    }

    // Degree over the DRAWN edges as id strings (layout.ts:265-269);
    // a self-loop contributes 2 (one per endpoint slot).
    let mut degree_by_id: HashMap<String, usize> = HashMap::new();
    for e in edges {
        *degree_by_id.entry(e.from.clone()).or_insert(0) += 1;
        *degree_by_id.entry(e.to.clone()).or_insert(0) += 1;
    }
    // link.js initialize: nodeById (last duplicate id wins, JS Map),
    // resolve endpoints (source first), count by node index, bias and
    // the strength/distance closures evaluated once.
    let mut node_by_id: HashMap<String, usize> = HashMap::new();
    for (i, n) in nodes.iter().enumerate() {
        node_by_id.insert(n.id.clone(), i);
    }
    let link_strength_mult = options.link_strength.unwrap_or(1.0);
    let link_distance = options.link_distance.unwrap_or(LINK_DISTANCE);
    let mut counts = vec![0usize; nodes.len()];
    let mut links: Vec<ResolvedLink> = Vec::with_capacity(edges.len());
    for e in edges {
        let source = *node_by_id
            .get(&e.from)
            .ok_or_else(|| LayoutError::NodeNotFound(e.from.clone()))?;
        let target = *node_by_id
            .get(&e.to)
            .ok_or_else(|| LayoutError::NodeNotFound(e.to.clone()))?;
        counts[source] += 1;
        counts[target] += 1;
        let deg = |id: &str| degree_by_id.get(id).copied().unwrap_or(1);
        let strength = (link_strength_mult * 1.0)
            / (deg(&nodes[source].id).min(deg(&nodes[target].id)) as f64);
        let distance = if nodes[source].id.starts_with(IMP_ID_PREFIX)
            || nodes[target].id.starts_with(IMP_ID_PREFIX)
        {
            link_distance / 2.0
        } else {
            link_distance
        };
        let bias = counts[source] as f64 / (counts[source] + counts[target]) as f64;
        // Bias is recomputed over final counts below; the value here is
        // replaced once every link is resolved (d3 does two passes).
        links.push(ResolvedLink {
            source,
            target,
            strength,
            bias,
            distance,
        });
    }
    for link in &mut links {
        link.bias = counts[link.source] as f64 / (counts[link.source] + counts[link.target]) as f64;
    }

    let charge_strength = options.charge_strength.unwrap_or(CHARGE_STRENGTH);
    let charge_strengths = vec![charge_strength; nodes.len()];

    // The depth pass (layout.ts:316-369), computed once at creation:
    // proposition ranks from `inferenceDepths` over the LOGICAL edges
    // (absent = the drawn edges), then the imp midpoint anchor — an
    // imp node's depth is (highest premise + conclusion) / 2, strictly
    // between the premise row and the conclusion row. The orphan mask
    // marks nodes no (valid, non-self-loop) logical edge touches,
    // except midpoint-anchored imp nodes, which are structured.
    let depth_mode = options
        .depth_anchor
        .as_ref()
        .map(|da| da.mode)
        .unwrap_or(DepthAnchorMode::Off);
    let depth_state = if depth_mode == DepthAnchorMode::Off {
        None
    } else if let Some(da) = &options.depth_anchor {
        let depth_edges: &[GraphEdge] = options.logical_edges.as_deref().unwrap_or(edges);
        let valid: HashSet<String> = nodes.iter().map(|n| n.id.clone()).collect();
        let mut connected: HashSet<String> = HashSet::new();
        for e in depth_edges {
            // Self-loops and dangling endpoints are not a structure
            // (same guards as inferenceDepths).
            if e.from == e.to || !valid.contains(&e.from) || !valid.contains(&e.to) {
                continue;
            }
            connected.insert(e.from.clone());
            connected.insert(e.to.clone());
        }
        // Proposition ranks first (imp nodes carry no rank — the
        // midpoint pass below spaces them between rows).
        let prop_ids: Vec<String> = nodes
            .iter()
            .filter(|n| !n.id.starts_with(IMP_ID_PREFIX))
            .map(|n| n.id.clone())
            .collect();
        let mut depths: HashMap<String, f64> = inference_depths(&prop_ids, depth_edges)
            .into_iter()
            .map(|(id, d)| (id, d as f64))
            .collect();
        // The imp midpoint anchor (layout.ts:343-362): incomplete
        // linkage (a premise or the conclusion has no rank) leaves the
        // imp node unanchored — the legacy orphan exemption.
        let mut anchored: HashSet<String> = HashSet::new();
        if let Some(imp_links) = &options.imp_links {
            for link in imp_links {
                let Some(&conclusion_depth) = depths.get(&link.conclusion) else {
                    continue;
                };
                if link.premises.is_empty() {
                    continue;
                }
                let mut highest = f64::NEG_INFINITY;
                let mut complete = true;
                for premise in &link.premises {
                    let Some(&d) = depths.get(premise) else {
                        complete = false;
                        break;
                    };
                    if d > highest {
                        highest = d;
                    }
                }
                if !complete {
                    continue;
                }
                depths.insert(link.id.clone(), (highest + conclusion_depth) / 2.0);
                anchored.insert(link.id.clone());
            }
        }
        let orphan: Vec<bool> = nodes
            .iter()
            .map(|n| {
                !connected.contains(&n.id)
                    && !(n.id.starts_with(IMP_ID_PREFIX) && anchored.contains(&n.id))
            })
            .collect();
        let values: Vec<f64> = nodes
            .iter()
            .map(|n| depths.get(&n.id).copied().unwrap_or(0.0))
            .collect();
        Some(DepthState {
            mode: depth_mode,
            values,
            orphan,
            strength: da.strength,
            spacing: da.spacing,
            center_x: da.center.map(|c| c.x).unwrap_or(0.0),
            center_y: da.center.map(|c| c.y).unwrap_or(0.0),
            base_radius: da.base_radius.unwrap_or(0.0),
            enabled: da.strength > 0.0,
        })
    } else {
        None
    };

    // ClusterPull membership resolved once (layout.ts:402-406): last
    // cluster claiming an id wins; unclustered nodes are -1.
    let cluster_pull = match &options.cluster_pull {
        Some(cp) if cp.strength > 0.0 && !cp.clusters.is_empty() => {
            let mut cluster_idx: HashMap<String, usize> = HashMap::new();
            for (ci, c) in cp.clusters.iter().enumerate() {
                for id in &c.members {
                    cluster_idx.insert(id.clone(), ci);
                }
            }
            let node_cluster: Vec<i64> = nodes
                .iter()
                .map(|n| cluster_idx.get(&n.id).map(|&ci| ci as i64).unwrap_or(-1))
                .collect();
            Some(ClusterPullState {
                node_cluster,
                k: cp.clusters.len(),
                strength: cp.strength,
            })
        }
        _ => None,
    };

    let alpha_decay = options.alpha_decay.unwrap_or(DEFAULT_ALPHA_DECAY);
    // Computed once: the retention the integrator multiplies by.
    let velocity_retention = 1.0 - options.velocity_decay.unwrap_or(DEFAULT_VELOCITY_DECAY);

    Ok(GraphSimulation {
        nodes,
        links,
        charge_strengths,
        gravity: options.gravity,
        cluster_pull,
        depth: depth_state,
        alpha: 1.0,
        alpha_decay,
        velocity_retention,
        rng: Lcg::new(),
    })
}

// ─── the incremental settle (layout.ts:542-720) ──────────────────────────────

/// One incremental settle, off-mode: warm-start from `previous` (the
/// positions ledger; empty = seeded-scatter bootstrap), seed new nodes
/// near positioned neighbors / on the rim / scattered, run
/// [`SETTLE_TICKS`] ticks of the one force set with a per-tick anchor
/// re-blend (position space, alpha-independent — velocity untouched),
/// and return positions for every node in `node_ids` order. TS:
/// `incrementalLayout` (`layout.ts:542-720`) with no depth anchor (the
/// server settle's shape — `layout-settle.ts` passes none);
/// `anchors` insertion order is nodes order, with rim-seeded orphans
/// appended during seeding exactly as the TS `Map` does. Behavior is
/// bit-identical to S2. For depth modes use [`run_layout_simulation`].
///
/// # Errors
/// [`LayoutError::NodeNotFound`] when an edge endpoint is not in
/// `node_ids` (delegated Q4; TS/d3 throws `node not found: <id>`).
pub fn incremental_layout(
    node_ids: &[String],
    edges: &[GraphEdge],
    previous: &HashMap<String, Position>,
    clusters: &[BirthSessionCluster],
) -> Result<Vec<(String, Position)>, LayoutError> {
    settle_seeded_layout(
        node_ids,
        edges,
        previous,
        SETTLE_TICKS,
        ANCHOR_RETENTION,
        &|cx, cy, has_core| SimOptions {
            gravity: Some(Gravity {
                x: cx,
                y: cy,
                strength: if has_core {
                    INCREMENTAL_GRAVITY
                } else {
                    BOOTSTRAP_GRAVITY
                },
            }),
            cluster_pull: (!clusters.is_empty()).then(|| ClusterPullOptions {
                clusters: clusters.to_vec(),
                strength: CLUSTER_PULL_STRENGTH,
            }),
            ..SimOptions::default()
        },
    )
}

/// One seeded settle run with caller-supplied simulation options —
/// the depth-capable sibling of [`incremental_layout`] (TS:
/// `incrementalLayout` (`layout.ts:542-720`) with `SimOptions` passed
/// through to its internal `createGraphSimulation`). Seeding (anchors,
/// neighbor/rim/bootstrap seeds) and the per-tick anchor re-blend are
/// those of `incremental_layout`; the re-blend is projected by the
/// depth mode — x only in `vertical`, angle only in `radial`
/// (`layout.ts:693-712`) — because the depth force owns the constrained
/// dimension. Two `incrementalLayout` defaults are filled in here, and
/// only here (a live caller ticking [`create_graph_simulation`]
/// directly sees neither): an absent `gravity` becomes the anchored
/// core's centroid gravity ([`INCREMENTAL_GRAVITY`] with a core,
/// [`BOOTSTRAP_GRAVITY`] without — `layout.ts:660-664`), and a non-off
/// depth anchor with no `center` takes that same centroid as its
/// baseline/ring centre (`layout.ts:668-671`). A supplied `gravity` or
/// `center` is used verbatim. `ticks` defaults to [`SETTLE_TICKS`] and
/// the re-blend retention to [`ANCHOR_RETENTION`].
///
/// # Errors
/// [`LayoutError::NodeNotFound`] when an edge endpoint is not in
/// `node_ids` (delegated Q4; TS/d3 throws `node not found: <id>`).
pub fn run_layout_simulation(
    node_ids: &[String],
    edges: &[GraphEdge],
    previous: &HashMap<String, Position>,
    options: SimOptions,
) -> Result<Vec<(String, Position)>, LayoutError> {
    let ticks = options.ticks.unwrap_or(SETTLE_TICKS);
    let retention = options.anchor_retention.unwrap_or(ANCHOR_RETENTION);
    settle_seeded_layout(
        node_ids,
        edges,
        previous,
        ticks,
        retention,
        &move |cx, cy, has_core| {
            let mut resolved = options.clone();
            if resolved.gravity.is_none() {
                resolved.gravity = Some(Gravity {
                    x: cx,
                    y: cy,
                    strength: if has_core {
                        INCREMENTAL_GRAVITY
                    } else {
                        BOOTSTRAP_GRAVITY
                    },
                });
            }
            if let Some(da) = &mut resolved.depth_anchor {
                if da.mode != DepthAnchorMode::Off && da.center.is_none() {
                    da.center = Some(Position { x: cx, y: cy });
                }
            }
            resolved
        },
    )
}

/// The shared seeded-settle engine behind [`incremental_layout`] and
/// [`run_layout_simulation`]: S2's seeding verbatim, then `ticks` ticks
/// of the simulation built from `options_for(cx, cy, has_core)` (the
/// anchored core's centroid + presence, known only after seeding) with
/// a per-tick anchor re-blend at `retention`. The re-blend projection
/// (`layout.ts:687-714`) keys off the RESOLVED options' depth mode and
/// centre — which is the caller's anchor centre, or the centroid
/// `run_layout_simulation` filled in; off-mode keeps S2's exact 2D
/// expressions.
fn settle_seeded_layout(
    node_ids: &[String],
    edges: &[GraphEdge],
    previous: &HashMap<String, Position>,
    ticks: usize,
    retention: f64,
    options_for: &dyn Fn(f64, f64, bool) -> SimOptions,
) -> Result<Vec<(String, Position)>, LayoutError> {
    // Anchors: the warm-start set, in `nodes` insertion order. Rim
    // seeds append during seeding below (Map.set semantics: a re-set
    // keeps its first insertion slot but replaces the value).
    let mut anchor_order: Vec<String> = Vec::new();
    let mut anchors: HashMap<String, Position> = HashMap::new();
    let set_anchor =
        |id: &str, pos: Position, order: &mut Vec<String>, map: &mut HashMap<String, Position>| {
            if !map.contains_key(id) {
                order.push(id.to_string());
            }
            map.insert(id.to_string(), pos);
        };
    for id in node_ids {
        if let Some(prev) = previous.get(id) {
            set_anchor(id, *prev, &mut anchor_order, &mut anchors);
        }
    }

    // The anchored core's bounding box + centroid, for rim seeds
    // (anchors.values() order = insertion order).
    let (mut min_x, mut max_x, mut min_y, mut max_y) = (
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
    );
    let (mut cx, mut cy) = (0.0f64, 0.0f64);
    for id in &anchor_order {
        let a = anchors[id];
        min_x = min_x.min(a.x);
        max_x = max_x.max(a.x);
        min_y = min_y.min(a.y);
        max_y = max_y.max(a.y);
        cx += a.x;
        cy += a.y;
    }
    let has_core = !anchor_order.is_empty();
    if has_core {
        let n = anchor_order.len() as f64;
        cx /= n;
        cy /= n;
    }
    let core_radius = if has_core {
        (max_x - min_x).max(max_y - min_y) / 2.0
    } else {
        1.0
    };

    // Adjacency for neighbor seeding (undirected; self-loops skipped;
    // endpoints are NOT validated here — that is the link init's job,
    // and a node linked only to a dangling id still counts connected
    // for the rim radius, exactly as TS).
    let mut adjacency: HashMap<String, Vec<String>> = HashMap::new();
    let link_to = |a: &str, b: &str, adjacency: &mut HashMap<String, Vec<String>>| {
        if a == b {
            return;
        }
        adjacency
            .entry(a.to_string())
            .or_default()
            .push(b.to_string());
    };
    for e in edges {
        link_to(&e.from, &e.to, &mut adjacency);
        link_to(&e.to, &e.from, &mut adjacency);
    }

    // The rim radius derives from the CONNECTED core's mean radius.
    let mut rim_radius = 0.0f64;
    let mut connected_anchored = 0usize;
    for id in &anchor_order {
        if adjacency.get(id).map(|v| v.len()).unwrap_or(0) == 0 {
            continue;
        }
        connected_anchored += 1;
        let a = anchors[id];
        rim_radius += (a.x - cx).hypot(a.y - cy);
    }
    if connected_anchored > 0 {
        rim_radius = (rim_radius / connected_anchored as f64) * 1.7;
    } else if has_core {
        rim_radius = core_radius * 1.15;
    }
    rim_radius += 4.0;

    // Seed every node. `seededRandom(id)` is created for every node
    // regardless of branch (TS-faithful; consumption: anchored 0,
    // neighbor-seeded 2, rim 2, bootstrap 2).
    let mut sim_nodes: Vec<SimNode> = Vec::with_capacity(node_ids.len());
    for id in node_ids {
        let mut rand = seeded_random(id);
        let anchor = anchors.get(id).copied();
        let (mut x, y);
        if let Some(a) = anchor {
            x = a.x;
            y = a.y;
        } else {
            let mut sx = 0.0f64;
            let mut sy = 0.0f64;
            let mut found = 0usize;
            if let Some(nbrs) = adjacency.get(id) {
                for nbr in nbrs {
                    if let Some(na) = anchors.get(nbr) {
                        sx += na.x;
                        sy += na.y;
                        found += 1;
                    }
                }
            }
            if found > 0 {
                let f = found as f64;
                x = sx / f + (rand() - 0.5) * 8.0;
                y = sy / f + (rand() - 0.5) * 8.0;
            } else if has_core {
                let angle = rand() * std::f64::consts::PI * 2.0;
                let radius = rim_radius + rand() * 8.0;
                x = cx + angle.cos() * radius;
                y = cy + angle.sin() * radius;
                // The rim seed IS the orphan's intended rest spot:
                // anchor it there (pre-nudge value, as TS).
                set_anchor(id, Position { x, y }, &mut anchor_order, &mut anchors);
            } else {
                x = (rand() - 0.5) * 100.0;
                y = (rand() - 0.5) * 100.0;
            }
        }
        if x == 0.0 && y == 0.0 {
            x = 0.5;
        }
        sim_nodes.push(SimNode::new(id, x, y));
    }

    // Last sim node per id (d3 settles duplicates onto the last ref).
    let mut by_id: HashMap<String, usize> = HashMap::new();
    for (i, n) in sim_nodes.iter().enumerate() {
        by_id.insert(n.id.clone(), i);
    }

    let options = options_for(cx, cy, has_core);
    // The re-blend's depth projection keys off the resolved options:
    // mode + centre (`layout.ts:675-676` — centre defaulting to the
    // anchored centroid when the anchor carries none). Off-mode never
    // reads the centre.
    let d_mode = options
        .depth_anchor
        .as_ref()
        .map(|da| da.mode)
        .unwrap_or(DepthAnchorMode::Off);
    let d_center = options
        .depth_anchor
        .as_ref()
        .and_then(|da| da.center)
        .unwrap_or(Position { x: cx, y: cy });
    let mut sim = create_graph_simulation(sim_nodes, edges, options)?;

    for _ in 0..ticks {
        sim.tick();
        // Anchor re-blend (position space, alpha-independent — velocity
        // untouched), after each tick, in anchors insertion order.
        // DEPTH-MODE PROJECTION (layout.ts:687-714): vertical keeps the
        // node's x memory only; radial keeps its angle memory only
        // (radius is the depth force's); off-mode is the full 2D blend.
        if has_core && retention < 1.0 {
            for id in &anchor_order {
                let Some(&idx) = by_id.get(id) else { continue };
                let a = anchors[id];
                let n = &mut sim.nodes[idx];
                if n.fx.is_some() || n.fy.is_some() {
                    continue;
                }
                let x = n.x;
                let y = n.y;
                if d_mode == DepthAnchorMode::Vertical {
                    n.x = a.x + (x - a.x) * retention;
                } else if d_mode == DepthAnchorMode::Radial {
                    let rx = x - d_center.x;
                    let ry = y - d_center.y;
                    let r = rx.hypot(ry);
                    let ax = a.x - d_center.x;
                    let ay = a.y - d_center.y;
                    let ar = ax.hypot(ay);
                    if r > 1e-9 && ar > 1e-9 {
                        let theta = ry.atan2(rx);
                        let theta_a = ay.atan2(ax);
                        let blended = theta_a
                            + (theta - theta_a).sin().atan2((theta - theta_a).cos()) * retention;
                        n.x = d_center.x + r * blended.cos();
                        n.y = d_center.y + r * blended.sin();
                    }
                } else {
                    n.x = a.x + (x - a.x) * retention;
                    n.y = a.y + (y - a.y) * retention;
                }
            }
        }
    }

    // Output in nodes order (Map semantics on duplicate ids: first
    // insertion slot, last value).
    let mut out: Vec<(String, Position)> = Vec::new();
    let mut out_index: HashMap<String, usize> = HashMap::new();
    for n in &sim.nodes {
        let pos = Position { x: n.x, y: n.y };
        match out_index.get(&n.id) {
            Some(&i) => out[i].1 = pos,
            None => {
                out_index.insert(n.id.clone(), out.len());
                out.push((n.id.clone(), pos));
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::Map;

    use super::*;
    use crate::graph::{derive_view, get_graph, GraphChain, GraphNode};
    use crate::session_clusters::{attach_imp_to_communities, birth_session_partition};

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn edge(from: &str, to: &str) -> GraphEdge {
        GraphEdge {
            from: from.to_string(),
            to: to.to_string(),
        }
    }

    fn as_map(pairs: &[(String, Position)]) -> HashMap<String, Position> {
        pairs.iter().cloned().collect()
    }

    fn get<'a>(pairs: &'a [(String, Position)], id: &str) -> &'a Position {
        pairs
            .iter()
            .find(|(k, _)| k == id)
            .map(|(_, p)| p)
            .unwrap_or_else(|| panic!("position for {id}"))
    }

    fn pos(x: f64, y: f64) -> Position {
        Position { x, y }
    }

    fn sim_node<'a>(sim: &'a GraphSimulation, id: &str) -> &'a SimNode {
        sim.nodes
            .iter()
            .find(|n| n.id == id)
            .unwrap_or_else(|| panic!("sim node {id}"))
    }

    fn depth_anchor(mode: DepthAnchorMode, strength: f64, spacing: f64) -> DepthAnchor {
        DepthAnchor {
            mode,
            strength,
            spacing,
            center: None,
            base_radius: None,
        }
    }

    // parity: learnharness/tests/layout.test.ts:31-41 — spec 04
    #[test]
    fn bootstrap_is_deterministic_from_an_empty_ledger() {
        let nodes = ids(&["a", "b", "c", "d"]);
        let edges = vec![edge("a", "b"), edge("b", "c"), edge("c", "d")];
        let empty: HashMap<String, Position> = HashMap::new();
        let first = incremental_layout(&nodes, &edges, &empty, &[]).expect("bootstrap settles");
        let second = incremental_layout(&nodes, &edges, &empty, &[]).expect("bootstrap settles");
        assert_eq!(first.len(), 4);
        for (id, p) in &first {
            assert!(p.x.is_finite() && p.y.is_finite(), "finite coords for {id}");
            let q = get(&second, id);
            assert_eq!(
                (p.x.to_bits(), p.y.to_bits()),
                (q.x.to_bits(), q.y.to_bits()),
                "deterministic (bit-identical) position for {id}"
            );
        }
    }

    // parity: learnharness/tests/layout.test.ts:43-56 — spec 04
    #[test]
    fn rest_state_is_stable_under_resettle() {
        let nodes = ids(&["a", "b", "c", "d", "e"]);
        let edges = vec![
            edge("a", "b"),
            edge("b", "c"),
            edge("c", "d"),
            edge("d", "e"),
            edge("a", "e"),
        ];
        let empty: HashMap<String, Position> = HashMap::new();
        let rest = incremental_layout(&nodes, &edges, &empty, &[]).expect("bootstrap settles");
        let span = rest
            .iter()
            .map(|(_, p)| p.x)
            .fold(f64::NEG_INFINITY, f64::max)
            - rest.iter().map(|(_, p)| p.x).fold(f64::INFINITY, f64::min);
        let again =
            incremental_layout(&nodes, &edges, &as_map(&rest), &[]).expect("re-settle runs");
        let mut max_shift = 0.0f64;
        for (id, p) in &rest {
            let q = get(&again, id);
            max_shift = max_shift.max((p.x - q.x).hypot(p.y - q.y));
        }
        assert!(
            max_shift < span * 0.1,
            "re-settle drift {max_shift} should be < 10% of span {span}"
        );
    }

    // parity: learnharness/tests/layout.test.ts:58-83 — spec 04
    #[test]
    fn anchored_node_stays_near_anchor_while_new_neighbor_joins() {
        let core = ids(&["a", "b", "c"]);
        let core_edges = vec![edge("a", "b"), edge("b", "c")];
        let empty: HashMap<String, Position> = HashMap::new();
        let previous = incremental_layout(&core, &core_edges, &empty, &[]).expect("core settles");
        let anchor = *get(&previous, "b");
        let core_span_before = previous
            .iter()
            .map(|(_, p)| p.x)
            .fold(f64::NEG_INFINITY, f64::max)
            - previous
                .iter()
                .map(|(_, p)| p.x)
                .fold(f64::INFINITY, f64::min);
        let mut nodes = core.clone();
        nodes.extend(ids(&["d", "e"]));
        let mut edges = core_edges.clone();
        edges.push(edge("b", "d"));
        edges.push(edge("d", "e"));
        let next =
            incremental_layout(&nodes, &edges, &as_map(&previous), &[]).expect("evolve settles");
        let b = get(&next, "b");
        assert!(
            (b.x - anchor.x).hypot(b.y - anchor.y) < core_span_before,
            "anchored node b stays near its previous position"
        );
        let centroid = {
            let members: Vec<&Position> = ["b", "d", "e"].iter().map(|id| get(&next, id)).collect();
            let n = members.len() as f64;
            pos(
                members.iter().map(|p| p.x).sum::<f64>() / n,
                members.iter().map(|p| p.y).sum::<f64>() / n,
            )
        };
        let d = get(&next, "d");
        assert!(
            (d.x - centroid.x).hypot(d.y - centroid.y) < core_span_before * 2.0,
            "new neighbor d landed near the cluster it arrived with"
        );
    }

    // parity: learnharness/tests/layout.test.ts:85-103 — spec 04
    #[test]
    fn orphan_ends_up_outside_the_anchored_core() {
        let core = ids(&["a", "b", "c", "d", "e"]);
        let core_edges = vec![
            edge("a", "b"),
            edge("b", "c"),
            edge("c", "d"),
            edge("d", "e"),
            edge("a", "e"),
            edge("b", "d"),
        ];
        let empty: HashMap<String, Position> = HashMap::new();
        let previous = incremental_layout(&core, &core_edges, &empty, &[]).expect("core settles");
        let mut nodes = core.clone();
        nodes.push("orphan".to_string());
        let next =
            incremental_layout(&nodes, &core_edges, &as_map(&previous), &[]).expect("rim settles");
        let n = core.len() as f64;
        let c = pos(
            core.iter().map(|id| get(&previous, id).x).sum::<f64>() / n,
            core.iter().map(|id| get(&previous, id).y).sum::<f64>() / n,
        );
        let core_max = next
            .iter()
            .filter(|(id, _)| id != "orphan")
            .map(|(_, p)| (p.x - c.x).hypot(p.y - c.y))
            .fold(0.0f64, f64::max);
        let orphan = get(&next, "orphan");
        let orphan_r = (orphan.x - c.x).hypot(orphan.y - c.y);
        assert!(
            orphan_r > core_max,
            "orphan at r={orphan_r} should sit outside core max r={core_max}"
        );
    }

    // parity: learnharness/tests/layout.test.ts:134-158 (imp half-distance)
    // — spec 04. Springs only (charge 0, gravity 0): the rest length IS
    // the equilibrium.
    #[test]
    fn imp_links_settle_at_half_rest_length() {
        fn settle(from: &str, to: &str, link_distance: f64) -> f64 {
            let nodes = vec![SimNode::new(from, 0.0, 0.0), SimNode::new(to, 500.0, 0.0)];
            let mut options = SimOptions::default();
            options.link_distance = Some(link_distance);
            options.charge_strength = Some(0.0);
            options.gravity = Some(Gravity {
                x: 0.0,
                y: 0.0,
                strength: 0.0,
            });
            let mut sim =
                create_graph_simulation(nodes, &[edge(from, to)], options).expect("sim builds");
            sim.tick_n(300);
            (sim.nodes[1].x - sim.nodes[0].x).abs()
        }
        assert!(
            (settle("a", "b", 100.0) - 100.0).abs() < 2.0,
            "plain link ≈ 100"
        );
        assert!(
            (settle("a", "arg_x", 100.0) - 50.0).abs() < 2.0,
            "into-imp link ≈ 50"
        );
        assert!(
            (settle("arg_x", "b", 100.0) - 50.0).abs() < 2.0,
            "out-of-imp link ≈ 50"
        );
    }

    // parity: learnharness/tests/layout.test.ts:160-199 (clusterPull
    // compaction) — spec 04
    #[test]
    fn cluster_pull_compacts_each_cluster_toward_its_centroid() {
        let mk = |p: &str, base_x: f64| -> Vec<SimNode> {
            (0..8)
                .map(|i| {
                    SimNode::new(
                        &format!("{p}{i}"),
                        base_x + (i as f64) * 40.0,
                        (i as f64) * 15.0,
                    )
                })
                .collect()
        };
        let a = mk("a", -400.0);
        let b = mk("b", 400.0);
        let mut nodes: Vec<SimNode> = Vec::new();
        nodes.extend(a.iter().cloned());
        nodes.extend(b.iter().cloned());
        let mut edges: Vec<GraphEdge> = Vec::new();
        for group in [&a, &b] {
            for w in group.windows(2) {
                edges.push(edge(&w[0].id, &w[1].id));
            }
        }
        let clusters = vec![
            BirthSessionCluster {
                id: Some("ca".to_string()),
                members: a.iter().map(|n| n.id.clone()).collect(),
            },
            BirthSessionCluster {
                id: Some("cb".to_string()),
                members: b.iter().map(|n| n.id.clone()).collect(),
            },
        ];

        fn spread_of(nodes: &[SimNode]) -> f64 {
            let mut total = 0.0;
            for prefix in ['a', 'b'] {
                let group: Vec<&SimNode> =
                    nodes.iter().filter(|n| n.id.starts_with(prefix)).collect();
                let n = group.len() as f64;
                let cx = group.iter().map(|p| p.x).sum::<f64>() / n;
                let cy = group.iter().map(|p| p.y).sum::<f64>() / n;
                total += group
                    .iter()
                    .map(|p| (p.x - cx).hypot(p.y - cy))
                    .sum::<f64>()
                    / n;
            }
            total
        }

        let run = |strength: f64| -> f64 {
            let mut options = SimOptions::default();
            options.cluster_pull = Some(ClusterPullOptions {
                clusters: clusters.clone(),
                strength,
            });
            let mut sim =
                create_graph_simulation(nodes.clone(), &edges, options).expect("sim builds");
            sim.tick_n(150);
            spread_of(&sim.nodes)
        };
        let pulled = run(CLUSTER_PULL_STRENGTH);
        let unpulled = run(0.0);
        assert!(
            pulled < unpulled * 0.8,
            "pulled spread {pulled} should be well under {unpulled}"
        );
        assert!(pulled > 0.0, "spread is finite/positive");
    }

    // parity: learnharness/src/core/layout.ts:542-557 — spec 04
    // (delegated Q4: dangling endpoint is a typed error, first missing
    // endpoint in edge order, source before target)
    #[test]
    fn dangling_edge_is_a_typed_node_not_found() {
        let empty: HashMap<String, Position> = HashMap::new();
        let err = incremental_layout(&ids(&["a"]), &[edge("a", "ghost")], &empty, &[])
            .expect_err("dangling target must fail");
        assert_eq!(err, LayoutError::NodeNotFound("ghost".to_string()));
        let err = incremental_layout(&ids(&["a"]), &[edge("ghost", "a")], &empty, &[])
            .expect_err("dangling source must fail");
        assert_eq!(err, LayoutError::NodeNotFound("ghost".to_string()));
        assert_eq!(err.to_string(), "node not found: ghost");
    }

    // parity: learnharness/src/core/layout.ts:468-509 — depth modes
    // build a real row/ring force (S3; S2 refused them).
    #[test]
    fn non_off_depth_modes_build() {
        for mode in [DepthAnchorMode::Vertical, DepthAnchorMode::Radial] {
            let mut options = SimOptions::default();
            options.depth_anchor = Some(DepthAnchor {
                mode,
                strength: 1.0,
                spacing: 60.0,
                center: None,
                base_radius: None,
            });
            let sim = create_graph_simulation(vec![SimNode::new("a", 0.0, 0.0)], &[], options)
                .expect("depth mode builds");
            assert_eq!(sim.nodes.len(), 1);
        }
    }

    // ─── depth modes (S3) ────────────────────────────────────────────────
    //
    // parity: learnharness/tests/layout.test.ts:202-490 — spec 04

    // parity: layout.test.ts:349-365 (chain/diamond/orphan), :203-211
    // (a multi-premise conclusion is premises'+1 over logical edges)
    #[test]
    fn inference_depths_chain_diamond_orphan_and_logical_hop() {
        let ns = ids(&["a", "b", "c", "d", "loner"]);
        let edges = vec![
            edge("a", "b"),
            edge("b", "c"),
            edge("a", "d"),
            edge("b", "d"),
            edge("c", "d"),
        ];
        let d = inference_depths(&ns, &edges);
        assert_eq!(d["a"], 0);
        assert_eq!(d["b"], 1);
        assert_eq!(d["c"], 2);
        assert_eq!(d["d"], 3, "longest path, not shortest");
        assert_eq!(d["loner"], 0, "orphans are depth 0");

        // One inference hop from BOTH premises — the imp point is not
        // a hop (logical edges contract it away).
        let props = ids(&["a", "b", "c"]);
        let logical = vec![edge("a", "c"), edge("b", "c")];
        let d = inference_depths(&props, &logical);
        assert_eq!(d["c"], 1);

        // Dangling endpoints and self-loops contribute no structure.
        let mut with_dangling = logical.clone();
        with_dangling.push(edge("a", "ghost"));
        with_dangling.push(edge("a", "a"));
        let d2 = inference_depths(&props, &with_dangling);
        assert_eq!(d2, d);
    }

    // parity: layout.test.ts:367-383 (cycles share a depth) + self-loop
    #[test]
    fn inference_depths_cycles_share_depth_and_self_loops_are_ignored() {
        // x <-> y (a cycle), fed by s; z follows x.
        let ns = ids(&["s", "x", "y", "z"]);
        let edges = vec![
            edge("s", "x"),
            edge("x", "y"),
            edge("y", "x"),
            edge("x", "z"),
        ];
        let d = inference_depths(&ns, &edges);
        assert_eq!(d["s"], 0);
        assert_eq!(d["x"], d["y"], "cycle members share a depth");
        assert_eq!(d["x"], 1);
        assert_eq!(d["z"], 2);
        // Deterministic across calls.
        assert_eq!(inference_depths(&ns, &edges), d);

        // A bare self-loop is not a structure: a stays a base.
        let ns = ids(&["a", "b"]);
        let d = inference_depths(&ns, &[edge("a", "a"), edge("a", "b")]);
        assert_eq!(d["a"], 0, "self-loop ignored");
        assert_eq!(d["b"], 1);
    }

    // parity: layout.test.ts:389-404 (vertical: premise below conclusion)
    #[test]
    fn vertical_premise_lands_below_its_conclusion() {
        let nodes = vec![
            SimNode::new("base", 0.0, 0.0),
            SimNode::new("derived", 0.0, 0.0),
        ];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Vertical,
            strength: 1.2,
            spacing: 100.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: None,
        });
        let mut sim = create_graph_simulation(nodes, &[edge("base", "derived")], options)
            .expect("sim builds");
        sim.tick_n(300);
        let base_y = sim_node(&sim, "base").y;
        let derived_y = sim_node(&sim, "derived").y;
        assert!(
            base_y > derived_y,
            "base ({base_y}) should sit BELOW derived ({derived_y})"
        );
        assert!(
            base_y - derived_y > 60.0,
            "level separation should be substantial (got {})",
            base_y - derived_y
        );
    }

    // parity: layout.test.ts:406-422 (radial: depth becomes radius)
    #[test]
    fn radial_depth_becomes_radius() {
        let nodes = vec![
            SimNode::new("base", 0.0, 0.0),
            SimNode::new("mid", 0.0, 0.0),
            SimNode::new("top", 0.0, 0.0),
        ];
        let edges = vec![edge("base", "mid"), edge("mid", "top")];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Radial,
            strength: 1.2,
            spacing: 80.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: Some(100.0),
        });
        let mut sim = create_graph_simulation(nodes, &edges, options).expect("sim builds");
        sim.tick_n(300);
        let r = |id: &str| {
            let n = sim_node(&sim, id);
            n.x.hypot(n.y)
        };
        assert!(
            r("base") < r("mid"),
            "base ring ({}) inside mid ({})",
            r("base"),
            r("mid")
        );
        assert!(
            r("mid") < r("top"),
            "mid ring ({}) inside top ({})",
            r("mid"),
            r("top")
        );
    }

    // parity: layout.test.ts:446-470 (orphan y free, pole horizontal)
    #[test]
    fn vertical_orphan_y_is_free_and_the_pole_is_horizontal() {
        let nodes = vec![
            SimNode::new("base", 0.0, 0.0),
            SimNode::new("derived", 10.0, 0.0),
            SimNode::new("loner", 400.0, -80.0),
        ];
        let mut options = SimOptions::default();
        options.gravity = Some(Gravity {
            x: 0.0,
            y: 500.0,
            strength: 0.1,
        });
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Vertical,
            strength: 1.5,
            spacing: 120.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: None,
        });
        options.charge_strength = Some(0.0);
        let mut sim = create_graph_simulation(nodes, &[edge("base", "derived")], options)
            .expect("sim builds");
        sim.tick_n(400);
        assert!(
            sim_node(&sim, "base").y.abs() < 40.0,
            "structured base sits on the baseline"
        );
        assert!(
            sim_node(&sim, "derived").y < -60.0,
            "derived rises a level (got {})",
            sim_node(&sim, "derived").y
        );
        let loner = sim_node(&sim, "loner");
        assert!(
            (loner.y - (-80.0)).abs() < 5.0,
            "the orphan's y is untouched (y={})",
            loner.y
        );
        assert!(
            loner.x.abs() < 60.0,
            "the orphan still converges on the pole horizontally (x={})",
            loner.x
        );
    }

    // parity: layout.test.ts:472-489 (radial orphan gathers at center)
    #[test]
    fn radial_orphan_gathers_at_center_not_on_the_base_ring() {
        let nodes = vec![
            SimNode::new("base", 0.0, 0.0),
            SimNode::new("mid", 10.0, 0.0),
            SimNode::new("loner", 300.0, 300.0),
        ];
        let mut options = SimOptions::default();
        options.gravity = Some(Gravity {
            x: 0.0,
            y: 0.0,
            strength: 0.1,
        });
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Radial,
            strength: 1.5,
            spacing: 80.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: Some(150.0),
        });
        let mut sim =
            create_graph_simulation(nodes, &[edge("base", "mid")], options).expect("sim builds");
        sim.tick_n(400);
        let r = |id: &str| {
            let n = sim_node(&sim, id);
            n.x.hypot(n.y)
        };
        assert!(
            (r("base") - 150.0).abs() < 40.0,
            "base sits on the base ring (r={})",
            r("base")
        );
        assert!(
            r("loner") < 60.0,
            "the orphan follows gravity to the center, not the ring (r={})",
            r("loner")
        );
    }

    // parity: layout.test.ts:247-282 (imp midpoint anchor) — with the
    // shared scenario of :317-343 (no impLinks → legacy exemption).
    fn imp_scenario(with_links: bool) -> GraphSimulation {
        let nodes = vec![
            SimNode::new("a", 0.0, 0.0),
            SimNode::new("b", 40.0, 0.0),
            SimNode::new("c", 0.0, -480.0),
            SimNode::new("arg_x", 20.0, -100.0),
        ];
        // Drawn edges: the imp fan (springs ride these).
        let edges = vec![edge("a", "arg_x"), edge("b", "arg_x"), edge("arg_x", "c")];
        let mut options = SimOptions::default();
        // The logical edges: what depth consumes.
        options.logical_edges = Some(vec![edge("a", "c"), edge("b", "c")]);
        if with_links {
            // Premises a,b (row 0), conclusion c (row 1) → anchor 0.5.
            options.imp_links = Some(vec![ImpLink {
                id: "arg_x".to_string(),
                premises: ids(&["a", "b"]),
                conclusion: "c".to_string(),
            }]);
        }
        options.depth_anchor = Some(depth_anchor(DepthAnchorMode::Vertical, 1.0, 500.0));
        options.gravity = Some(Gravity {
            x: 0.0,
            y: 0.0,
            strength: 0.1,
        });
        options.charge_strength = Some(0.0);
        options.link_strength = Some(0.05);
        let mut sim = create_graph_simulation(nodes, &edges, options).expect("sim builds");
        sim.tick_n(400);
        sim
    }

    #[test]
    fn imp_midpoint_anchor_pins_the_junction_halfway() {
        let sim = imp_scenario(true);
        assert!(
            sim_node(&sim, "a").y.abs() < 50.0,
            "a on row 0 (got {})",
            sim_node(&sim, "a").y
        );
        assert!(
            sim_node(&sim, "b").y.abs() < 50.0,
            "b on row 0 (got {})",
            sim_node(&sim, "b").y
        );
        assert!(
            (sim_node(&sim, "c").y + 500.0).abs() < 50.0,
            "c on row 1 (got {})",
            sim_node(&sim, "c").y
        );
        assert!(
            (sim_node(&sim, "arg_x").y + 250.0).abs() < 40.0,
            "arg_x on the half-row (got {})",
            sim_node(&sim, "arg_x").y
        );
    }

    #[test]
    fn imp_without_linkage_keeps_the_legacy_exemption() {
        let sim = imp_scenario(false);
        assert!(
            (sim_node(&sim, "c").y + 500.0).abs() < 50.0,
            "c on row 1 (got {})",
            sim_node(&sim, "c").y
        );
        assert!(
            sim_node(&sim, "arg_x").y.abs() < 250.0,
            "arg_x unanchored (got {})",
            sim_node(&sim, "arg_x").y
        );
    }

    // parity: layout.test.ts:284-315 (mixed-depth premises: the HIGHEST
    // premise row is the premises side of the average)
    #[test]
    fn imp_midpoint_uses_the_highest_premise_row() {
        let nodes = vec![
            SimNode::new("a", 0.0, 0.0),
            SimNode::new("b", 10.0, 0.0),
            SimNode::new("c", 0.0, 0.0),
            SimNode::new("arg_x", 5.0, 0.0),
        ];
        let edges = vec![edge("a", "arg_x"), edge("b", "arg_x"), edge("arg_x", "c")];
        let mut options = SimOptions::default();
        // a→b→c ladder: b at depth 1, c at depth 2; premises a (0) and
        // b (1), conclusion c (2) → (1 + 2) / 2 = 1.5.
        options.logical_edges = Some(vec![edge("a", "b"), edge("a", "c"), edge("b", "c")]);
        options.imp_links = Some(vec![ImpLink {
            id: "arg_x".to_string(),
            premises: ids(&["a", "b"]),
            conclusion: "c".to_string(),
        }]);
        options.depth_anchor = Some(depth_anchor(DepthAnchorMode::Vertical, 1.0, 400.0));
        options.gravity = Some(Gravity {
            x: 0.0,
            y: 0.0,
            strength: 0.1,
        });
        options.charge_strength = Some(0.0);
        options.link_strength = Some(0.05);
        let mut sim = create_graph_simulation(nodes, &edges, options).expect("sim builds");
        sim.tick_n(400);
        assert!(
            sim_node(&sim, "a").y.abs() < 40.0,
            "a on row 0 (got {})",
            sim_node(&sim, "a").y
        );
        assert!(
            (sim_node(&sim, "b").y + 400.0).abs() < 40.0,
            "b on row 1 (got {})",
            sim_node(&sim, "b").y
        );
        assert!(
            (sim_node(&sim, "c").y + 800.0).abs() < 40.0,
            "c on row 2 (got {})",
            sim_node(&sim, "c").y
        );
        assert!(
            (sim_node(&sim, "arg_x").y + 600.0).abs() < 40.0,
            "arg_x on the 1.5 half-row (got {})",
            sim_node(&sim, "arg_x").y
        );
    }

    // parity: layout.test.ts:424-444 (settle with depthAnchor: old nodes
    // keep x memory but snap to their level) — via run_layout_simulation,
    // whose centre/gravity defaults are incrementalLayout's.
    #[test]
    fn settle_with_depth_anchor_snaps_to_level_and_keeps_x_memory() {
        let previous: HashMap<String, Position> = [
            ("old".to_string(), pos(250.0, 300.0)),
            ("peer".to_string(), pos(260.0, 290.0)),
        ]
        .into_iter()
        .collect();
        let edges = vec![edge("old", "child"), edge("peer", "child")];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(depth_anchor(DepthAnchorMode::Vertical, 0.6, 80.0));
        let next =
            run_layout_simulation(&ids(&["old", "peer", "child"]), &edges, &previous, options)
                .expect("depth settle runs");
        let old = get(&next, "old");
        // The baseline defaults to the anchor centroid: (300+290)/2 = 295.
        assert!(
            (old.y - 295.0).abs() < 20.0,
            "old node snaps to the baseline (y={})",
            old.y
        );
        assert!(old.x > 150.0, "x memory preserved (x={})", old.x);
        let child = get(&next, "child");
        assert!(
            child.y < old.y - 40.0,
            "child rises above its premises (child={}, old={})",
            child.y,
            old.y
        );
    }

    // Radial settle re-blend (layout.ts:695-708): the radius is the
    // depth force's, the ANGLE is memory — nodes placed on their rings
    // at distinct angles keep (roughly) those angles while settling.
    #[test]
    fn radial_settle_preserves_angle_memory_and_orders_radii() {
        let previous: HashMap<String, Position> = [
            ("base".to_string(), pos(-100.0, 0.0)),
            ("mid".to_string(), pos(0.0, 180.0)),
            ("top".to_string(), pos(0.0, -260.0)),
        ]
        .into_iter()
        .collect();
        let edges = vec![edge("base", "mid"), edge("mid", "top")];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Radial,
            strength: 2.0,
            spacing: 80.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: Some(100.0),
        });
        let next = run_layout_simulation(&ids(&["base", "mid", "top"]), &edges, &previous, options)
            .expect("radial settle runs");
        let angle_of = |id: &str| {
            let p = get(&next, id);
            p.y.atan2(p.x)
        };
        let anchor_angle = |id: &str| {
            let p = previous[id];
            p.y.atan2(p.x)
        };
        let wrapped = |d: f64| d.sin().atan2(d.cos()).abs();
        for id in ["base", "mid", "top"] {
            let drift = wrapped(angle_of(id) - anchor_angle(id));
            assert!(
                drift < 1.0,
                "{id} keeps its angle memory (drift {drift} rad)"
            );
        }
        let r = |id: &str| {
            let p = get(&next, id);
            p.x.hypot(p.y)
        };
        assert!(r("base") < r("mid"), "base ring inside mid");
        assert!(r("mid") < r("top"), "mid ring inside top");
        assert!(
            (r("base") - 100.0).abs() < 100.0,
            "base near its ring (r={})",
            r("base")
        );
    }

    // ClusterPull projections (layout.ts:439-458) with the depth force
    // itself OFF (strength 0): the projections key off the MODE, not the
    // force. Springs/charge/gravity are zeroed so clusterPull is the
    // only force that could move anything.
    #[test]
    fn cluster_pull_respects_depth_projections() {
        let clusters = vec![BirthSessionCluster {
            id: Some("c".to_string()),
            members: ids(&["a", "b"]),
        }];
        let zeroed = |mode: DepthAnchorMode, spacing: f64, base_radius: Option<f64>| {
            let mut options = SimOptions::default();
            options.charge_strength = Some(0.0);
            options.link_strength = Some(0.0);
            options.cluster_pull = Some(ClusterPullOptions {
                clusters: clusters.clone(),
                strength: CLUSTER_PULL_STRENGTH,
            });
            options.depth_anchor = Some(DepthAnchor {
                mode,
                strength: 0.0,
                spacing,
                center: Some(pos(0.0, 0.0)),
                base_radius,
            });
            options
        };

        // Vertical: structured members pull x-only — a (0,0), b (0,-100)
        // share x=0, so NOTHING moves (the y pull is projected away).
        let nodes = vec![SimNode::new("a", 0.0, 0.0), SimNode::new("b", 0.0, -100.0)];
        let mut sim = create_graph_simulation(
            nodes.clone(),
            &[edge("a", "b")],
            zeroed(DepthAnchorMode::Vertical, 100.0, None),
        )
        .expect("sim builds");
        sim.tick_n(50);
        assert_eq!(
            (sim_node(&sim, "a").x, sim_node(&sim, "a").y),
            (0.0, 0.0),
            "vertical cluster pull leaves y alone"
        );
        assert_eq!(
            (sim_node(&sim, "b").x, sim_node(&sim, "b").y),
            (0.0, -100.0),
            "vertical cluster pull leaves y alone"
        );

        // Radial: the pull between (100,0) and (200,0) is purely radial
        // about the centre, so its tangential component is exactly 0 —
        // NOTHING moves.
        let nodes = vec![SimNode::new("a", 100.0, 0.0), SimNode::new("b", 200.0, 0.0)];
        let mut sim = create_graph_simulation(
            nodes.clone(),
            &[edge("a", "b")],
            zeroed(DepthAnchorMode::Radial, 100.0, Some(100.0)),
        )
        .expect("sim builds");
        sim.tick_n(50);
        assert_eq!(
            (sim_node(&sim, "a").x, sim_node(&sim, "a").y),
            (100.0, 0.0),
            "radial cluster pull is tangential only"
        );
        assert_eq!(
            (sim_node(&sim, "b").x, sim_node(&sim, "b").y),
            (200.0, 0.0),
            "radial cluster pull is tangential only"
        );

        // Control: off-mode, the same pull DOES move them together.
        let mut off = zeroed(DepthAnchorMode::Radial, 100.0, Some(100.0));
        off.depth_anchor = None;
        let nodes = vec![SimNode::new("a", 100.0, 0.0), SimNode::new("b", 200.0, 0.0)];
        let mut sim = create_graph_simulation(nodes, &[edge("a", "b")], off).expect("sim builds");
        sim.tick_n(50);
        assert!(
            sim_node(&sim, "a").x > 100.0 && sim_node(&sim, "b").x < 200.0,
            "off-mode cluster pull compacts (a.x={}, b.x={})",
            sim_node(&sim, "a").x,
            sim_node(&sim, "b").x
        );
    }

    // ─── differential vectors vs the TS oracle ───────────────────────────
    //
    // Generated 2026-12-09 by running the REAL learnharness/src/core/
    // layout.ts (copied verbatim to a scratch dir, d3-force@3.0.0 from
    // npm, Node type-stripping; seededRandom extracted verbatim) on the
    // scenarios below and printing full-precision positions. Tolerance
    // is Tier-2 (1e-6): off-mode/warm paths are bit-identical in S2;
    // the radial paths additionally exercise hypot/atan2/sin/cos, where
    // libm vs V8 can differ by ~1 ulp (module docs). Each test prints
    // its measured max coordinate delta.

    fn assert_matches_ts(
        actual: &[(String, Position)],
        expected: &[(&str, f64, f64)],
        label: &str,
    ) {
        let mut max_delta = 0.0f64;
        for (id, ex, ey) in expected {
            let p = get(actual, id);
            max_delta = max_delta.max((p.x - ex).abs()).max((p.y - ey).abs());
            assert!(
                (p.x - ex).abs() < 1e-6 && (p.y - ey).abs() < 1e-6,
                "{label} {id}: got ({}, {}), TS ({}, {})",
                p.x,
                p.y,
                ex,
                ey
            );
        }
        eprintln!("{label}: max coordinate delta vs TS = {max_delta:e}");
    }

    // parity: layout.ts incrementalLayout (vertical, imp midpoint)
    #[test]
    fn differential_vertical_settle_matches_ts() {
        let previous: HashMap<String, Position> = [
            ("a".to_string(), pos(10.0, 20.0)),
            ("b".to_string(), pos(60.0, -10.0)),
            ("c".to_string(), pos(30.0, 40.0)),
            ("d".to_string(), pos(90.0, 10.0)),
        ]
        .into_iter()
        .collect();
        let edges = vec![
            edge("a", "arg_x"),
            edge("b", "arg_x"),
            edge("arg_x", "c"),
            edge("c", "d"),
        ];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(depth_anchor(DepthAnchorMode::Vertical, 0.6, 80.0));
        options.logical_edges = Some(vec![edge("a", "c"), edge("b", "c"), edge("c", "d")]);
        options.imp_links = Some(vec![ImpLink {
            id: "arg_x".to_string(),
            premises: ids(&["a", "b"]),
            conclusion: "c".to_string(),
        }]);
        let out = run_layout_simulation(
            &ids(&["a", "b", "c", "d", "arg_x"]),
            &edges,
            &previous,
            options,
        )
        .expect("vertical settle runs");
        assert_matches_ts(
            &out,
            &[
                ("a", 10.057313000571407, 7.020038212686977),
                ("b", 59.984925566385876, 8.763361234137612),
                ("c", 30.100560664348247, -76.85771630881487),
                ("d", 89.79641375149629, -128.96474858838613),
                ("arg_x", 37.78847491079647, -25.59116690943299),
            ],
            "vertical settle",
        );
    }

    // parity: layout.ts incrementalLayout (radial; centre defaults to
    // the anchored centroid, re-blend is angle-only)
    #[test]
    fn differential_radial_settle_matches_ts() {
        let previous: HashMap<String, Position> = [
            ("base".to_string(), pos(100.0, 0.0)),
            ("mid".to_string(), pos(10.0, 170.0)),
            ("top".to_string(), pos(-240.0, 20.0)),
            ("omega".to_string(), pos(30.0, -250.0)),
        ]
        .into_iter()
        .collect();
        let edges = vec![
            edge("base", "mid"),
            edge("mid", "top"),
            edge("top", "omega"),
        ];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Radial,
            strength: 0.6,
            spacing: 80.0,
            center: None,
            base_radius: Some(100.0),
        });
        let out = run_layout_simulation(
            &ids(&["base", "mid", "top", "omega"]),
            &edges,
            &previous,
            options,
        )
        .expect("radial settle runs");
        assert_matches_ts(
            &out,
            &[
                ("base", 52.47971087770135, -5.2223185394600815),
                ("mid", -3.6419102259763747, 98.45707734850707),
                ("top", -158.58908128487616, 6.552809383761442),
                ("omega", 10.592502136583064, -170.16651353459287),
            ],
            "radial settle",
        );
    }

    // parity: layout.ts createGraphSimulation (radial live sim from the
    // exact ring centre — the degenerate-direction nudge is exercised)
    #[test]
    fn differential_radial_live_matches_ts() {
        let nodes = vec![
            SimNode::new("base", 0.0, 0.0),
            SimNode::new("mid", 0.0, 0.0),
            SimNode::new("top", 0.0, 0.0),
        ];
        let edges = vec![edge("base", "mid"), edge("mid", "top")];
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Radial,
            strength: 1.2,
            spacing: 80.0,
            center: Some(pos(0.0, 0.0)),
            base_radius: Some(100.0),
        });
        let mut sim = create_graph_simulation(nodes, &edges, options).expect("sim builds");
        sim.tick_n(300);
        assert_matches_ts(
            &sim.positions(),
            &[
                ("base", 67.47940906502565, -88.73338990566981),
                ("mid", 108.96207924108113, -143.28183840945707),
                ("top", 150.42617970781112, -197.80585603628194),
            ],
            "radial live",
        );
    }

    // parity: learnharness/tests/layout.test.ts:107-121 (settle dedupe,
    // pure-core composition) + :123-132 (empty graph) — spec 04.
    // The store-facing settle (layout-settle.ts) dedupes node lines via
    // getGraph; the pure composition below is that same core.
    #[test]
    fn settle_composition_dedupes_lines_and_mints_only_multi_premise_imps() {
        fn node(id: &str) -> GraphNode {
            GraphNode {
                id: id.to_string(),
                name: id.to_string(),
                statement: id.to_string(),
                aliases: Vec::new(),
                created_at: "2026-09-13T00:00:00.000Z".to_string(),
                provenance: Vec::new(),
                extra: Map::new(),
            }
        }
        fn chain(id: &str, premises: &[&str], conclusion: &str) -> GraphChain {
            GraphChain {
                id: id.to_string(),
                premises: premises.iter().map(|s| s.to_string()).collect(),
                conclusion: conclusion.to_string(),
                created_at: "2026-09-13T00:00:00.000Z".to_string(),
                provenance: Vec::new(),
                extra: Map::new(),
            }
        }
        let lines = vec![node("a"), node("b"), node("c"), node("d"), node("a")];
        let chain_lines = vec![
            chain("arg_ab", &["a"], "b"),
            chain("arg_bcd", &["b", "c"], "d"),
        ];
        let graph = get_graph(&lines, &chain_lines);
        let view = derive_view(&graph);
        let mut communities = birth_session_partition(&graph.nodes);
        attach_imp_to_communities(&mut communities, &graph.nodes, &graph.chains);
        let view_ids: Vec<String> = view.nodes.iter().map(|n| n.id.clone()).collect();
        let written = incremental_layout(&view_ids, &view.edges, &HashMap::new(), &communities)
            .expect("settle core runs");
        let mut keys: Vec<&str> = written.iter().map(|(id, _)| id.as_str()).collect();
        keys.sort();
        // arg_ab is single-premise → collapsed to a direct arrow, NO imp
        // node; arg_bcd is multi-premise → its imp node joins the layout.
        assert_eq!(
            keys,
            vec!["a", "arg_bcd", "b", "c", "d"],
            "positions for the unique nodes and ONLY the multi-premise chain's imp node"
        );
    }

    #[test]
    fn empty_graph_settles_to_empty_positions() {
        let out = incremental_layout(&[], &[], &HashMap::new(), &[]).expect("empty settles");
        assert!(out.is_empty());
    }

    // ─── golden replay (design §4.1) ─────────────────────────────────────
    //
    // The golden ledger may carry live-drag history, so warm replay is a
    // diagnostic + contraction check, never Δ == 0: re-settling its own
    // output must move nodes strictly less than the settle moved them
    // from the golden positions.

    fn golden_fixture() -> (
        Vec<String>,
        Vec<GraphEdge>,
        HashMap<String, Position>,
        Vec<BirthSessionCluster>,
    ) {
        let nodes_text =
            include_str!("../../../learnharness/tests/fixtures/golden-data/graph/nodes.jsonl");
        let chains_text =
            include_str!("../../../learnharness/tests/fixtures/golden-data/graph/chains.jsonl");
        let positions_text =
            include_str!("../../../learnharness/tests/fixtures/golden-data/graph/positions.json");
        let node_lines: Vec<GraphNode> = nodes_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("golden node line parses"))
            .collect();
        let chain_lines: Vec<GraphChain> = chains_text
            .lines()
            .filter(|l| !l.trim().is_empty())
            .map(|l| serde_json::from_str(l).expect("golden chain line parses"))
            .collect();
        let positions_doc: serde_json::Value =
            serde_json::from_str(positions_text).expect("golden positions parse");
        let golden: HashMap<String, Position> =
            serde_json::from_value(positions_doc["positions"].clone())
                .expect("golden positions map parses");
        let graph = get_graph(&node_lines, &chain_lines);
        let view = derive_view(&graph);
        let mut communities = birth_session_partition(&graph.nodes);
        attach_imp_to_communities(&mut communities, &graph.nodes, &graph.chains);
        let node_ids: Vec<String> = view.nodes.iter().map(|n| n.id.clone()).collect();
        (node_ids, view.edges, golden, communities)
    }

    fn max_coord_delta(a: &HashMap<String, Position>, b: &HashMap<String, Position>) -> f64 {
        let mut max = 0.0f64;
        for (id, pa) in a {
            if let Some(pb) = b.get(id) {
                max = max.max((pa.x - pb.x).abs()).max((pa.y - pb.y).abs());
            }
        }
        max
    }

    // parity: learnharness/tests/fixtures/golden-data/graph/positions.json
    // via layout-settle.ts composition — spec 04, design §4.1
    #[test]
    fn golden_warm_replay_contracts() {
        let (node_ids, edges, golden, communities) = golden_fixture();
        let s1 = incremental_layout(&node_ids, &edges, &golden, &communities)
            .expect("warm golden settle runs");
        let s1_map = as_map(&s1);
        assert_eq!(s1_map.len(), golden.len(), "every golden node re-settled");
        for (id, p) in &s1 {
            assert!(p.x.is_finite() && p.y.is_finite(), "finite coords for {id}");
        }
        let s2 = incremental_layout(&node_ids, &edges, &s1_map, &communities)
            .expect("second warm settle runs");
        let s2_map = as_map(&s2);
        let d1 = max_coord_delta(&s1_map, &golden);
        let d2 = max_coord_delta(&s2_map, &s1_map);
        eprintln!(
            "golden warm replay: |settle(golden)-golden|max = {d1:.6} wu over {} ids; \
             |settle(s1)-s1|max = {d2:.6} wu (contraction {})",
            s1_map.len(),
            d2 < d1
        );
        assert!(
            d2 < d1,
            "re-settle contracts: |s2-s1|max {d2} should be < |s1-golden|max {d1} \
             (diagnostic only — the golden ledger may carry drag history)"
        );
    }

    // parity: layout.ts:647-651 bootstrap path over the golden view —
    // spec 04, design §4.1 (cold determinism)
    #[test]
    fn golden_cold_bootstrap_is_bit_identical_across_runs() {
        let (node_ids, edges, _golden, communities) = golden_fixture();
        let empty: HashMap<String, Position> = HashMap::new();
        let run1 =
            incremental_layout(&node_ids, &edges, &empty, &communities).expect("cold settle runs");
        let run2 = incremental_layout(&node_ids, &edges, &empty, &communities)
            .expect("cold settle runs again");
        assert_eq!(run1.len(), node_ids.len());
        assert_eq!(run1.len(), run2.len());
        for ((id1, p1), (id2, p2)) in run1.iter().zip(run2.iter()) {
            assert_eq!(id1, id2);
            assert_eq!(
                (p1.x.to_bits(), p1.y.to_bits()),
                (p2.x.to_bits(), p2.y.to_bits()),
                "bit-identical cold position for {id1}"
            );
        }
        eprintln!(
            "golden cold bootstrap: {} nodes, bit-identical across two runs",
            run1.len()
        );
    }

    #[test]
    fn quadtree_skips_non_finite_points() {
        let mut tree = QuadTree::empty();
        tree.add_all(&[
            (f64::INFINITY, 0.0),
            (0.0, f64::NEG_INFINITY),
            (f64::NAN, 0.0),
            (0.0, f64::INFINITY),
            (1.0, 1.0),
            (2.0, 2.0),
        ]);
        let leaves: Vec<usize> = tree
            .cells
            .iter()
            .filter(|c| !c.internal)
            .filter_map(|c| c.data)
            .collect();
        assert_eq!(leaves, vec![4, 5]);
        assert!(tree.x0.is_finite() && tree.y0.is_finite());
        assert!(tree.x1.is_finite() && tree.y1.is_finite());
    }

    #[test]
    fn quadtree_one_ulp_apart_points_terminate() {
        let next = f64::from_bits(1.0_f64.to_bits() + 1);
        let mut tree = QuadTree::empty();
        tree.add_all(&[(1.0, 1.0), (next, 1.0)]);
        let mut datas: Vec<usize> = tree
            .cells
            .iter()
            .filter(|c| !c.internal)
            .filter_map(|c| c.data)
            .collect();
        datas.sort_unstable();
        assert_eq!(datas, vec![0, 1]);
    }

    #[test]
    fn sim_node_creation_sanitizes_non_finite() {
        let mut inf_x = SimNode::new("inf_x", f64::INFINITY, f64::NEG_INFINITY);
        inf_x.fx = Some(f64::INFINITY);
        inf_x.fy = Some(f64::NAN);
        let mut pinned = SimNode::new("pinned", 5.0, 6.0);
        pinned.fx = Some(f64::NEG_INFINITY);
        let sim = create_graph_simulation(
            vec![inf_x, pinned],
            &[],
            SimOptions::default(),
        )
        .expect("sim builds with non-finite inputs");
        let a = sim_node(&sim, "inf_x");
        assert!(a.x.is_finite() && a.y.is_finite(), "x/y reseeded finite");
        assert_eq!(a.fx, None);
        assert_eq!(a.fy, None);
        let b = sim_node(&sim, "pinned");
        assert_eq!((b.x, b.y), (5.0, 6.0));
        assert_eq!(b.fx, None);
    }
}
