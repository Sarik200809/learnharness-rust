# Mermaid GPUI replay spike — Batch C4 step 2 feasibility (spec 06 §3.3 item 2, cont.)

Date: 10 Dec 2026. Scratch: `/tmp/opencode/mermaid-gpui/` (`dump/` renders
payloads through `lh-ui-mermaid`, `out/` holds the raw JSON/SVG,
`analyze.py`/`analyze.out` the anatomy walk, `probe/` the GPUI construction
probe). Machine: `CARGO_BUILD_JOBS=2` everywhere; scratch targets cleaned
after use (tmpfs back to 4.3G free). Inputs: `spec/spikes/merman.md`,
`crates/lh-ui-mermaid/src/{lib,outcome,render,theme,prepare}.rs`,
`crates/lh-app/src/math_plugin.rs`, oracle `components/mermaid-render.ts` +
`components/md-blocks.tsx` + `components/session-overlay.tsx` +
`components/pan-zoom.ts`, gpui-pre 0.3.15 registry sources.

Question: can GPUI replay `lh-ui-mermaid`'s `RenderOutcome::Rendered`
(DrawList JSON `Value` or outlined-SVG string) directly — paths via
`PathBuilder`, text via `TextSystem::shape_line` in a `canvas` element —
and what does the outlined fallback cost via resvg?

**Verdict up front: yes.** DrawList v1 is a replay-shaped schema (explicit
coordinates, explicit RGBA paints, explicit font size/weight per text item,
math already flattened to filled glyph paths). A scratch probe parsed the
`Value`, built real gpui `Path`s for every path/rect/polygon item and every
arrowhead marker, constructed `canvas` elements whose prepaint shapes text
with `shape_line` and whose paint calls `window.paint_path` /
`ShapedLine::paint`, and rasterized the outlined mindmap through
resvg → `RenderImage` — all compiling and running with zero errors.
Dark/light geometry equivalence for DrawList (inferred-not-probed in
`merman.md:245-247`) is now **proven**. Two wrapper-side changes remove most
replay work: request `expand_markers(true)` (one line) and expose merman's
typed `DrawList` (already re-exported by the facade).

## 1. DrawList JSON anatomy (measured from wrapper output)

Payloads generated through `lh-ui-mermaid::render` (scratch `dump/`):
rich flowchart (4 nodes, styled node, click link), sequence (2 actors,
2 messages, note), TeX flowchart (`$$\frac{a}{b}$$`, `$$x^2+y^2$$`), CJK +
emoji flowchart, mindmap (outlined route). Compact sizes: flowchart
≈5.5kB JSON (15.8kB pretty), sequence ≈5.9kB, TeX flowchart ≈27kB compact
(expanded-markers variant; 83.9kB pretty unexpanded). The authoritative
schema is upstream `merman-render-core-0.12.3/src/paint_scene/draw_list.rs`
(verified field-by-field against emitted JSON; `schemaVersion: 1`,
`DRAW_LIST_SCHEMA_VERSION` at `:15`).

### Top level

| Field | Shape | Replay use |
|---|---|---|
| `schemaVersion` | `1` | gate; reject ≠1 to error card |
| `family` | string (`"flowchart"`, `"sequence"`, …) | diagnostics only |
| `viewport` | `{viewBox:{x,y,width,height}, width, height, canvas: DrawColor\|null}` | vb origin can be non-zero (sequence: `x=-50,y=-10`); `canvas:null` in all probes (classic themes transparent) — paint it if present, else container bg |
| `metadata` | `{title, description}` (nulls here) | a11y text if ever set |
| `markers[]` | see below, index-addressed | arrowheads |
| `groups[]` | `{id, role, effects, interaction, items[]}` in painter order | `role`: depth/node/edge/edge-label/cluster/note/activation/annotation (`draw_list.rs:163-180`); `interaction` nulled by wrapper (D94) |
| `edgeLayers` | `{clips: Vec<Option<DrawSurfaceClip>>, paths: Vec<Vec<…>>}` | empty in all probes; surface-contrast edge repaints (see §5) |

`effects` is `null` for 19/21 groups across probes; when present:
`{transform: {columns: [[f64;2];2], translation: [f64;2]} | null,
opacity: f64 | null, clip: DrawBox | null}` (`draw_list.rs:199-215`).
The 2 non-null cases are the TeX node's math groups carrying
`clip = glyph bbox` (e.g. `x:77.36,y:23,w:10.76,h:25.11` for the fraction) —
glyph paths lie inside it, so ignoring group clip is pixel-identical there.

