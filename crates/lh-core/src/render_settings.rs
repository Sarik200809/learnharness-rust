//! Graph render settings: the shape, the defaults, the sanitizer, and
//! the slider mapping (log-scaled, default-centered) — shared by the
//! client renderer, the server store (`data/graph/render-settings.json`),
//! and the API route.
//!
//! TS: `src/core/render-settings.ts` (whole file) — spec 03 Appendix A
//! (`GET`/`PUT /api/graph/render-settings`), spec 06 (graph rendering).
//! Pure: no IO. Whatever arrives from disk or the network is passed
//! through [`sanitize_render_settings`] before use — never trusted raw.
//!
//! Sizes (`nodeSize`, `labelSize`, `arrowLength`, `regions.dilation`)
//! are WORLD units since the 2026-09-15 pivot; pre-`"world"` files
//! store screen-px sizes whose meaning changed, so the sanitizer
//! resets those four fields to defaults and keeps everything else
//! (render-settings.ts:85-112).

use serde_json::{json, Map, Value};

use crate::layout::{
    DepthAnchorMode, CHARGE_STRENGTH, CLUSTER_PULL_STRENGTH, INCREMENTAL_GRAVITY, LINK_DISTANCE,
};

/// The persisted graph render settings. TS: `GraphRenderSettings`
/// (`src/core/render-settings.ts:43-69`).
#[derive(Debug, Clone, PartialEq)]
pub struct GraphRenderSettings {
    /// Semantic stamp for the size-unit pivot: always `"world"` after
    /// sanitizing (render-settings.ts:49).
    pub size_units: &'static str,
    pub node_size: f64,
    pub edge_width: f64,
    pub arrow_length: f64,
    /// Camera-ratio threshold for node labels (render-settings.ts:54).
    pub label_zoom: f64,
    /// Node + hover label font size, WORLD units (render-settings.ts:56).
    pub label_size: f64,
    /// Toggle for the cluster region labels (render-settings.ts:58).
    pub cluster_labels: bool,
    /// Cluster label font size, px on screen (render-settings.ts:62).
    pub cluster_label_size: f64,
    pub regions: RegionTuning,
    pub physics: PhysicsTuning,
}

/// Region rendering knobs (the blurred cluster tints). TS:
/// `RegionTuning` (`src/core/render-settings.ts:130-155`).
#[derive(Debug, Clone, PartialEq)]
pub struct RegionTuning {
    /// Dilation half-width of the round-cap edge strokes, WORLD units.
    pub dilation: f64,
    /// Region softness: the blur's reach, WORLD units.
    pub blur: f64,
    /// Max bitmap dimension; a fixed option set (see
    /// [`REGION_BITMAP_OPTIONS`]).
    pub bitmap: f64,
    /// Region alpha, applied ONCE after the blur.
    pub edge_alpha: f64,
    /// THE off switch: false = the renderer never runs the region build.
    pub enabled: bool,
}

/// Live-sim physics controls. TS: `PhysicsTuning`
/// (`src/core/render-settings.ts:195-216`).
#[derive(Debug, Clone, PartialEq)]
pub struct PhysicsTuning {
    /// Node repulsion (d3 charge, negative = push apart).
    pub charge_strength: f64,
    /// Edge attraction: link-spring stiffness multiplier (1 = d3 default).
    pub link_strength: f64,
    /// Link spring rest length (world units).
    pub link_distance: f64,
    /// Central pull toward the graph centroid.
    pub gravity: f64,
    /// Per-cluster pull toward the cluster centroid. 0 = off.
    pub cluster_pull: f64,
    /// Per-tick velocity damping (d3 default 0.4).
    pub velocity_decay: f64,
    /// Inference-depth anchoring mode.
    pub depth_mode: DepthAnchorMode,
    /// Depth-anchor pull strength.
    pub depth_strength: f64,
    /// Spacing between inference levels (world units).
    pub depth_spacing: f64,
    /// Inner ring radius, radial mode (world units).
    pub depth_base_radius: f64,
}

/// TS: `REGION_BITMAP_OPTIONS` (`src/core/render-settings.ts:157`).
pub const REGION_BITMAP_OPTIONS: [f64; 5] = [128.0, 192.0, 256.0, 384.0, 512.0];

/// TS: `DEFAULT_REGION_TUNING` (`src/core/render-settings.ts:158-165`).
pub const DEFAULT_REGION_TUNING: RegionTuning = RegionTuning {
    dilation: 20.0,
    blur: 40.0,
    bitmap: 256.0,
    edge_alpha: 0.2,
    enabled: true,
};

