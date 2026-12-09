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
//! Scope (S2): depth modes `vertical`/`radial` exist in the API shape
//! ([`DepthAnchorMode`], [`SimOptions`]) but are NOT implemented —
//! [`create_graph_simulation`] refuses them with
//! [`LayoutError::UnsupportedDepthMode`] and [`incremental_layout`] is
//! the off-mode settle only. S3 fills the depth branches; nothing here
//! silently substitutes off-mode physics for a depth request.
//!
//! Known ≤1 ulp divergence risks vs V8: `f64::hypot` (rim radius),
//! `f64::cos`/`sin` (rim seeds) — libm vs V8's implementations can differ
//! by 1 ulp, which only affects fresh rim-seed placement and then decays
//! under the anchor re-blend. The warm settle path (all nodes anchored)
//! uses no transcendentals at all: link/charge/gravity/cluster math is
//! `+ - * / sqrt` only, and `sqrt` is IEEE-exact.

use std::collections::HashMap;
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
    /// Depth modes are S3 scope; S1+S2 implements `Off` only.
    UnsupportedDepthMode(DepthAnchorMode),
}

impl fmt::Display for LayoutError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            // d3-force link.js `find`: `throw new Error("node not found: " + nodeId)`
            LayoutError::NodeNotFound(id) => write!(f, "node not found: {id}"),
            LayoutError::UnsupportedDepthMode(mode) => {
                write!(f, "depth anchor mode {mode:?} is not implemented yet (S3)")
            }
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
/// (`layout.ts:54`). Only `Off` is implemented in S2 (see module docs).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DepthAnchorMode {
    #[default]
    Off,
    Vertical,
    Radial,
}