### Items (`kind`, internally-tagged enum, `draw_list.rs:231-279`)

| kind | Fields (all explicit coordinates) | GPUI mapping |
|---|---|---|
| `rect` | `bounds{x,y,width,height}, radius, paint` | rounded-rect path (`move/line/arc_to` per corner; probe-proven) |
| `circle` | `center[2], radius, paint` | two `arc_to` halves |
| `ellipse` | `center[2], radii[2], paint` | two `arc_to` halves with elliptical radii |
| `polygon` | `points[[x,y]…], paint` | `move/line…/close` |
| `path` | `commands[], paint, startMarker: idx\|null, endMarker: idx\|null, clips?[]` | `PathBuilder` per command (below) |
| `windowedPath` | `{path: DrawPath, window:{frame, cutouts[], circleCutouts[], separateMarkers}}` | paint shaft, ignore window (no GPUI clip/cutout primitive; §5) |
| `text` | `text, position[2], dy, anchor, baseline, style, reservedBounds?` | shaped run (§3) |
| `textRuns` | `runs[{text,position,dy}], anchor, baseline, style, textLength?, reservedBounds?` | one shaped line per run |

**Path commands** (`draw_list.rs:356-398`, tag `op`): `moveTo{end}`,
`lineTo{end}`, `quadTo{control,end}`, `cubicTo{control1,control2,end}`,
`arcTo{radii,xAxisRotationDeg,largeArc,clockwise,end}`, `close` — a 1:1 map
onto gpui-pre 0.3.15 `PathBuilder::move_to/line_to/curve_to(π quad)/
cubic_bezier_to/arc_to/close` (`path_builder.rs:166-241`). Measured census
over the 4 DrawList payloads (19 path items): `moveTo` 21, `lineTo` 67,
`quadTo` 258, `close` 9, `cubicTo`/`arcTo` 0 in these samples (schema +
builder support both; math glyphs arrive pre-flattened to quadTo-heavy
filled paths, e.g. 41 quadTo + 3 lineTo + 2 close in 48 commands).
**There is no `curveBasis` at replay time** — merman bakes edge curves into
commands (flowchart recipe pins `curve: linear`, so flowchart edges are
pure `lineTo` polylines in probes).

**Paint** (`draw_list.rs:283-306`): `{fill: DrawColor|null,
stroke: {color, width, dash: [f64;2]|null, lineCap?, lineJoin?} | null}`.
Colors are explicit RGBA with RGB channels in **0..=255 floats** and alpha
0..=1 (`draw_list.rs:55-66`) — e.g. styled node fill `{red:68,green:85,
blue:102}` = `#445566`, label bg `{204,204,204,alpha:0.5}`. Conversion to
gpui `Rgba{r/255,…} → Hsla` is exact. `lineCap`/`lineJoin` omitted when
butt/miter; `PathBuilder::stroke(widthPage).with_style(PathStyle::Stroke(
StrokeOptions{line_cap,line_join,…}))` + `dash_array(&[px,px])`
(`path_builder.rs:126-164`) cover the rest. Fill and stroke are independent:
probe builds up to two `Path`s per item (fill-style + stroke-style) and
paints both. Dash was `null` in every probe item (schema-supported).

**Markers** (`draw_list.rs:124-158`): `{viewBox?, reference[2], width,
height, units: userSpaceOnUse|strokeWidth, orient: auto|auto-start-reverse|
angle(deg), roundStroke, commands[], paint, extraParts?, overflowVisible?}`,
referenced by index from path `startMarker`/`endMarker`. Replay placement
is fully specified upstream (`expand_markers.rs:391-485`): uniform
`min(w/vbw,h/vbh)` view scale, reference-point anchoring at the endpoint,
rotation from endpoint tangent (line/quad/cubic derivatives; start-marker
`auto-start-reverse` flips 180°), `strokeWidth` units multiply by stroke
width, marker stroke width/dash rescaled. The probe implemented this
(~90 LOC) and placed 8/4/4 marker paths for flowchart/sequence/TeX with
0 failures — but see §6: the wrapper can ask merman to bake this instead.