/// TS: `DEFAULT_PHYSICS_TUNING` (`src/core/render-settings.ts:218-232`).
pub const DEFAULT_PHYSICS_TUNING: PhysicsTuning = PhysicsTuning {
    charge_strength: CHARGE_STRENGTH,
    link_strength: 1.0,
    link_distance: LINK_DISTANCE,
    gravity: INCREMENTAL_GRAVITY,
    cluster_pull: CLUSTER_PULL_STRENGTH,
    velocity_decay: 0.4,
    depth_mode: DepthAnchorMode::Off,
    depth_strength: 0.8,
    depth_spacing: 60.0,
    depth_base_radius: 220.0,
};

/// TS: `DEFAULT_RENDER_SETTINGS` (`src/core/render-settings.ts:259-273`).
pub const DEFAULT_RENDER_SETTINGS: GraphRenderSettings = GraphRenderSettings {
    size_units: "world",
    node_size: 2.0,
    edge_width: 1.0,
    arrow_length: 2.0,
    label_zoom: 0.5,
    label_size: 3.0,
    cluster_labels: true,
    cluster_label_size: 14.0,
    regions: DEFAULT_REGION_TUNING,
    physics: DEFAULT_PHYSICS_TUNING,
};

// ─── The slider ladders (2026-09-17) ─────────────────────────────────────────
// Every NON-physics knob moves on a hand-authored 11-stop ladder with the
// DEFAULT dead-center at index 5 / slider position 50; the sanitizer snaps
// any incoming value to the nearest entry (ties break low).
// TS: `src/core/render-settings.ts:275-318`.

/// TS: `NODE_SIZE_LADDER` (render-settings.ts:288).
pub const NODE_SIZE_LADDER: [f64; 11] = [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0];
/// TS: `EDGE_WIDTH_LADDER` (render-settings.ts:289).
pub const EDGE_WIDTH_LADDER: [f64; 11] = [0.1, 0.2, 0.4, 0.6, 0.8, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0];
/// TS: `ARROW_LENGTH_LADDER` (render-settings.ts:290).
pub const ARROW_LENGTH_LADDER: [f64; 11] =
    [0.25, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0];
/// TS: `LABEL_SIZE_LADDER` (render-settings.ts:291).
pub const LABEL_SIZE_LADDER: [f64; 11] = [0.5, 0.75, 1.0, 1.5, 2.0, 3.0, 4.0, 6.0, 8.0, 12.0, 16.0];
/// TS: `CLUSTER_LABEL_SIZE_LADDER` (render-settings.ts:293).
pub const CLUSTER_LABEL_SIZE_LADDER: [f64; 11] = [
    7.0, 8.0, 9.0, 10.0, 12.0, 14.0, 16.0, 18.0, 20.0, 24.0, 28.0,
];
/// TS: `LABEL_ZOOM_LADDER` (render-settings.ts:301).
pub const LABEL_ZOOM_LADDER: [f64; 11] = [
    0.125, 0.175, 0.25, 0.35, 0.45, 0.5, 0.75, 1.0, 1.5, 2.0, 3.0,
];
/// TS: `REGION_DILATION_LADDER` (render-settings.ts:313).
pub const REGION_DILATION_LADDER: [f64; 11] = [
    4.0, 5.0, 7.5, 10.0, 15.0, 20.0, 30.0, 40.0, 60.0, 80.0, 120.0,
];
/// TS: `REGION_BLUR_LADDER` (render-settings.ts:317).
pub const REGION_BLUR_LADDER: [f64; 11] = [
    10.0, 15.0, 20.0, 25.0, 30.0, 40.0, 50.0, 60.0, 80.0, 100.0, 120.0,
];
/// TS: `REGION_EDGE_ALPHA_LADDER` (render-settings.ts:318).
pub const REGION_EDGE_ALPHA_LADDER: [f64; 11] =
    [0.025, 0.05, 0.075, 0.1, 0.15, 0.2, 0.3, 0.4, 0.6, 0.8, 1.0];

// ─── Region + physics slider ranges ──────────────────────────────────────────
// TS: `src/core/render-settings.ts:320-328`. Each default is the geometric
// mean of its ends (slider position 50).

