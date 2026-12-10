//! Initial positions for nodes the positions ledger does not know yet.
//!
//! The oracle has two distinct initial-placement laws; keep them apart:
//!
//! - **Settle-time** (`learnharness/src/core/layout.ts:542-657`,
//!   `incrementalLayout`): a new node seeds near the centroid of its
//!   positioned neighbours (jitter ±4 from its own `seededRandom(id)` =
//!   FNV-1a over UTF-16 code units + mulberry32), an orphan seeds on a
//!   rim at `1.7 ×` the connected core's mean radius from the anchored
//!   centroid (+4, +8 jitter; bbox fallback `coreRadius × 1.15`), and a
//!   cold graph bootstraps from a seeded scatter (`(rand − 0.5) × 100`).
//!   That law is **already ported** as the seeding half of
//!   [`crate::layout::incremental_layout`] / `run_layout_simulation`
//!   (`layout.rs`, `settle_seeded_layout`) — the server settle at
//!   `core/layout-settle.ts:26-54` (spec 04 §2.19). Do not duplicate it.
//! - **Render-time stragglers** (`components/graph-view.tsx:185-219`,
//!   `seedMissingNodePositions`): when the ledger is present but partial
//!   (a node raced in mid-settle), the client view seeds each missing
//!   node on a deterministic ring around the known positions' bounding
//!   box so it never dumps at the origin (`graph-view.tsx:1300-1314`).
//!   An absent/empty ledger never reaches this law — the view instead
//!   runs one synchronous `incrementalLayout` bootstrap
//!   (`graph-view.tsx:1316-1320`), which in Rust is
//!   [`crate::layout::incremental_layout`] with an empty `previous`.
//!
//! [`seed_missing_node_positions`] below is the render-time law — the
//! glue the UI (lh-app `graph_view.rs` phase 1 golden-angle placeholder)
//! needs for phase 2. Parity: `learnharness/tests/graph-rename-labels.test.ts:67-120`.

use std::collections::HashMap;

use crate::graph::Position;

/// Seed a position for every node in `node_ids` that `positions` does not
/// already hold, in place; known entries are never overwritten. Returns
/// the seeded ids in seeding order (a Rust addition the UI needs to
/// tell seeded from stored points; the oracle returns the map itself).
///
/// TS: `seedMissingNodePositions` (`components/graph-view.tsx:185-219`).
///
/// Law, verbatim:
///
/// - Early exits leave the map untouched: an empty `positions` (the
///   bootstrap settle above owns that case) or every node already known.
/// - Ring centre is the known positions' **bounding-box midpoint**
///   (`(min + max) / 2` per axis — the TS comment says "centroid", the
///   code is the bbox centre; port the code), over *all* values in
///   `positions`, computed before any seeding. Bounds use the TS
///   guarded `<`/`>` comparisons, so NaN coordinates never widen the
///   box (callers pass finite ledger points).
/// - Ring radius: `max(maxX − minX, maxY − minY, 40) × 0.7 + 20`.
/// - The `i`-th missing node (in `node_ids` order, duplicates included
///   — a repeated id is seeded twice and the later seed wins, the JS
///   `Map.set` semantics) gets
///   `angle = ((h / 0xffffffff) × 2 × π + i × 2.39996323) % (2π)` where
///   `h` is the id's FNV-1a hash (see `seed_ring_hash`) and `2.39996323`
///   is the TS golden-angle literal, truncated as written; then
///   `(cx + cos(angle) × radius, cy + sin(angle) × radius)`.
///
/// Deterministic: same inputs give bit-identical outputs. The only
/// libm-vs-V8 exposure is `cos`/`sin` (≤ ~1 ulp; see `layout.rs` module
/// docs) — the hash, angle arithmetic and `%` are exact f64/u32 ops.
pub fn seed_missing_node_positions(
    node_ids: &[String],
    positions: &mut HashMap<String, Position>,
) -> Vec<String> {
    // graph-view.tsx:189 — empty ledger or nothing missing: untouched.
    if positions.is_empty() || node_ids.iter().all(|id| positions.contains_key(id)) {
        return Vec::new();
    }

    // graph-view.tsx:190-202 — bbox centre + ring radius over the known
    // positions only; guarded comparisons exactly as TS (NaN-safe).
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (
        f64::INFINITY,
        f64::INFINITY,
        f64::NEG_INFINITY,
        f64::NEG_INFINITY,
    );
    for p in positions.values() {
        if p.x < min_x {
            min_x = p.x;
        }
        if p.y < min_y {
            min_y = p.y;
        }
        if p.x > max_x {
            max_x = p.x;
        }
        if p.y > max_y {
            max_y = p.y;
        }
    }
    let cx = (min_x + max_x) / 2.0;
    let cy = (min_y + max_y) / 2.0;
    let radius = (max_x - min_x).max((max_y - min_y).max(40.0)) * 0.7 + 20.0;

    // graph-view.tsx:203-217 — missing in node order; `i` is the index
    // among the missing. Collected up front, so a duplicate id seeds at
    // two indices and the later `insert` overwrites, as JS `Map.set`.
    let missing: Vec<String> = node_ids
        .iter()
        .filter(|id| !positions.contains_key(id.as_str()))
        .cloned()
        .collect();
    let mut seeded = Vec::with_capacity(missing.len());
    for (i, id) in missing.iter().enumerate() {
        let h = seed_ring_hash(id);
        // ((h / 0xffffffff) * 2 * PI + i * 2.39996323) % (2 * PI),
        // left-associative exactly as written in TS.
        let angle = ((h as f64 / 4_294_967_295.0) * 2.0 * std::f64::consts::PI
            + i as f64 * 2.399_963_23)
            % (2.0 * std::f64::consts::PI);
        positions.insert(
            id.clone(),
            Position {
                x: cx + angle.cos() * radius,
                y: cy + angle.sin() * radius,
            },
        );
        seeded.push(id.clone());
    }
    seeded
}