**Text** (`draw_list.rs:460-559`): `style = {families: [{kind:"named",name}
| {kind:"generic",name}…], size, weight? (omitted = 400), style:
normal|italic|oblique, fill: DrawColor}`. Measured: flowchart items
`size:14.0`, families `[Recursive Variable, arial, sans-serif]`; sequence
`size:16.0`, `[trebuchet ms, verdana, arial, sans-serif]`; all weights 400
in probes (schema 100..=900). Anchors: `start|middle|end`; baselines:
`alphabetic|central|middle`. **Text extents are not in the payload**:
`reservedBounds` is the layout reservation, not a tight box — flowchart
node labels all reserve `120×17` (the min node width) regardless of string,
sequence actor labels reserve the whole actor box. Replay must shape the
string itself and anchor at `position` (see §3); it cannot recover merman's
measured widths, and GPUI-shaped widths will differ from merman's measurer
by font-metric deltas (anchoring is center-based, so drift shows as
slight over/underflow inside fixed node boxes, never as position shift).

Compact size note: `textLength` (fit glyphs+spacing to a target length,
`draw_list.rs:489-490`) was `null` in all probe items.

## 2. Compile probe (the gate)

Scratch crate `probe/` (`gpui-pre = "=0.3.15"` exact + `lh-ui-mermaid` path
dep + `merman =0.12.0` + `resvg/usvg =0.49.0` + `image`), `CARGO_BUILD_JOBS=2`,
`CARGO_INCREMENTAL=0`, profile.dev `debug=0` (deliberate: tmpfs budget).

| Step | Result |
|---|---|
| `cargo check` (clean, deps + probe) | **57.6s** wall; `target/` **535M** |
| `cargo build` (dev link) | **81s** wall (incremental on checked deps); binary **213M** (dev, `debug=0`, unstripped); target peaks **2.0G** (cleaned after) |
| Probe run (no window) | **0.12s**, exit 0 |
| `dump/` release build (merman only, for payloads) | 255s; target 773M (cleaned) |

Notes: `test-support` feature was dropped — it pulls
`gpui-pre-bench-metrics`, absent from the offline registry cache (the
workspace lock never enables it). Shaping is therefore proven at
construction level (prepaint closure type-checks against the real
`WindowTextSystem::shape_line` signature) plus gpui-pre's own shaping
tests, not by a headless `#[gpui::test]` run. That matches the spike gate
(runtime visual run not required); a windowed smoke run remains for the
integration task.

Probe runtime proof (eager `PathBuilder::build()` over parsed `Value`,
no window/context needed — `Path` is plain data):

| Diagram | items | paths built ok / err | marker paths placed | groups w/ clip | windowedPath | edgeLayer rows |
|---|---|---|---|---|---|---|
| flowchart | 16 | 14 / 0 | 8 (4 edges × fill+stroke) | 0 | 0 | 0 |
| sequence | 16 | 14 / 0 | 4 | 0 | 0 | 0 |
| TeX flowchart | 15 | 16 / 0 | 4 | 2 (math) | 0 | 0 |