/// TS: `CHARGE_RANGE` (render-settings.ts:320).
pub const CHARGE_RANGE: (f64, f64) = (-480.0, -120.0);
/// TS: `LINK_STRENGTH_RANGE` (render-settings.ts:321).
pub const LINK_STRENGTH_RANGE: (f64, f64) = (0.25, 4.0);
/// TS: `LINK_DISTANCE_RANGE` (render-settings.ts:322).
pub const LINK_DISTANCE_RANGE: (f64, f64) = (10.0, 160.0);
/// TS: `GRAVITY_RANGE` (render-settings.ts:323).
pub const GRAVITY_RANGE: (f64, f64) = (0.03, 0.48);
/// TS: `CLUSTER_PULL_RANGE` (render-settings.ts:324); 0 = off.
pub const CLUSTER_PULL_RANGE: (f64, f64) = (0.0225, 1.0);
/// TS: `VELOCITY_DECAY_RANGE` (render-settings.ts:325).
pub const VELOCITY_DECAY_RANGE: (f64, f64) = (0.18, 0.9);
/// TS: `DEPTH_STRENGTH_RANGE` (render-settings.ts:326).
pub const DEPTH_STRENGTH_RANGE: (f64, f64) = (0.2, 3.2);
/// TS: `DEPTH_SPACING_RANGE` (render-settings.ts:327).
pub const DEPTH_SPACING_RANGE: (f64, f64) = (15.0, 240.0);
/// TS: `DEPTH_BASE_RADIUS_RANGE` (render-settings.ts:328).
pub const DEPTH_BASE_RADIUS_RANGE: (f64, f64) = (55.0, 880.0);

fn clamp(v: f64, min: f64, max: f64) -> f64 {
    v.clamp(min, max)
}

/// Nearest ladder entry (ties break LOW — deterministic). TS:
/// `snapToLadder` (`src/core/render-settings.ts:330-333`).
pub fn snap_to_ladder(value: f64, ladder: &[f64]) -> f64 {
    ladder[ladder_index(value, ladder)]
}

/// Ladder index of a value (nearest; ties break low) — the slider position
/// is index × 10 (step-10 track, 11 stops, default at 50). TS:
/// `ladderIndex` (`src/core/render-settings.ts:337-342`).
pub fn ladder_index(value: f64, ladder: &[f64]) -> usize {
    let mut best = 0;
    for (i, &entry) in ladder.iter().enumerate() {
        if (entry - value).abs() < (ladder[best] - value).abs() {
            best = i;
        }
    }
    best
}

/// Setting value → ladder slider position [0, 100]. TS:
/// `toLadderPosition` (`src/core/render-settings.ts:345-347`).
pub fn to_ladder_position(value: f64, ladder: &[f64]) -> f64 {
    (ladder_index(clamp_to_ladder(value, ladder), ladder) * 10) as f64
}

/// Ladder slider position [0, 100] → setting value (the ladder entry). TS:
/// `fromLadderPosition` (`src/core/render-settings.ts:350-353`).
pub fn from_ladder_position(position: f64, ladder: &[f64]) -> f64 {
    let i = ((position / 10.0).round() as i64).clamp(0, ladder.len() as i64 - 1) as usize;
    ladder[i]
}

/// Clamp a value into the ladder's span (no snapping — bounds only). TS:
/// `clampToLadder` (`src/core/render-settings.ts:356-358`).
fn clamp_to_ladder(value: f64, ladder: &[f64]) -> f64 {
    clamp(value, ladder[0], ladder[ladder.len() - 1])
}

/// Off-aware slider mapping (position 0 → value 0 = OFF; the log range
/// starts one step in). TS: `toOffSliderPosition`
/// (`src/core/render-settings.ts:362-365`).
pub fn to_off_slider_position(value: f64, min: f64, max: f64) -> f64 {
    if value <= 0.0 {
        return 0.0;
    }
    to_slider_position(value, min, max)
}

/// Off-aware slider mapping: position 0 → 0 (off), else log-scaled. TS:
/// `fromOffSliderPosition` (`src/core/render-settings.ts:368-371`).
pub fn from_off_slider_position(position: f64, min: f64, max: f64) -> f64 {
    if position <= 0.0 {
        return 0.0;
    }
    from_slider_position(position, min, max)
}

/// Setting value → slider position [0, 100] (log scale, default at 50).
/// TS: `toSliderPosition` (`src/core/render-settings.ts:374-378`).
pub fn to_slider_position(value: f64, min: f64, max: f64) -> f64 {
    let v = clamp(value, min, max);
    let log_span = (max / min).ln();
    (100.0 * (v / min).ln()) / log_span
}

/// Slider position [0, 100] → setting value (inverse of
/// [`to_slider_position`]). TS: `fromSliderPosition`
/// (`src/core/render-settings.ts:381-385`).
pub fn from_slider_position(position: f64, min: f64, max: f64) -> f64 {
    let p = clamp(position, 0.0, 100.0) / 100.0;
    let log_span = (max / min).ln();
    min * (p * log_span).exp()
}