/// The straggler ring's angle hash. TS (`graph-view.tsx:207-211`):
///
/// ```text
/// let h = 0x811c9dc5;
/// for (c…) { h ^= id.charCodeAt(c); h = (h * 0x01000193) >>> 0; }
/// ```
///
/// Two traps versus the mulberry32 seed in `question.rs`
/// (`seeded_random`, which uses `Math.imul`): this hash uses a plain
/// f64 `*` (NOT `Math.imul`, so products ≥ 2^53 round before the
/// `>>> 0` truncation — e.g. `"b"` hashes to 3876335076, not the
/// wrapping-multiply 3876335077), and there is no mulberry32 step —
/// the hash is scaled directly to `[0, 1)`. Ported with JS number
/// semantics: `^=` goes through ToInt32, the multiply is IEEE f64
/// (integer-valued here, so converting back via `u64` is exact), and
/// `>>> 0` is ToUint32.
fn seed_ring_hash(id: &str) -> u32 {
    let mut h: i32 = 0x811c_9dc5u32 as i32;
    for unit in id.encode_utf16() {
        h ^= unit as i32;
        let product = h as f64 * 16_777_619.0;
        h = js_to_uint32(product) as i32;
    }
    h as u32
}

/// JS `>>> 0` (ToUint32) for the integer-valued f64 products in
/// [`seed_ring_hash`]: the exact integer the f64 holds, mod 2^32.
/// Magnitudes here stay below 2^56, well inside `u64`.
fn js_to_uint32(x: f64) -> u32 {
    if x >= 0.0 {
        x as u64 as u32
    } else {
        0u32.wrapping_sub((-x) as u64 as u32)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pos(x: f64, y: f64) -> Position {
        Position { x, y }
    }

    fn close(actual: f64, expected: f64, label: &str) {
        // 1e-9 mirrors the TS ring test's tolerance
        // (graph-rename-labels.test.ts:105); it absorbs the ≤1 ulp
        // libm-vs-V8 cos/sin difference at these magnitudes.
        assert!(
            (actual - expected).abs() < 1e-9,
            "{label}: got {actual}, expected {expected}"
        );
    }

    // parity: graph-view.tsx:207-212; pinned against Node running the
    // TS snippet verbatim. The plain-`*` semantics differ from a
    // wrapping (Math.imul) FNV: "b" → 3876335076 (imul: …77),
    // "n_new" → 670536028 (imul: 586359668).
    #[test]
    fn ring_hash_matches_js_f64_multiply_semantics() {
        assert_eq!(seed_ring_hash(""), 2_166_136_261, "offset basis, no units");
        assert_eq!(seed_ring_hash("b"), 3_876_335_076);
        assert_eq!(seed_ring_hash("n_new"), 670_536_028);
        assert_eq!(seed_ring_hash("n_newer"), 187_816_010);
    }

    // parity: graph-rename-labels.test.ts:74-106 (same two known
    // positions, same two stragglers) — spec 04 §2.19.
    //
    // Arithmetic: bbox x∈[−100,100], y∈[0,40] → centre (0, 20);
    // radius = max(200, 40, 40)·0.7 + 20 = 160.
    // "n_new" (i=0): h=670536028 → angle = (670536028/4294967295)·2π
    //   = 0.9809392783895832 → (0 + cos·160, 20 + sin·160)
    //   = (88.99875726933732, 152.96323252882195).
    // "n_newer" (i=1): h=187816010 → base angle 0.2747594366687940…
    //   + 1·2.39996323 = 2.674722666668794 → (−142.87703336666402,
    //   92.01495217203977).
    #[test]
    fn stragglers_land_on_the_pinned_ring_spots() {
        let mut positions: HashMap<String, Position> = [
            ("n1".to_string(), pos(-100.0, 0.0)),
            ("n2".to_string(), pos(100.0, 40.0)),
        ]
        .into_iter()
        .collect();
        let nodes: Vec<String> = ["n1", "n2", "n_new", "n_newer"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        let seeded = seed_missing_node_positions(&nodes, &mut positions);
        assert_eq!(seeded, ["n_new", "n_newer"]);
        close(positions["n_new"].x, 88.99875726933732, "n_new.x");
        close(positions["n_new"].y, 152.96323252882195, "n_new.y");
        close(positions["n_newer"].x, -142.87703336666402, "n_newer.x");
        close(positions["n_newer"].y, 92.01495217203977, "n_newer.y");
        // On the 160-unit ring around (0, 20), as the TS test asserts.
        let p = positions["n_new"];
        let dist = (p.x - 0.0).hypot(p.y - 20.0);
        assert!((dist - 160.0).abs() < 1e-9, "ring radius, got {dist}");
    }

    // One known point: spans are 0, so the 40 floor drives the radius:
    // max(0, 0, 40)·0.7 + 20 = 48 around (10, 20).
    // "b" (i=0): h=3876335076 → angle = (h/4294967295)·2π
    //   = 5.670760665298166 → (10 + cos·48, 20 + sin·48)
    //   = (49.2763173501667, −7.592950103404931).
    #[test]
    fn single_known_point_gives_the_48_unit_floor_ring() {
        let mut positions: HashMap<String, Position> =
            [("a".to_string(), pos(10.0, 20.0))].into_iter().collect();
        let seeded =
            seed_missing_node_positions(&["a".to_string(), "b".to_string()], &mut positions);
        assert_eq!(seeded, ["b"]);
        close(positions["b"].x, 49.2763173501667, "b.x");
        close(positions["b"].y, -7.592950103404931, "b.y");
    }

    // Empty-string id: the hash loop never runs (h = offset basis), so
    // angle = (2166136261/4294967295)·2π = 3.1688798991108795; centre
    // (0, 0), radius 48 → (−47.98213085837716, −1.309625247759756).
    #[test]
    fn empty_id_uses_the_offset_basis_angle() {
        let mut positions: HashMap<String, Position> =
            [("a".to_string(), pos(0.0, 0.0))].into_iter().collect();
        seed_missing_node_positions(&["".to_string()], &mut positions);
        close(positions[""].x, -47.98213085837716, "empty.x");
        close(positions[""].y, -1.309625247759756, "empty.y");
    }

    // parity: graph-rename-labels.test.ts:77-86 — known entries are
    // untouched (bit-identical), only missing ids are added.
    #[test]
    fn known_positions_are_never_overwritten() {
        let mut positions: HashMap<String, Position> = [
            ("n1".to_string(), pos(-100.0, 0.0)),
            ("n2".to_string(), pos(100.0, 40.0)),
        ]
        .into_iter()
        .collect();
        let before: Vec<(String, u64, u64)> = positions
            .iter()
            .map(|(id, p)| (id.clone(), p.x.to_bits(), p.y.to_bits()))
            .collect();
        seed_missing_node_positions(
            &["n1", "n2", "n_new"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            &mut positions,
        );
        assert_eq!(positions.len(), 3);
        for (id, x, y) in before {
            let p = positions[&id];
            assert_eq!((p.x.to_bits(), p.y.to_bits()), (x, y), "{id} untouched");
        }
    }

    // parity: graph-rename-labels.test.ts:89-97 — same input, same
    // (bit-identical) output. HashMap iteration order cannot leak in:
    // the bbox min/max walk is order-independent.
    #[test]
    fn seeding_is_deterministic() {
        let run = || {
            let mut positions: HashMap<String, Position> = [
                ("n1".to_string(), pos(-100.0, 0.0)),
                ("n2".to_string(), pos(100.0, 40.0)),
                ("n3".to_string(), pos(0.0, -60.0)),
            ]
            .into_iter()
            .collect();
            seed_missing_node_positions(
                &["n1", "n2", "n3", "n_new", "n_newer", "zz"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect::<Vec<_>>(),
                &mut positions,
            );
            positions
        };
        let (a, b) = (run(), run());
        assert_eq!(a.len(), b.len());
        for (id, p) in &a {
            let q = b[id];
            assert_eq!(
                (p.x.to_bits(), p.y.to_bits()),
                (q.x.to_bits(), q.y.to_bits()),
                "{id} bit-identical"
            );
        }
    }

    // parity: graph-rename-labels.test.ts:108-119 — both early exits
    // return the map untouched (empty ledger is the bootstrap settle's
    // case, not this law's).
    #[test]
    fn early_exits_leave_the_map_untouched() {
        // All positioned.
        let mut positions: HashMap<String, Position> = [
            ("n1".to_string(), pos(-100.0, 0.0)),
            ("n2".to_string(), pos(100.0, 40.0)),
        ]
        .into_iter()
        .collect();
        let seeded =
            seed_missing_node_positions(&["n1".to_string(), "n2".to_string()], &mut positions);
        assert!(seeded.is_empty());
        assert_eq!(positions.len(), 2);

        // Empty ledger, non-empty node list: no seeding (bootstrap owns).
        let mut empty: HashMap<String, Position> = HashMap::new();
        let seeded = seed_missing_node_positions(&["only".to_string()], &mut empty);
        assert!(seeded.is_empty());
        assert!(empty.is_empty());

        // Empty node list against a non-empty ledger: nothing missing.
        let seeded = seed_missing_node_positions(&[], &mut positions);
        assert!(seeded.is_empty());
        assert_eq!(positions.len(), 2);
    }

    // TS Map semantics: a duplicated missing id is seeded at both
    // indices; the later (i=1) seed wins — so it lands where a single
    // straggler preceded by one other straggler lands.
    #[test]
    fn duplicate_missing_id_later_seed_wins() {
        let base = || -> HashMap<String, Position> {
            [
                ("n1".to_string(), pos(-100.0, 0.0)),
                ("n2".to_string(), pos(100.0, 40.0)),
            ]
            .into_iter()
            .collect()
        };
        let mut dup = base();
        let seeded = seed_missing_node_positions(
            &["n1", "n_dup", "n_dup"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            &mut dup,
        );
        assert_eq!(seeded, ["n_dup", "n_dup"]);
        assert_eq!(dup.len(), 3);

        let mut preceded = base();
        seed_missing_node_positions(
            &["n1", "filler", "n_dup"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            &mut preceded,
        );
        let (d, p) = (dup["n_dup"], preceded["n_dup"]);
        close(d.x, p.x, "dup.x == preceded.x");
        close(d.y, p.y, "dup.y == preceded.y");

        // …and differs from the i=0 seed of the same id alone.
        let mut alone = base();
        seed_missing_node_positions(
            &["n1", "n_dup"]
                .iter()
                .map(|s| s.to_string())
                .collect::<Vec<_>>(),
            &mut alone,
        );
        let a = alone["n_dup"];
        assert!(
            (a.x - d.x).abs() > 1.0 || (a.y - d.y).abs() > 1.0,
            "i=0 and i=1 seeds differ"
        );
    }
}