/// Inference-depth anchoring parameters. TS: `DepthAnchor`
/// (`layout.ts:56-67`). Carried in full from the start; S3 implements
/// the vertical/radial branches.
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
/// (`layout.ts:162-203`). `logical_edges`/`imp_links` are accepted and
/// stored in full (they only feed the S3 depth pass; in off mode TS
/// ignores them too).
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
    /// Inference-depth anchoring. Off by default; non-off modes are
    /// refused in S2 (see [`LayoutError::UnsupportedDepthMode`]).
    pub depth_anchor: Option<DepthAnchor>,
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
        if x.is_nan() || y.is_nan() {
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
            while x0 > x || x >= x1 || y0 > y || y >= y1 {
                let i = (((y < y0) as usize) << 1) | (x < x0) as usize;
                let parent = self.new_internal();
                self.cells[parent].children[i] = node;
                node = Some(parent);
                z *= 2.0;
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
            if x.is_nan() || y.is_nan() {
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
        if x.is_nan() || y.is_nan() {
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
        loop {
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

/// A stopped d3 simulation over [`SimNode`]s: callers drive it manually
/// (`tick` per frame live, a bounded loop when settling). TS:
/// `createGraphSimulation`'s return (`layout.ts:258-511`) over
/// `forceSimulation` (`simulation.js`). Tick order: link → charge →
/// gravity x → gravity y → clusterPull, then velocity integration.
#[derive(Debug, Clone)]
pub struct GraphSimulation {
    /// The nodes, mutated in place (d3 semantics).
    pub nodes: Vec<SimNode>,
    links: Vec<ResolvedLink>,
    charge_strengths: Vec<f64>,
    gravity: Option<Gravity>,
    cluster_pull: Option<ClusterPullState>,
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

    /// d3 `forceX` then `forceY` (`x.js`/`y.js`): constant per-node
    /// strength (layout.ts passes the scalar `g.strength`), so
    /// `vx += (gx - x) * strength * alpha` left-associative.
    fn apply_gravity(&mut self, alpha: f64) {
        if let Some(g) = self.gravity {
            for node in &mut self.nodes {
                node.vx += (g.x - node.x) * g.strength * alpha;
            }
            for node in &mut self.nodes {
                node.vy += (g.y - node.y) * g.strength * alpha;
            }
        }
    }

    /// The cluster centroid pull, off-mode (full 2D) form
    /// (`layout.ts:419-460`, the `mode === "off"` branch): two O(n)
    /// passes per tick — sums in node order, then pulls; clusters with
    /// fewer than 2 present members skip themselves.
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
        for (i, node) in self.nodes.iter_mut().enumerate() {
            let ci = node_cluster[i];
            if ci < 0 || cnt[ci as usize] < 2.0 {
                continue;
            }
            let ci = ci as usize;
            let px = node.x;
            let py = node.y;
            let ux = sum_x[ci] / cnt[ci] - px;
            let uy = sum_y[ci] / cnt[ci] - py;
            node.vx += ux * strength * alpha;
            node.vy += uy * strength * alpha;
        }
    }
}

/// Build a stopped simulation over `nodes` with the one TS force set:
/// link springs (rest [`LINK_DISTANCE`] or `link_distance`, halved for
/// links touching an `arg_` imp node; strength
/// `link_strength / min(degree)` with degree counted over the drawn
/// edges, self-loops counting twice), many-body charge, off-mode
/// gravity, and the cluster centroid pull. TS: `createGraphSimulation`
/// (`layout.ts:258-511`) restricted to depth `Off` (S2 scope).
///
/// # Errors
/// [`LayoutError::NodeNotFound`] on the first edge endpoint (edge
/// order, source before target) naming no node — d3's `find` throw;
/// [`LayoutError::UnsupportedDepthMode`] for a non-`Off` depth anchor.
pub fn create_graph_simulation(
    mut nodes: Vec<SimNode>,
    edges: &[GraphEdge],
    options: SimOptions,
) -> Result<GraphSimulation, LayoutError> {
    if let Some(da) = &options.depth_anchor {
        if da.mode != DepthAnchorMode::Off {
            return Err(LayoutError::UnsupportedDepthMode(da.mode));
        }
    }

    // simulation.js initializeNodes: index, fx/fy placement, the
    // phyllotaxis seed for undefined positions (unreachable through
    // SimNode's f64 fields unless a caller passes NaN), zero velocities.
    let initial_angle = std::f64::consts::PI * (3.0 - 5.0f64.sqrt());
    for (i, node) in nodes.iter_mut().enumerate() {
        node.index = i;
        if let Some(fx) = node.fx {
            node.x = fx;
        }
        if let Some(fy) = node.fy {
            node.y = fy;
        }
        if node.x.is_nan() || node.y.is_nan() {
            let radius = 10.0 * ((i as f64) + 0.5).sqrt();
            // JS: initialRadius * Math.sqrt(0.5 + i) — same value.
            let angle = (i as f64) * initial_angle;
            node.x = radius * angle.cos();
            node.y = radius * angle.sin();
        }
        if node.vx.is_nan() || node.vy.is_nan() {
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
        alpha: 1.0,
        alpha_decay,
        velocity_retention,
        rng: Lcg::new(),
    })
}

// ─── the incremental settle (layout.ts:542-720, off-mode) ────────────────────

/// One incremental settle, off-mode: warm-start from `previous` (the
/// positions ledger; empty = seeded-scatter bootstrap), seed new nodes
/// near positioned neighbors / on the rim / scattered, run
/// [`SETTLE_TICKS`] ticks of the one force set with a per-tick anchor
/// re-blend (position space, alpha-independent — velocity untouched),
/// and return positions for every node in `node_ids` order. TS:
/// `incrementalLayout` (`layout.ts:542-720`) minus the depth branches
/// (S3); `anchors` insertion order is nodes order, with rim-seeded
/// orphans appended during seeding exactly as the TS `Map` does.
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
    let retention = ANCHOR_RETENTION;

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

    let options = SimOptions {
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
    };
    let mut sim = create_graph_simulation(sim_nodes, edges, options)?;

    for _ in 0..SETTLE_TICKS {
        sim.tick();
        // Anchor re-blend (off-mode: full 2D), after each tick, in
        // anchors insertion order; velocity untouched.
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
                n.x = a.x + (x - a.x) * retention;
                n.y = a.y + (y - a.y) * retention;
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

    // parity: learnharness/src/core/layout.ts:468-509 — S2 scope guard:
    // depth modes exist in the API shape but refuse honestly until S3.
    #[test]
    fn non_off_depth_mode_is_refused() {
        let mut options = SimOptions::default();
        options.depth_anchor = Some(DepthAnchor {
            mode: DepthAnchorMode::Vertical,
            strength: 1.0,
            spacing: 60.0,
            center: None,
            base_radius: None,
        });
        let err = create_graph_simulation(vec![SimNode::new("a", 0.0, 0.0)], &[], options)
            .expect_err("vertical depth is S3 scope");
        assert_eq!(
            err,
            LayoutError::UnsupportedDepthMode(DepthAnchorMode::Vertical)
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
}