/// Display units for labelZoom: ABSOLUTE (ratio / 0.5), rounded to 2
/// decimals + `×`. TS: `labelZoomDisplay`
/// (`src/core/render-settings.ts:391-394`).
pub fn label_zoom_display(label_zoom: f64) -> String {
    // JS `Math.round` (half toward +∞); the display domain is
    // non-negative, where that and Rust's half-away-from-zero agree.
    let v = ((label_zoom / 0.5) * 100.0).round() / 100.0;
    let text = if v.fract() == 0.0 && v.abs() < 1e15 {
        format!("{}", v as i64)
    } else {
        format!("{v}")
    };
    format!("{text}×")
}

/// A finite JSON number, or `None` for non-numbers/non-finites (TS:
/// `typeof v === "number" && Number.isFinite(v)`).
fn finite_num(value: Option<&Value>) -> Option<f64> {
    value.and_then(Value::as_f64).filter(|v| v.is_finite())
}

/// Ladder knob coercion (render-settings.ts:83-84): any finite value
/// snaps to the nearest ladder entry; anything else falls back.
fn ladd(value: Option<&Value>, ladder: &[f64], dflt: f64) -> f64 {
    match finite_num(value) {
        Some(v) => snap_to_ladder(v, ladder),
        None => dflt,
    }
}

/// Nearest member of a fixed option set (dropdowns have no free
/// values); ties keep the earlier entry. TS: `snapToOption`
/// (`src/core/render-settings.ts:168-170`).
fn snap_to_option(value: f64, options: &[f64]) -> f64 {
    let mut best = options[0];
    for &o in &options[1..] {
        if (o - value).abs() < (best - value).abs() {
            best = o;
        }
    }
    best
}

/// Clamp/validate a region tuning. `bitmap` snaps to the nearest
/// allowed option (a fixed set — dropdown, not a free number). TS:
/// `sanitizeRegionTuning` (`src/core/render-settings.ts:174-190`).
pub fn sanitize_region_tuning(input: Option<&Value>) -> RegionTuning {
    let d = &DEFAULT_REGION_TUNING;
    let field = |key: &str| input.and_then(|v| v.get(key));
    // Old persisted files predate the switch: missing → on; only an
    // explicit false turns regions off (render-settings.ts:186-188).
    let enabled = match field("enabled") {
        Some(Value::Bool(b)) => *b,
        _ => true,
    };
    RegionTuning {
        dilation: ladd(field("dilation"), &REGION_DILATION_LADDER, d.dilation),
        blur: ladd(field("blur"), &REGION_BLUR_LADDER, d.blur),
        bitmap: snap_to_option(
            finite_num(field("bitmap")).unwrap_or(d.bitmap),
            &REGION_BITMAP_OPTIONS,
        ),
        edge_alpha: ladd(field("edgeAlpha"), &REGION_EDGE_ALPHA_LADDER, d.edge_alpha),
        enabled,
    }
}

/// Clamp anything into a usable physics tuning (sliders/JSON can be
/// empty/NaN). TS: `sanitizePhysicsTuning`
/// (`src/core/render-settings.ts:235-251`).
pub fn sanitize_physics_tuning(input: Option<&Value>) -> PhysicsTuning {
    let d = &DEFAULT_PHYSICS_TUNING;
    let field = |key: &str| input.and_then(|v| v.get(key));
    let num = |key: &str, fallback: f64| finite_num(field(key)).unwrap_or(fallback);
    let depth_mode = match field("depthMode").and_then(Value::as_str) {
        Some("vertical") => DepthAnchorMode::Vertical,
        Some("radial") => DepthAnchorMode::Radial,
        _ => DepthAnchorMode::Off,
    };
    PhysicsTuning {
        charge_strength: clamp(
            num("chargeStrength", d.charge_strength),
            CHARGE_RANGE.0,
            CHARGE_RANGE.1,
        ),
        link_strength: clamp(
            num("linkStrength", d.link_strength),
            LINK_STRENGTH_RANGE.0,
            LINK_STRENGTH_RANGE.1,
        ),
        link_distance: clamp(
            num("linkDistance", d.link_distance),
            LINK_DISTANCE_RANGE.0,
            LINK_DISTANCE_RANGE.1,
        ),
        gravity: clamp(num("gravity", d.gravity), GRAVITY_RANGE.0, GRAVITY_RANGE.1),
        cluster_pull: clamp(
            num("clusterPull", d.cluster_pull),
            0.0,
            CLUSTER_PULL_RANGE.1,
        ),
        velocity_decay: clamp(
            num("velocityDecay", d.velocity_decay),
            VELOCITY_DECAY_RANGE.0,
            VELOCITY_DECAY_RANGE.1,
        ),
        depth_mode,
        depth_strength: clamp(
            num("depthStrength", d.depth_strength),
            DEPTH_STRENGTH_RANGE.0,
            DEPTH_STRENGTH_RANGE.1,
        ),
        depth_spacing: clamp(
            num("depthSpacing", d.depth_spacing),
            DEPTH_SPACING_RANGE.0,
            DEPTH_SPACING_RANGE.1,
        ),
        depth_base_radius: clamp(
            num("depthBaseRadius", d.depth_base_radius),
            DEPTH_BASE_RADIUS_RANGE.0,
            DEPTH_BASE_RADIUS_RANGE.1,
        ),
    }
}