Expanded-markers comparison (same prepared sources through merman directly
with `.with_expand_markers(true)`): `markers=0` in all three;
path-item counts flowchart 4→8 (4 shafts + 4 baked heads), sequence 2→6,
TeX 2→11 (incl. glyph paths); compact bytes 8208 / 7314 / 27445.
`DrawListOptions::default` leaves `expand_markers=false`
(`draw_list.rs:19-22`, derive Default), and `lh-ui-mermaid`'s request
(`render.rs:95-97`) only sets the math fallback — so today's payloads carry
separate markers. One added `.with_expand_markers(true)` in the wrapper
deletes the replay-side marker placer entirely and also bakes
surface-contrast edge overlays into ordinary paths
(`expand_markers.rs:651` doc: "endpoint markers and surface-contrast
overlays").

Element construction proven in the same probe: `mermaid_element()` returns
`div().child(canvas(prepaint, paint).w(px(dw)).h(px(dh)))` with
`dw = min(available, holder_em × prose_size)`,
`dh = dw × vb.height/vb.width`; prepaint shapes each text item and builds
paths in bounds coordinates; paint issues `window.paint_path(path, hsla)`
(`window.rs:5252`) and `ShapedLine::paint(origin, line_height,
TextAlign::Left, None, …)` (`text_system/line.rs:106-122`). Holder numbers
match oracle arithmetic: `holder_em = viewBoxWidth/16`
(`md-blocks.tsx:166,185`; wrapper `outcome.rs:78-90`), e.g. flowchart
897.44/16 = 56.09em, sequence 580/16 = 36.25em (vb.x=-50 correctly ignored,
same as oracle `chartSize` reading viewBox w/h, `session-overlay.tsx:57-63`).

## 3. Text fidelity plan (what replay must interpret)

Placement semantics decoded from payloads (position is pre-`dy` anchor):
`y_anchor = position[1] + dy`, then by baseline:
`alphabetic` → that y **is** the baseline (flowchart: pos y 83 + dy 14 =
baseline 97, text box 83..100 inside node 66..117 ✓);
`central`/`middle` → that y is the vertical center line (sequence actor:
pos [305,32.5] dy 0 = center of the 65-tall actor box ✓; sequence message:
80+16=96 is the middle line, arrow at 111 ✓). GPUI paint takes a line-box
origin: with `line_height = ascent+descent` (padding 0,
`line.rs:547-548`), `origin.y = baseline_y − ascent`, where
`baseline_y = y_anchor` (alphabetic) or `y_anchor + (ascent−descent)/2`
(central/middle, ±~1–2px at 16px vs SVG's exact middle baseline — the one
approximation in text placement). X by anchor against shaped width:
start → `pos.x`, middle → `pos.x − width/2`, end → `pos.x − width`
(probe-proven arithmetic; `ShapedLine::width()` is pub via `LineLayout`).

Font mapping to gpui `Font` (`text_system.rs:1149-1199`): family = first
`named` entry (generic-only stacks → `.SystemUIFont`, gpui's system font),
`fallbacks = FontFallbacks::from_fonts(rest of named stack)`,
`weight = FontWeight(weight.unwrap_or(400))`, `style → FontStyle`.
One `TextRun{len, font, color: style.fill}` per shaped line
(`shape_line(text, px(size × scale), &[run], force_width)` panics on
`\n` in debug — split lines first; DrawList items are single-line in
probes). **Size is per-item `style.size` × holder scale, not 16**:
flowchart glyphs are 14 units in the payload despite the wrapper's
`fontSize: 16` pin (classic flowchart theme), sequence is 16. The holder
divisor stays 16 per oracle; do not "fix" glyph size to 16 at replay
(that would break merman's layout fit) — see deviation suggestion below.
`textLength`, when present, maps to `shape_line`'s `force_width`
(`line_layout.rs:737-789` proportionally repositions glyphs to the target
width) — GPUI can do the squeeze; probe items all had it null.

Font-family choice: oracle pele measures with the **live prose stack**
post-mount (`mermaid-render.ts:120-131,161-163` `resolvedChartFont`), so
the GPUI layer should put the prose family first (from its theme snapshot,
the `math_plugin.rs` pattern) and merman's named stack after it as
fallbacks. Merman's own names (`Recursive Variable`, `trebuchet ms`) will
usually miss on user machines and fall through anyway; prose-first matches
oracle intent and keeps diagram text visually consistent with prose.

CJK/emoji: DrawList text is raw UTF-8 (verified: `漢字漢字 🎉 emoji`,
`日本語テスト`, `한국어 텍스트` items with correct positions). GPUI shaping
resolves missing glyphs through platform fallback fonts (the same mechanism
gpui-base prose relies on) — route unaffected by Cousine. **The outlined
route is Latin-only**: bundled fonts are Cousine Regular/Bold/Italic
(`merman-export lib.rs:77-86`); direct cmap parse of the shipped
`Cousine-Regular.ttf` (format-4 subtable) covers `A`, `é` but **not**
中 U+4E2D, 心 U+5FC3, 漢 U+6F6F22… U+6F22, あ U+3042, 한 U+D55C or 🎉
U+1F389. A CJK mindmap still outlines/rasterizes (probe: 28 paths,
69,095 nonzero px @2×) but CJK/emoji glyphs can only be `.notdef` outlines
— a mindmap/block/sankey with CJK labels will show tofu boxes on the
outlined route while the same labels are perfect on DrawList families.
Mitigation options for the integration task: enable merman `system-fonts`
in the outlined renderer (scene-font discovery at startup; binary/runtime
cost to measure), or accept + document (see §6/§7).

## 4. Dark/light geometry — proven for DrawList (spike caveat closed)

`merman.md:245-247` left DrawList dark-geometry "inferred, not probed".
Probed via wrapper theme switch (`MermaidTheme` light `#ffffff/#ececff/#333`
vs dark `#212121/#2d2d2d/#fff` tokens, same sources):

- flowchart: viewBox **897.44×183 identical**; full-payload leaf diff =
  39 leaves, **all** in `paint` color channels (`red/green/blue/...`),
  **0 non-color diffs**.
- sequence: viewBox **580×312 identical**; 18 differing leaves, all color,
  **0 non-color diffs**.
- mindmap (outlined): byte length identical (15,759), payloads identical
  after hex-color normalization; only fg-colored glyph paths change
  (`#333333`→`#ffffff` ×5/×6).

So classic-theme re-tint never moves geometry on either route; theme switch
= re-render with new token snapshot (wrapper cache key already includes
theme, `theme.rs:83-98`) or, equivalently, repaint with remapped paints.
Native presets still jump (spike) — wrapper never maps house themes there.

## 5. Risks / schema corners replay must tolerate

- **Clips have no GPUI primitive.** `DrawPath.clips`, group `effects.clip`,
  marker viewport clips, `windowedPath` cutouts, and `edgeLayers` surface
  clips all assume a clip path. gpui canvas/`paint_path` exposes only the
  element content-mask (rectangular, from ancestors). Probe stance:
  ignore clips (counted: 2 math groups, 0 windowed, 0 edge rows in corpus
  probes). Consequences: math groups — glyphs inside bbox, no visual
  change. `windowedPath` (ER hollow rings, caption cutouts) — shafts paint
  through cutouts (visible artifact, wrong-but-readable). `edgeLayers`
  repaints — skipping leaves base-stroke color across containers
  (contrast artifact only). With `expand_markers(true)` the edge overlays
  bake into paths **but keep their clips**, so the artifact class shrinks
  to windowed/clipped shafts. Families hitting windowedPath heavily may
  prefer the outlined route; decide per-family during integration with a
  corpus visual pass (not in this spike's scope).
- **Group affine transforms** (`effects.transform`): paths can apply the
  matrix per-point (probe does); shaped text cannot rotate/scale glyphs —
  probe transforms the anchor point only. Rotation groups with text are
  the known-lossy corner (rare; transforms were null in all probes).
- **Text width divergence** (§1): merman layout measurer ≠ GPUI shaping
  with prose font. Worst case: long CJK label in a compact-family node
  whose box was sized by merman's measurer — text paints wider than the
  box (no clip, so it overflows visibly over the edge line rather than
  truncating). Oracle pele had the same class of risk inverted (it
  measured with the real font, so boxes fit). Accept + measure in
  integration corpus; no re-layout is possible post-hoc.
- **Multi-line text**: `shape_line` debug-asserts no `\n`
  (`text_system.rs:693`); split per line (probe takes first line — replay
  must paint all lines with per-line `position`/`dy`, which the schema
  provides per run/item).
- `textLength` + `force_width` (§3) and `arcTo` sweep/rotation edge cases
  (lyon handles SVG arc conversion; probe passes flags through) are
  compile-proven, not corpus-proven — no probe payload exercised them.

## 6. Outlined fallback consumption (route C cost)

`resvg 0.49.0` + `usvg 0.49.0` are **already in the tree**: direct deps of
`lh-media` (`crates/lh-media/Cargo.toml:22-23`, pinned `=0.49.0` to share
gpui-component's usvg) and transitive via gpui-component/gpui-fast in
`Cargo.lock`. Adding `resvg = "=0.49.0"`, `usvg = "=0.49.0"` to `lh-app`
introduces **zero new versions**. Probe rasterized the mindmap outlined SVG
(15,759B) at 2× → 701×507 pixmap, 84,488 nonzero-alpha px (of 355,407),
wrapped as `RenderImage::new(vec![image::Frame::new(rgba)])` — the exact
math-plugin construction (`math_plugin.rs:280-290`).

Differences from `lh-media::render_svg` (`svg.rs:371-419`): that path fills
**white opaque**, encodes PNG, and provider-safe-flattens — wrong for UI
mermaid. The UI variant needs: transparent pixmap (no fill), skip the PNG
round-trip (`pixmap.data()` direct), and the same R↔B swap math does
(GPUI frames are BGRA, tiny-skia data is RGBA-premultiplied,
`math_plugin.rs:282-287`). Premultiplied-vs-straight at AA edges is a
sub-pixel cosmetic delta on mostly-opaque glyph fills; note it, don't
un-premultiply unless a visual pass complains. Cache: reuse the math
`RasterCache` shape keyed on `(svg_hash, vb_size, scale_bucket)` where
scale bucket = holder-scale × DPR — because route C is raster, pan/zoom
overlay (§7) needs per-bucket re-raster (or accept softness at high zoom).

Coverage argument for C: it is the **only** route for mindmap/block/sankey
(no compact renderer, `merman.md:93-94`) — needed regardless; the question
is only whether it should also be the universal route (it should not: §8).

## 7. Pan/zoom overlay + holder scaling (feasibility note)

Oracle contract (shared session stage): fit zoom
`clamp(min((vw−16)/bw,(vh−16)/bh), 0.02, 1.5)` (`FIT_PAD=16`,
`FIT_ZOOM_MAX=1.5`, floor 0.02), ceiling `ZOOM_MAX=4`, wheel factor
`exp(−dy·0.0015)` (line-mode dy ×16), zoom-to-cursor, pan locked at floor
(re-fit+recenter), step buttons ×/÷1.25, 180ms transform settle
(`pan-zoom.ts:13-55`, `session-overlay.tsx:164-233`, spec 06 §2.10).

GPUI primitives all exist in gpui-pre 0.3.15: `div().on_scroll_wheel`
(`div.rs:401-406`, `ScrollEvent` delta), `on_mouse_down/move/up` drag pan
(`div.rs:126,303`), `overflow_x/y_scroll` scroll containers (the C2 block
math precedent, `math_plugin.rs:443-447`). Two implementation shapes:
(a) canvas sized `vb × zoom` inside an overflow-scroll div (scrollbars do
pan; wheel handler intercepts for zoom-to-cursor and adjusts scroll
offsets) — simplest, reuses block-math idiom; (b) fixed-size canvas +
`Viewport{zoom,x,y}` state repainting the transform in prepaint (probe's
`Xf` is exactly this; crisper wheel feel, no scrollbar). Route A makes
both crisp at any zoom (vector repaint per frame; path rebuild per frame
is the cost — cache built `Path`s keyed by bounds size if profiling
demands). Route C pixmaps go soft above their raster scale — bucket by
zoom or re-raster on settle. This stage is shared with plan popup and
figure/image focus (spec 06 §2.10/§3.3#2 "shared cache with the pan/zoom
focus overlay"), so build it once there, not in the mermaid plugin.

Holder scaling in the inline block is already specified by the wrapper
(`holder_em()`, §2); GPUI side multiplies by prose size from the theme
snapshot (math `MathThemeSnapshot` pattern) — no wrapper change needed.

## 8. Route ranking + effort

| Route | What | Coverage | Text | Zoom/DPR | Effort |
|---|---|---|---|---|---|
| **A. DrawList-direct canvas** (recommended primary) | typed parse → `PathBuilder` paths + `shape_line` text in `canvas` | all compact families (flow/seq/class/state/ER/gantt/pie/… per spike matrix) + TeX glyph paths | GPUI fonts: prose-first mapping, CJK/emoji ✓ crisp | vector, any zoom free | parse+replay ≈550 LOC + tests ≈200 LOC; **2–4 days** (less with §6 typed API + expanded markers: −150 LOC) |
| **B. DrawList → SVG-string → resvg** | re-serialize items as SVG, rasterize | same families as A | needs `<text>` + fontdb in resvg; loses shaped-run fidelity | raster buckets | strictly dominated by A (extra serialize/parse, fontdb burden); **do not build** |
| **C. Always-outlined → resvg pixmap** (fallback, as wrapper routes today) | `outlined_svg` → transparent pixmap → `RenderImage`, math-style LRU | **all** families incl. mindmap/block/sankey | Cousine glyphs; **CJK/emoji = .notdef** (§3) | raster; needs scale buckets for overlay | ≈150–250 LOC reusing math cache shape; **0.5–1 day** |

Recommendation: **A primary + C fallback** — i.e. keep the wrapper's
current routing (`render.rs:98-108`) and implement both consumers in the
GPUI layer. C alone would silently break CJK/emoji labels on every family
and freeze text to Cousine metrics; A alone leaves mindmap/block/sankey
blank. B buys nothing A doesn't do better.

## 9. `lh-ui-mermaid` API gaps (recommendations, no code changed here)

1. **Typed DrawList instead of (or alongside) `Value`.** `outcome.rs:62`
   exposes `draw_list: Option<serde_json::Value>`; the probe's parse layer
   (~250 LOC of accessor plumbing) is the cost. The merman facade already
   re-exports the whole typed schema (`merman::draw_list::*`,
   `merman-0.12.0/src/lib.rs:168`; `DrawList::from_json` validates
   schema/geometry/refs, `draw_list.rs:622`). Recommendation: add
   `draw_list_typed: Option<merman::draw_list::DrawList>` to
   `RenderedDiagram` (parsed once in `draw_list_outcome`, kept next to the
   `Value` for back-compat/cache-key stability). Zero new schema code
   upstream; replay then matches exhaustively on `DrawItem`.
2. **`expand_markers` not requested.** `render.rs:95-97` sets only the math
   fallback on `default_draw_list_request()`. Add `.with_expand_markers(true)`
   (verified §2: markers=0, overlays baked, comparable bytes). Saves the
   replay marker placer and the edge-layer skip. Interaction nulling still
   applies per group (bake happens inside merman before wrapper nulling —
   verify nulling still sees group `interaction` post-bake; it does, bake
   preserves groups).
3. **Outlined CJK gap is a wrapper decision.** The bundled-Cousine context
   (`render.rs:47-52`) cannot outline CJK/emoji (§3). Options: merman
   `system-fonts` feature + system discovery at startup, or accept. Needs
   owner call — flagged, not decided here.
4. **No prose context on the outcome** — correct by design (headless
   crate): GPUI layer supplies prose family/size via theme snapshot like
   math (`math_plugin.rs:59-105`). No change requested; noted so the
   integration doesn't look for it in `RenderContext` (whose `font_size`
   is the chart pin, `theme.rs:119-137`).

## 10. Suggested deviation lines (for `spec/parity-deviations.md`; not edited here)

- Mermaid text metrics: TS pele measures labels with the live prose font
  (post-mount) so boxes fit glyphs → Rust layout sizes boxes with
  merman's measurer; GPUI re-shapes with the prose font at paint, anchored
  center at merman's position. Why: headless layout precedes UI shaping.
  Effect: occasional glyph over/underflow inside fixed boxes (no clip);
  measure in integration corpus.
- Flowchart glyph size: TS pele sizes chart text relative to pinned 16px
  → merman classic flowchart DrawList text is 14 units (sequence is 16);
  holder divisor remains 16 (`em = vbWidth/16`) so block scale matches,
  glyphs render ~12% smaller relative to their boxes than pele's. Why:
  classic theme's internal default; wrapper pin does not reach it.
  Measured: `style.size=14.0` on all flowchart probe items.
- Mermaid clips: TS pele/SVG clips windowed shafts, surface overlays and
  marker viewports in the browser → GPUI canvas has no clip-path primitive;
  replay paints shafts unclipped (math groups unaffected — glyphs inside
  clip bbox; ER cutouts/surface contrasts may differ). Why: gpui-pre
  paint API (§5). Measured exposure in probes: 2 math clips, 0 windowed.
- Outlined-route scripts: TS pele renders CJK/emoji labels via OS fonts →
  Rust outlined route outlines with bundled Cousine (Latin/Greek/Cyrillic
  cmap only, verified) so CJK/emoji on mindmap/block/sankey outline as
  .notdef. Why: bundled-font context; DrawList families unaffected.
  (Or the system-fonts fix in §9.3 if owner prefers no deviation.)

## Caveats

- No windowed visual diff was run (gate scope: construction-level proof).
  Baseline `central`/`middle` offset (±1–2px), text width divergence, and
  clip-artifact visibility all need one visual pass in the integration
  task — ideally screenshot checks against the math plugin's windowed run.
- `arcTo`/`cubicTo`/`textLength`/dashed strokes are compile-proven but no
  probe payload exercised them; first corpus diagram that does should be
  added to the integration test set.
- Probe `endpoints()` tangent for `cubicTo` start and `arcTo` uses chord
  approximation (merman's expander computes true derivatives,
  `expand_markers.rs:623-655`) — moot if §9.2 is adopted.
- Reproduce: `CARGO_BUILD_JOBS=2 cargo run --release --offline
  --manifest-path /tmp/opencode/mermaid-gpui/dump/Cargo.toml` (payloads →
  `out/`), `python3 /tmp/opencode/mermaid-gpui/analyze.py`,
  `CARGO_BUILD_JOBS=2 cargo build --offline --manifest-path
  /tmp/opencode/mermaid-gpui/probe/Cargo.toml && target/debug/mermaid-gpui-probe`.