/// Coerce arbitrary JSON (server file, network body, localStorage
/// leftovers) into valid settings: missing keys fall back to defaults,
/// out-of-range values clamp/snap, wrong types reset. Never panics.
/// Unknown keys drop by construction. TS: `sanitizeRenderSettings`
/// (`src/core/render-settings.ts:79-113`).
pub fn sanitize_render_settings(raw: &Value) -> GraphRenderSettings {
    let d = &DEFAULT_RENDER_SETTINGS;
    let field = |key: &str| raw.get(key);
    // The size-unit pivot (2026-09-15): pre-"world" files stored sizes
    // in "screen px at fit zoom" — those reset to defaults; everything
    // whose semantics did not change keeps its stored value.
    let legacy_sizes = field("sizeUnits").and_then(Value::as_str) != Some("world");
    let size_or = |key: &str, ladder: &[f64], dflt: f64| {
        if legacy_sizes {
            dflt
        } else {
            ladd(field(key), ladder, dflt)
        }
    };
    let regions_in = field("regions");
    let mut regions = sanitize_region_tuning(regions_in);
    if legacy_sizes {
        // Legacy files also reset regions.dilation (its units changed
        // with the pivot); the rest of the section is untouched.
        regions.dilation = DEFAULT_REGION_TUNING.dilation;
    }
    GraphRenderSettings {
        size_units: "world",
        node_size: size_or("nodeSize", &NODE_SIZE_LADDER, d.node_size),
        edge_width: ladd(field("edgeWidth"), &EDGE_WIDTH_LADDER, d.edge_width),
        arrow_length: size_or("arrowLength", &ARROW_LENGTH_LADDER, d.arrow_length),
        label_zoom: ladd(field("labelZoom"), &LABEL_ZOOM_LADDER, d.label_zoom),
        label_size: size_or("labelSize", &LABEL_SIZE_LADDER, d.label_size),
        cluster_labels: match field("clusterLabels") {
            Some(Value::Bool(b)) => *b,
            _ => d.cluster_labels,
        },
        cluster_label_size: ladd(
            field("clusterLabelSize"),
            &CLUSTER_LABEL_SIZE_LADDER,
            d.cluster_label_size,
        ),
        regions,
        physics: sanitize_physics_tuning(field("physics")),
    }
}

/// JS number → JSON value the TS way: integral values within the exact
/// range become integers (JSON.stringify prints `256`, not `256.0`).
fn json_num(v: f64) -> Value {
    if v.is_finite() && v.fract() == 0.0 && v.abs() < 9_007_199_254_740_992.0 {
        // 2^53 — every integer up to here is exact in f64 (and in JS).
        if v >= 0.0 {
            json!(v as u64)
        } else {
            json!(v as i64)
        }
    } else {
        Value::from(v)
    }
}

fn depth_mode_str(mode: DepthAnchorMode) -> &'static str {
    match mode {
        DepthAnchorMode::Off => "off",
        DepthAnchorMode::Vertical => "vertical",
        DepthAnchorMode::Radial => "radial",
    }
}

impl RegionTuning {
    /// Wire/persist shape in TS key order (dilation, blur, bitmap,
    /// edgeAlpha, enabled — render-settings.ts:181-189).
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("dilation".into(), json_num(self.dilation));
        map.insert("blur".into(), json_num(self.blur));
        map.insert("bitmap".into(), json_num(self.bitmap));
        map.insert("edgeAlpha".into(), json_num(self.edge_alpha));
        map.insert("enabled".into(), json!(self.enabled));
        Value::Object(map)
    }
}

impl PhysicsTuning {
    /// Wire/persist shape in TS key order (render-settings.ts:239-250).
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("chargeStrength".into(), json_num(self.charge_strength));
        map.insert("linkStrength".into(), json_num(self.link_strength));
        map.insert("linkDistance".into(), json_num(self.link_distance));
        map.insert("gravity".into(), json_num(self.gravity));
        map.insert("clusterPull".into(), json_num(self.cluster_pull));
        map.insert("velocityDecay".into(), json_num(self.velocity_decay));
        map.insert("depthMode".into(), json!(depth_mode_str(self.depth_mode)));
        map.insert("depthStrength".into(), json_num(self.depth_strength));
        map.insert("depthSpacing".into(), json_num(self.depth_spacing));
        map.insert("depthBaseRadius".into(), json_num(self.depth_base_radius));
        Value::Object(map)
    }
}

impl GraphRenderSettings {
    /// Wire/persist shape in TS key order (the `sanitizeRenderSettings`
    /// return literal, render-settings.ts:91-112).
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("sizeUnits".into(), json!(self.size_units));
        map.insert("nodeSize".into(), json_num(self.node_size));
        map.insert("edgeWidth".into(), json_num(self.edge_width));
        map.insert("arrowLength".into(), json_num(self.arrow_length));
        map.insert("labelZoom".into(), json_num(self.label_zoom));
        map.insert("labelSize".into(), json_num(self.label_size));
        map.insert("clusterLabels".into(), json!(self.cluster_labels));
        map.insert("clusterLabelSize".into(), json_num(self.cluster_label_size));
        map.insert("regions".into(), self.regions.to_value());
        map.insert("physics".into(), self.physics.to_value());
        Value::Object(map)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: learnharness/tests/render-settings.test.ts:46-51 — spec 03 Appendix A
    #[test]
    fn garbage_in_full_defaults_out() {
        for raw in [Value::Null, json!("junk"), json!(42)] {
            assert_eq!(
                sanitize_render_settings(&raw).to_value(),
                DEFAULT_RENDER_SETTINGS.to_value(),
                "{raw}"
            );
        }
    }

    // parity: learnharness/tests/render-settings.test.ts:53-61
    #[test]
    fn partial_input_defaults_fill_gaps() {
        let s = sanitize_render_settings(&json!({ "sizeUnits": "world", "nodeSize": 6 }));
        assert_eq!(s.node_size, 6.0);
        assert_eq!(s.edge_width, DEFAULT_RENDER_SETTINGS.edge_width);
        assert_eq!(s.label_size, DEFAULT_RENDER_SETTINGS.label_size);
        assert_eq!(s.label_zoom, DEFAULT_RENDER_SETTINGS.label_zoom);
        assert_eq!(s.cluster_labels, DEFAULT_RENDER_SETTINGS.cluster_labels);
        assert_eq!(
            s.cluster_label_size,
            DEFAULT_RENDER_SETTINGS.cluster_label_size
        );
    }

    // parity: learnharness/tests/render-settings.test.ts:63-81
    #[test]
    fn out_of_range_snaps_wrong_types_reset() {
        let s = sanitize_render_settings(&json!({
            "sizeUnits": "world",
            "nodeSize": 999,
            "edgeWidth": 0,
            "arrowLength": -5,
            "labelZoom": 100,
            "labelSize": "big",
            "clusterLabels": "yes",
            "clusterLabelSize": "huge",
        }));
        assert_eq!(s.node_size, *NODE_SIZE_LADDER.last().unwrap());
        assert_eq!(s.edge_width, EDGE_WIDTH_LADDER[0]);
        assert_eq!(s.arrow_length, ARROW_LENGTH_LADDER[0]);
        assert_eq!(s.label_zoom, *LABEL_ZOOM_LADDER.last().unwrap());
        assert_eq!(s.label_size, DEFAULT_RENDER_SETTINGS.label_size);
        assert_eq!(s.cluster_labels, DEFAULT_RENDER_SETTINGS.cluster_labels);
        assert_eq!(
            s.cluster_label_size,
            DEFAULT_RENDER_SETTINGS.cluster_label_size
        );
    }

    // parity: learnharness/tests/render-settings.test.ts:83-94
    #[test]
    fn ladder_law_snaps_and_ties_break_low() {
        assert_eq!(snap_to_ladder(2.18, &NODE_SIZE_LADDER), 2.0);
        assert_eq!(snap_to_ladder(3.9, &NODE_SIZE_LADDER), 4.0);
        assert_eq!(snap_to_ladder(0.63, &NODE_SIZE_LADDER), 0.75);
        assert_eq!(snap_to_ladder(1.25, &NODE_SIZE_LADDER), 1.0); // tie → low
        let s = sanitize_render_settings(&json!({ "sizeUnits": "world", "clusterLabelSize": 21 }));
        assert_eq!(s.cluster_label_size, 20.0);
    }

    // parity: learnharness/tests/render-settings.test.ts:113-127
    #[test]
    fn fully_valid_object_passes_through_unchanged() {
        let valid = json!({
            "sizeUnits": "world",
            "nodeSize": 4,
            "edgeWidth": 2,
            "arrowLength": 3,
            "labelZoom": 2,
            "labelSize": 4,
            "clusterLabels": false,
            "clusterLabelSize": 20,
            "regions": DEFAULT_REGION_TUNING.to_value(),
            "physics": DEFAULT_PHYSICS_TUNING.to_value(),
        });
        assert_eq!(sanitize_render_settings(&valid).to_value(), valid);
    }

    // parity: learnharness/tests/render-settings.test.ts:129-136
    #[test]
    fn stale_keys_drop_silently() {
        let cleaned = sanitize_render_settings(&json!({
            "showSupports": false, "supportsWidth": 0.9
        }))
        .to_value();
        let obj = cleaned.as_object().unwrap();
        assert!(!obj.contains_key("showSupports"));
        assert!(!obj.contains_key("supportsWidth"));
    }

    // parity: learnharness/tests/render-settings.test.ts:151-176
    #[test]
    fn legacy_pivot_resets_only_size_fields() {
        let s = sanitize_render_settings(&json!({
            "nodeSize": 2, "labelSize": 2, "arrowLength": 2,
            "edgeWidth": 3, "labelZoom": 0.75, "clusterLabelSize": 21,
            "regions": { "dilation": 28, "blur": 8.1, "bitmap": 512, "edgeAlpha": 0.6, "enabled": false },
            "physics": { "linkStrength": 2 },
        }));
        assert_eq!(s.size_units, "world");
        assert_eq!(s.node_size, DEFAULT_RENDER_SETTINGS.node_size);
        assert_eq!(s.label_size, DEFAULT_RENDER_SETTINGS.label_size);
        assert_eq!(s.arrow_length, DEFAULT_RENDER_SETTINGS.arrow_length);
        assert_eq!(s.regions.dilation, DEFAULT_REGION_TUNING.dilation);
        assert_eq!(s.edge_width, 3.0);
        assert_eq!(s.label_zoom, 0.75);
        assert_eq!(s.cluster_label_size, 20.0);
        assert_eq!(s.regions.blur, 10.0);
        assert_eq!(s.regions.bitmap, 512.0);
        assert_eq!(s.regions.edge_alpha, 0.6);
        assert!(!s.regions.enabled);
        assert_eq!(s.physics.link_strength, 2.0);
    }

    // parity: learnharness/tests/render-settings.test.ts:178-183
    #[test]
    fn stamped_world_file_keeps_size_values() {
        let s = sanitize_render_settings(&json!({
            "sizeUnits": "world", "nodeSize": 6, "arrowLength": 8, "labelSize": 3
        }));
        assert_eq!(s.node_size, 6.0);
        assert_eq!(s.arrow_length, 8.0);
        assert_eq!(s.label_size, 3.0);
    }

    // parity: learnharness/tests/render-settings.test.ts:185-198
    #[test]
    fn defaults_are_dead_center_on_ladders() {
        let d = &DEFAULT_RENDER_SETTINGS;
        assert_eq!(d.node_size, 2.0);
        assert_eq!(d.edge_width, 1.0);
        assert_eq!(d.arrow_length, 2.0);
        assert_eq!(d.label_size, 3.0);
        assert_eq!(d.label_zoom, 0.5);
        assert_eq!(d.regions.dilation, 20.0);
        assert_eq!(d.regions.blur, 40.0);
        assert_eq!(d.regions.edge_alpha, 0.2);
        assert_eq!(d.regions.bitmap, 256.0);
    }

    // parity: learnharness/tests/render-settings.test.ts:200-216
    #[test]
    fn nested_sections_sanitize_inside() {
        let s = sanitize_render_settings(&json!({
            "sizeUnits": "world",
            "nodeSize": 3,
            "regions": { "blur": -5, "bitmap": 999, "edgeAlpha": 9 },
            "physics": { "linkStrength": 99, "gravity": 7, "depthMode": "sideways" },
        }));
        assert_eq!(s.node_size, 3.0);
        assert_eq!(s.regions.blur, REGION_BLUR_LADDER[0]);
        assert_eq!(s.regions.bitmap, 512.0);
        assert_eq!(s.regions.edge_alpha, 1.0);
        assert_eq!(s.regions.dilation, DEFAULT_REGION_TUNING.dilation);
        assert_eq!(s.physics.link_strength, 4.0);
        assert_eq!(s.physics.gravity, 0.48);
        assert_eq!(s.physics.depth_mode, DepthAnchorMode::Off);
        assert_eq!(
            s.physics.charge_strength,
            DEFAULT_PHYSICS_TUNING.charge_strength
        );
    }

    // parity: learnharness/tests/render-settings.test.ts:243-248
    #[test]
    fn every_ladder_eleven_stops_default_at_index_5() {
        let ladders: Vec<(&[f64], f64)> = vec![
            (&NODE_SIZE_LADDER, DEFAULT_RENDER_SETTINGS.node_size),
            (&EDGE_WIDTH_LADDER, DEFAULT_RENDER_SETTINGS.edge_width),
            (&ARROW_LENGTH_LADDER, DEFAULT_RENDER_SETTINGS.arrow_length),
            (&LABEL_SIZE_LADDER, DEFAULT_RENDER_SETTINGS.label_size),
            (&LABEL_ZOOM_LADDER, DEFAULT_RENDER_SETTINGS.label_zoom),
            (
                &CLUSTER_LABEL_SIZE_LADDER,
                DEFAULT_RENDER_SETTINGS.cluster_label_size,
            ),
            (&REGION_DILATION_LADDER, DEFAULT_REGION_TUNING.dilation),
            (&REGION_BLUR_LADDER, DEFAULT_REGION_TUNING.blur),
            (&REGION_EDGE_ALPHA_LADDER, DEFAULT_REGION_TUNING.edge_alpha),
        ];
        for (ladder, dflt) in ladders {
            assert_eq!(ladder.len(), 11);
            assert_eq!(ladder[5], dflt);
        }
    }

    // parity: learnharness/tests/render-settings.test.ts:262-282
    #[test]
    fn ladder_position_round_trips_and_clamps() {
        for ladder in [&NODE_SIZE_LADDER[..], &LABEL_ZOOM_LADDER[..]] {
            for i in 0..ladder.len() {
                assert_eq!(from_ladder_position((i * 10) as f64, ladder), ladder[i]);
                assert_eq!(to_ladder_position(ladder[i], ladder), (i * 10) as f64);
            }
            assert_eq!(from_ladder_position(-20.0, ladder), ladder[0]);
            assert_eq!(
                from_ladder_position(120.0, ladder),
                ladder[ladder.len() - 1]
            );
            assert_eq!(from_ladder_position(54.0, ladder), ladder[5]);
            assert_eq!(from_ladder_position(58.0, ladder), ladder[6]);
        }
    }

    // parity: learnharness/tests/render-settings.test.ts:284-291
    #[test]
    fn label_zoom_display_is_absolute() {
        assert_eq!(label_zoom_display(0.5), "1×");
        assert_eq!(label_zoom_display(4.0), "8×");
        assert_eq!(label_zoom_display(0.75), "1.5×");
        assert_eq!(label_zoom_display(24.0), "48×");
        assert_eq!(label_zoom_display(0.25), "0.5×");
        assert_eq!(label_zoom_display(0.0625), "0.13×");
    }

    // parity: learnharness/tests/render-settings.test.ts:316-333
    #[test]
    fn physics_off_slider_and_charge_default() {
        assert_eq!(DEFAULT_PHYSICS_TUNING.charge_strength, -240.0);
        assert!((to_slider_position(240.0, 120.0, 480.0) - 50.0).abs() < 1e-9);
        assert_eq!(
            to_off_slider_position(0.0, CLUSTER_PULL_RANGE.0, CLUSTER_PULL_RANGE.1),
            0.0
        );
        assert_eq!(
            from_off_slider_position(0.0, CLUSTER_PULL_RANGE.0, CLUSTER_PULL_RANGE.1),
            0.0
        );
        let v = from_off_slider_position(
            to_off_slider_position(0.15, CLUSTER_PULL_RANGE.0, CLUSTER_PULL_RANGE.1),
            CLUSTER_PULL_RANGE.0,
            CLUSTER_PULL_RANGE.1,
        );
        assert!((v - 0.15).abs() < 1e-9);
    }

    // parity: learnharness/tests/render-settings.test.ts:335-360
    #[test]
    fn region_blur_ladder_and_enabled_switch() {
        assert_eq!(
            sanitize_region_tuning(Some(&json!({ "blur": 3.7 }))).blur,
            10.0
        );
        assert_eq!(
            sanitize_region_tuning(Some(&json!({ "blur": 99 }))).blur,
            100.0
        );
        assert_eq!(
            sanitize_region_tuning(Some(&json!({ "blur": 0 }))).blur,
            REGION_BLUR_LADDER[0]
        );
        assert!(sanitize_region_tuning(None).enabled);
        assert!(!sanitize_region_tuning(Some(&json!({ "enabled": false }))).enabled);
        assert!(sanitize_region_tuning(Some(&json!({ "enabled": "no" }))).enabled);
        assert!(
            !sanitize_region_tuning(Some(&json!({
                "enabled": false, "blur": 99, "bitmap": 99999
            })))
            .enabled
        );
    }
}
