# Math GPUI spike: ratex-gpui 0.4.2 + InlineElement baseline alignment — Batch C2 step 2

Date: 10 Dec 2026. Scratch: `/tmp/opencode/math-gpui/` (`probe/`, `numbers/`,
logs; targets deleted after recording — `/tmp` is a shared tmpfs). Machine:
16-core Linux, `CARGO_BUILD_JOBS=2`. Wayland/X11/xkbcommon/fontconfig dev
headers all present (`pkg-config` ok). `/` disk 24G free; `/tmp` tmpfs is the
binding constraint (see §Compile probe).

Question (spec 06 §3.3 item 1.2, `spec/06-ui-design.md:1611`): inline
`InlineElement` baseline alignment inside `TextView` paragraphs across
`proseFontSize` 12..=24px without line-height jitter, horizontal scroll on
wide display math, and the `calc(100%+0.4em)` cap in option labels
(spec 06 §2.10:1131). Inputs: `spec/spikes/math.md` (C1: RaTeX as-is;
heights/depth per formula from `DisplayList`) and C2 step 1
`crates/lh-ui-math` (`Rendered|Literal`, em metrics, LRU).

Locked stack verified in repo `Cargo.lock`: `gpui-kit 0.12.0`,
`gpui-base 0.12.0`, `gpui-component 0.12.0`, `gpui-pre 0.3.15`
(`Cargo.lock:2329,2372,2755,2787`); `lh-app` depends only on `gpui-kit 0.12`
(`crates/lh-app/Cargo.toml:14`) and renders math as literal text (deviation
G10).

## Verdict up front

- **TextView hook exists natively — no hand-composed `ShapedLine` needed.**
  `MarkdownPlugin` (inline + block) in gpui-base 0.12 claims mdast
  `InlineMath`/`Math` nodes and renders them as `InlineElement`s with an
  explicit baseline. lh-app's current `TextView::markdown(..)` (gpui-component
  compat wrapper) exposes `.plugin(..)` / `.markdown_extensions(..)`
  directly.
- **ratex-gpui 0.4.2 compiles against the locked stack but is not adoptable
  as-is for transcript math**: it always lays out in display style (inline
  fractions get display metrics), exposes only a padded total size (no
  height/depth split for baseline), and its grayscale recolor makes
  `\textcolor{red}{…}` invisible. Its one useful shape — PNG raster →
  `RenderImage` — is reproduced cheaply over `lh-ui-math` + `ratex-render`.
- **Recommended route B: hand-rolled `MarkdownPlugin` (inline + block) over
  `lh-ui-math` metrics/DisplayList + `ratex-render` PNG cache.** Baseline
  mapping is exact: `baseline_px = height_em × font_size` (details §Baseline
  mapping). No hard blockers; option-label cap needs a dedicated-plugin
  width parameter (plugin render context carries no container width).

## API findings (sources, file:line)

Registry root below: `~/.cargo/registry/src/index.crates.io-*/`.

### ratex-gpui 0.4.2

- Manifest (`ratex-gpui-0.4.2/Cargo.toml`): deps `gpui-pre` version `"0.3"`
  (`:55-57`, package-renamed `gpui`), `image 0.25`, `ratex-layout/parser/
  render/svg 0.1`; `ratex-render`+`ratex-svg` with `embed-fonts` (`:68-74`)
  → KaTeX fonts embedded via `ratex-katex-fonts`, no system font dir needed.
  Features: `default = ["editor"]`, `editor = []` (`:42-44`).
- Display path (`src/render.rs`): `render_latex(latex, font_size, dpr,
  color) -> Option<Rendered>` (`:38-52`) and `render_row` via the editor
  model (`:31-33`), plus PNG/SVG byte helpers (`:87-114`). It parses, lays
  out with `LayoutOptions::default()` (`:58,89,103`), rasterizes through
  `ratex_render::render_to_png` (`:66`), decodes the PNG back (`:67`), and
  builds a `gpui::RenderImage` (`:48`). Doc comment admits the PNG
  round-trip (`:3-8`: "RaTeX only exposes a PNG encoder (not the raw
  pixmap)"). No caching anywhere in the crate — every call re-rasterizes.
- **No height/depth split.** `Rendered { image, width, height }` (`:23-27`)
  is the padded pixel size (`PAD = 8.0` logical px each side, `:20`; logical
  size = png_px/dpr, `:49-50`). Baseline cannot be derived from it alone.
- **Always display style.** `LayoutOptions::default().style =
  MathStyle::Display` (`ratex-layout-0.1.16/src/layout_options.rs:34`), and
  every ratex-gpui entry point uses `default()` — there is no mode
  parameter. Inline `\frac{a}{b}` through ratex-gpui gets display metrics
  (total 1.794em + 16px pad = 45.0 logical px at 16px font) instead of the
  correct text-style 1.040em (16.6px) — §Numbers.
- **Grayscale recolor bug for colored math.** Raster is black-on-white;
  alpha is derived as `255 - px[0]` (red channel assumed luminance,
  `render.rs:76`), then every pixel is repainted in the single host color
  (`:77-80`). But `DisplayItem`s carry per-item colors (empirically:
  `\textcolor{red}{x}` → `GlyphPath{…, color: Color{r:1.0,g:0.0,b:0.0}}`).
  A pure-red glyph has R=255 → alpha 0 → **invisible**; blue (R=0) paints
  fully in the host color. KaTeX oracle renders these colors.
- Editor feature (default): MathQuill-style structural editor
  (`src/lib.rs:6-10`); compiles against gpui-pre 0.3.15 (§Compile probe)
  but is dead weight for a read-only transcript — use
  `default-features = false` if ever depended on.

### InlineElement contract (gpui-base 0.12.0)

- `InlineElement::new(element).with_baseline(Pixels)` —
  `src/text/inline_element.rs:8-27`. Baseline = "distance from the top edge
  to the alphabetic baseline, in logical pixels" (`:21`); default (None)
  aligns the box bottom with the surrounding text's descent (`:22`).
- Measurement (`src/text/inline_object.rs:53-105`): the element is laid out
  as root at `MaxContent` (`:87-91`); explicit baseline is taken verbatim
  (`:94-97`); validity requires finite size, `0 < w,h`, `0 ≤ baseline ≤
  height` (`:26-37`) — **an invalid baseline silently discards the element
  to a shaped-text fallback** (`:99-103`, tested `:494-514`). Guard at the
  call site (clamp/finite-check) is mandatory.
- Line placement (`src/text/inline_flow.rs`): body baseline is centered in
  the line box via `centered_baseline` (`:2264-2266`, using positive
  `ShapedLine` descent, explicitly not the signed `FontMetrics::descent`
  of `TextSystem::baseline_offset`, `:2260-2263`). Object fragments grow
  the line by `line_ascent = max(…, metrics.baseline)`,
  `line_descent = max(…, height − baseline)` (`:1198-1199`), and paint at
  `y + line_ascent − baseline` (`:1255`) — alphabetic baselines coincide
  **by construction** at any font size. Upstream test
  `atomic_objects_wrap_and_share_a_baseline_at_multiple_font_sizes`
  (`:2467`) asserts exactly this at 16/24/32px.
- `fit_text` scales only the plain-text fallback; custom elements keep
  their intrinsic size when the line is too narrow (`inline_object.rs:
  107-122`). Inline math therefore wraps atomically to the next line,
  never shrinks, never scrolls internally.
- `InlineRenderContext` (`inline_element.rs:33-74`) exposes only
  `text_style`, `font_size`, `line_height`, `rem_size` — **no container
  width**. This is the root of the option-label cap problem (§Wide/cap).
- Render cadence: the inline flow rebuilds items every frame
  (`markdown_ext.rs:169-171`); `render_inline` doc says "Read prepared
  resources here; start asynchronous work outside rendering"
  (`markdown_ext.rs:41-42`). A cache hit must be an `Arc` clone; rasterize
  on miss only (or pre-warm at parse time, §Route B).

### TextView / MarkdownPlugin hooks (gpui-base + gpui-component 0.12.0)

- Trait `MarkdownPlugin` (`markdown_ext.rs:48-78`): `name`, `parse` (mdast
  → `MarkdownNode`, background-safe, no Window/App, `:25-29`), `render`
  (block), `render_inline` (default wraps `render`). Not dyn-compatible
  (`render` returns `impl IntoElement`, `:63`) — register concrete types.
- Registration: `MarkdownExtensions::plugin` splits by `is_block()`
  (`:385-414`); base `TextView::plugin` merges into existing extensions
  (`text_view.rs:289-299`), so inline + block plugins compose by chaining.
  gpui-component re-exports the whole surface
  (`gpui-component-0.12.0/src/text/mod.rs:11-15`) and its compat `TextView`
  (the type lh-app constructs) forwards `.plugin()`/`.markdown_extensions()`
  (`compat.rs:227-265`, blanket `TextViewPlugin` impl `:453-466`).
- Math constructs are parsed by default: `math_text` **and** `math_flow`
  both on (`markdown_ext.rs:475-479`, with the comment explaining why both
  are required). Unclaimed `InlineMath` stays literal source text
  (`format/markdown.rs:1122-1135` — the "$5 and $10" prose guard) and
  unclaimed `Math` becomes a code block (`:1462-1468`), so claiming nodes
  is purely additive. `flatten_unclaimed_math` (`:101-131`) re-parses
  unclaimed spans as prose when they contain markup.
- Node payload: `MarkdownNode::new(name, data: Arc<dyn Any>)` +
  `.text(..)`/`.markdown(..)` (`markdown_ext.rs:122-224`) — store
  `Arc<RenderedMath>`/metrics from `lh-ui-math` at parse; `text` controls
  copy/selection source (`:141-154`), so set it to the `$tex$` source
  (oracle `data-tex` parity). Upstream's own plugin test wires
  `Node::InlineMath` → `InlineElement::new(img(..)).with_baseline(..)`
  (`text_view.rs:1466-1475`) — the exact shape route B needs.
- gpui-pre text system (prior agent's locations verified):
  `WindowTextSystem::shape_line` at `gpui-pre-0.3.15/src/text_system.rs:
  683-722`; `TextSystem::ascent/descent` `:478-486`; signed-descent
  `baseline_offset` `:489-499`. Route B needs none of these directly —
  gpui-base's inline flow does the shaping; they matter only for the
  fallback analysis in §Baseline mapping.

### ratex-render 0.1.16 (route B rasterizer)

- Only `render_to_png(&DisplayList, &RenderOptions) -> Result<Vec<u8>,
  String>` is public (`src/lib.rs:3`); internally it paints a tiny-skia
  `Pixmap` (`renderer.rs:39-60`) — **no pixmap accessor**, hence PNG
  encode→decode round-trip in any GPUI route (ratex-gpui `render.rs:3-8`
  says the same).
- `RenderOptions { font_size, padding, background_color, font_dir,
  device_pixel_ratio }` (`renderer.rs:15-25`); padding 0 + transparent
  background (`Color` alpha 0) gives a tight, theme-blending raster with
  per-item colors intact (`:54`, paint per item `:150-155`). Pixel size =
  `ceil(dim_em × font_size × dpr + 2·pad·dpr)` (`:86-87`), capped at
  16.7Mpx (`:62-99`). With `embed-fonts` the KaTeX fonts are embedded
  (`Cargo.toml.orig` features); without it, `font_dir`/system resolution
  (`renderer.rs:20-21,110-113`).
- Item coordinates are em with the alphabetic baseline at `y = height`
  (`crates/lh-ui-math/src/outcome.rs:79`; renderer offsets `y·em + pad`,
  `renderer.rs:381-382`).

## Compile probe (the gate)

Scratch crate `/tmp/opencode/math-gpui/probe/` (source + lock kept; target
deleted): `gpui-pre =0.3.15` (package-renamed `gpui`), `gpui-base 0.12.0`,
`ratex-gpui 0.4.2`, `lh-ui-math` by path. The program lays out 5 formulas at
12/16/20/24px, builds `InlineElement::new(img(..)).with_baseline(..)` over
both a sized `div` and a `RenderImage`, and implements a full
`MarkdownPlugin` skeleton (claims `InlineMath`/`Math`, `render_inline`
with computed baseline).

| Run | Command | Result | Wall |
|---|---|---|---|
| ratex-gpui `default-features=false` | `CARGO_BUILD_JOBS=2 cargo check` (cold) | **pass** (after fixing probe's own missing `Styled` import) | 56s |
| ratex-gpui default (`editor` feature) | same | **pass** | 56.9s |
| Full `cargo run` of probe | `cargo run` | failed mid-codegen: `Disk quota exceeded (os error 122)` writing rmeta — `/tmp` tmpfs full from sibling spikes, **not a code/library failure** | 6s |

- Version unification proven: probe `Cargo.lock` contains exactly one
  `gpui-pre 0.3.15` — ratex-gpui's `0.3` req intersects gpui-kit/base/
  component's `=0.3.15` pins cleanly. No duplicate-version hazard.
- System libs: wayland-client, X11, xkbcommon, fontconfig headers present;
  `cargo check` does not link, so the run failure above is purely the
  tmpfs quota (full gpui-pre codegen is GBs). Numbers below come from the
  gpui-free sibling crate `/tmp/opencode/math-gpui/numbers/`
  (`lh-ui-math` + `ratex-render` only, build+run 15s, target 217M) which
  exercises the identical raster path ratex-gpui wraps
  (parse→layout→`render_to_png`), minus GPUI element construction
  (compile-proven in probe).
- Check artifacts: 565M (probe), deleted after recording per tmpfs budget.

## Numbers (baseline mapping inputs)

`numbers` crate output (`/tmp/opencode/math-gpui/numbers.log`); dev profile
(unoptimized — raster timings are upper bounds). `lh` = 1.5 × font size
(lh-app prose leading, `crates/lh-app/src/transcript.rs:465`).

| Formula (mode) | em w/h/d | total | at 16px: w×h×d px, baseline (=h) | excess over 1.5lh | at 24px excess |
|---|---|---|---|---|---|
| `x` (inline) | 0.572 / 0.431 / 0.000 | 0.431em | 9.1×6.9×0, base 6.9 | −17.1px (fits) | −25.7px |
| `\frac{a}{b}` (inline) | 0.610 / 0.695 / 0.345 | 1.040em | 9.8×11.1×5.5, base 11.1 | −7.3px (fits) | −11.0px |
| `\frac{a}{b}` (display) | 0.769 / 1.108 / 0.686 | 1.794em | 12.3×17.7×11.0, base 17.7 | **+4.7px** | +7.1px |
| 2×2 `pmatrix` (either) | 3.521 / 1.450 / 0.950 | 2.400em | 56.3×23.2×15.2, base 23.2 | **+14.4px** | +21.6px |
| wide display (40.2em wide, 77 items) | 40.215 / 1.731 / 1.347 | 3.079em | 643.4px wide, base 27.7 | +25.3px | +37.9px |

- PNG dims check: pad-0 PNG = `ceil(em × fs × dpr)` exactly (e.g. display
  frac @16px dpr1 = 13×29 vs 12.30×28.70 computed). ratex-gpui logical size
  (PAD=8, dpr2) for the same frac = 28.5×45.0 — the pad alone grows the
  line box by ~16px at every size, and `x` at 16px becomes 25.5×23.0
  instead of 9.1×6.9.
- Raster cost (`render_to_png` pad0 dpr1, mean of 7 warm runs, unoptimized):
  `x` 0.17ms, inline frac 0.23ms, display frac 0.30ms, pmatrix 0.67ms @16px
  (1.10ms @24px), wide display 4.3ms @16px (7.7ms @24px). Typical inline
  math is well under the spec 06 §3.3 <2ms gate even unoptimized; wide
  display formulas exceed it on first raster — cache + pre-warm required
  (§Route B), release profile will cut these further.
- Wide display widths: 482px@12, 643px@16, 804px@20, 965px@24. Against a
  736px transcript column it fits only ≤16px; against 600px it overflows
  from 16px up (overflow 43px@16 → 365px@24) → horizontal scroll needed.

## Baseline mapping (recommendation)

For inline math in `render_inline(node, ctx, window, cx)`:

```
fs        = ctx.font_size()                       // Pixels, prose 12..24
m         = lh_ui_math metrics (em)               // from parse-time node data
dpr       = window.scale_factor()                 // gpui-pre window.rs:3507
logical_w = ceil(m.width_em·fs·dpr)/dpr
logical_h = ceil(m.total_height_em·fs·dpr)/dpr    // pad = 0
baseline  = px(m.height_em·fs)                    // ∈ [0, logical_h] always
element   = img(cache.get(tex, mode, fs_tenths, color, dpr))
InlineElement::new(element.w(px(logical_w)).h(px(logical_h))).with_baseline(baseline)
```

Validity: `0 ≤ height_em·fs ≤ logical_h` holds by construction
(`depth ≥ 0`, lh-ui-math's 300em clamp keeps everything finite —
`crates/lh-ui-math/src/render.rs:37,79-91`), satisfying
`inline_object.rs:26-37`; still clamp defensively, since an invalid
baseline silently degrades to text fallback (`:99-103`).

**Jitter analysis** — where line-height/baseline jumps can and cannot occur:

1. *Baseline position*: exact at every size. Fragment origin is
   `y + line_ascent − baseline` (`inline_flow.rs:1255`) with our baseline
   in the same float `Pixels` space as the body strut's
   `centered_baseline` (`:2264-2266`). No rounding step exists in GPUI
   layout; the only quantization is PNG rasterization: glyphs are painted
   at fractional `height_em·fs·dpr` and the image is `ceil`-sized, so the
   painted baseline deviates ≤0.5 device px (≤0.25 logical px at dpr2).
   This is sub-pixel and size-proportional, not a stride jump.
2. *Line growth*: a formula taller than the 1.5em body box grows only its
   own line, by `max(0, h − body_baseline) + max(0, d − (lh −
   body_baseline))` (`inline_flow.rs:1198-1199`); excess scales linearly
   with font size (table above: inline frac never grows the line;
   display frac +0.294em; pmatrix +0.9em at every size). Neighboring plain
   lines are untouched — this matches KaTeX strut behavior in the oracle,
   so parity holds; it is not jitter.
3. *Streaming*: an incomplete `$…$` stays literal text (unclaimed-math
   guard) and swaps to a rendered element when the span closes — one
   height step when a tall formula completes, same class of behavior as
   streamdown's repair. lh-app's stateless `TextView::markdown` reparse
   per frame makes the swap atomic (no stale mix).
4. *Pad trap (route A only)*: with ratex-gpui's PAD=8, forgetting to add
   PAD to the baseline misaligns by 8px, and the padded box grows lines
   that should fit (inline frac logical h 33px > lh 24px @16px). Route B
   uses pad=0 and avoids the trap entirely.

**Wide display math**: block plugin `render` returns
`div().overflow_x_scroll().child(img intrinsic)` — block rows get a
definite container width (unlike inline MaxContent measurement), so the
scroller works and matches oracle `overflow-x:auto` (§2.10:1131). No
shrink-to-fit (would deviate).

**Option-label cap `calc(100%+0.4em)`**: not computable inside
`render_inline` — `InlineRenderContext` has no container width
(`inline_element.rs:33-38`) and inline objects are measured at MaxContent
(`inline_object.rs:87-91`). Without intervention a too-wide inline formula
in a label wraps atomically to its own line (never scrolls inside the
label — the oracle's stated intent, §2.10:1131) or overflows if wider than
the row. Options for the wiring batch: (a) accept atomic wrap first
iteration; (b) construct a dedicated options plugin carrying the row width
from the question-card layout, scaling element + baseline by
`min(1, cap/intrinsic_w)`. Exact oracle clipping semantics of the CSS cap
are *(verify)* against `globals.css` before choosing (b).

## Integration routes ranked

### A — ratex-gpui 0.4.2 as-is (`default-features = false`)

Plugin skeleton over `render_latex` + own cache. **Rejected as primary**:
display-style-only layout (inline metrics wrong by up to 0.75em,
28.5×45.0px vs 9.8×16.6px for frac @16px), no height/depth split (baseline
derivable only by also running lh-ui-math — double layout, at which point
ratex-gpui adds nothing), `\textcolor{red}` invisible (§API), PAD-inflated
boxes grow lines. Effort ~1–2 days to wire, but two visible correctness
deviations. Usable only as a stopgap for display blocks if B slips.

### B — Hand-rolled plugin over lh-ui-math + ratex-render PNG cache (recommended)

- Parse (background): claim `InlineMath`/`Math`; run lh-ui-math `render`
  (µs-scale, C1) → node data `{Arc<RenderedMath>, metrics}`; `Literal`
  outcome → return `None` (literal text fallback, oracle parity). Inline
  and block are separate plugin structs (`is_block` split,
  `markdown_ext.rs:394-413`) sharing one cache.
- Render: cache key `(tex_hash, mode, font_size_tenths, fg_color,
  dpr_bucket)` per spec 06 §3.3 item 1.3. Miss → transform DisplayList
  colors (lh-ui-math lays out with default black,
  `crates/lh-ui-math/src/render.rs:62-65`: map near-black items to the
  theme fg from `ctx.text_style().color`, preserve other colors —
  `\textcolor` survives) → `render_to_png(padding=0, transparent bg)` →
  decode (`image` crate, already a gpui transitive dep) → `RenderImage`.
  Pre-warm on parse/theme-change at the app's current prose size so first
  paint is a hit (wide-formula first raster is 4–8ms unoptimized).
- Effort: ~300–450 LOC plugin+cache, 2–4 days incl. tests. Risks:
  PNG decode cost unmeasured on top of raster (small at these sizes);
  fractional dpr (1.25×) cache bucketing; DisplayList color remap must not
  touch `\color{black}` semantics (remap is identity there in effect);
  two tiny-skia versions (ratex-render pins 0.11) already coexist fine.

### C — SVG → resvg pixmap

`ratex_svg::render_to_svg(embed_glyphs=true)` (shape shown in ratex-gpui
`render.rs:100-114`) → resvg rasterize → same `RenderImage` cache.
Transparent bg and colors native, but adds SVG generation + XML parse +
raster on top of route B's work with no identified benefit (raster cache
is size-keyed anyway; resvg is already in gpui-pre's dep tree but a direct
dep is still needed). Ranked last; revisit only if a future need for
resolution-independent reuse appears.

## What lh-app wiring would touch (read-only list)

- `crates/lh-app/Cargo.toml`: add `lh-ui-math` (workspace path),
  `ratex-render` (`embed-fonts`), `image` (PNG decode). No ratex-gpui.
  (Adapter must not go into `lh-ui-math` itself — that crate is headless
  by design, `crates/lh-ui-math/src/lib.rs:4-7`; GPUI adapter lives in
  lh-app or a future `lh-ui-md` per spec 06 §3.2.)
- `crates/lh-app/src/transcript.rs`: the 5 `TextView::markdown(..)` call
  sites (`:468` streaming, `:620` assistant, `:661` statement, `:730`
  verdict, `:759` model solution) gain `.plugin(inline).plugin(block)`
  (or one shared `MarkdownExtensions` built from `LhTheme`).
- `crates/lh-app/src/question_card.rs`: 6 sites (`:518,532,740,765,1036,
  1051`) — question/options/descriptions; option labels are where the
  §cap question lands.
- `crates/lh-app/src/theme.rs`: prose size/fg color feed the cache key;
  appearance change must invalidate/re-key (plugin holds an `Arc` theme
  snapshot; re-registering extensions bumps revision without reparse,
  `markdown_ext.rs:263-270`).
- `Cargo.lock`: new entries for `ratex-render 0.1.16` subtree (tiny-skia
  0.11, ab_glyph, ratex-katex-fonts embed); gpui-base/component/kit
  already locked.
- Tests: gpui-base's upstream plugin test pattern
  (`text_view.rs:1450-1477`) is the template; lh-app tests run in
  Codespace/CI per AGENTS.md (not local nextest).

## Suggested deviation lines (not edited here)

- If route B lands (expected): no behavior deviation needed beyond C1's
  D90–D92; optionally record "inline math rasterized to PNG at
  ≤0.5 device-px quantization vs KaTeX HTML glyphs" as an implementation
  note, not a parity deviation.
- If route A were used for display blocks: "TS KaTeX text-style inline
  fractions → Rust display-style (ratex-gpui has no mode parameter);
  measured +0.754em height on `\frac{a}{b}` @inline."
- Option-label cap via atomic wrap (if accepted before option (b)):
  "TS cap `calc(100%+0.4em)` (no scroll in label) → GPUI atomic wrap to
  next line (also no scroll); wide single formula overflows row instead
  of clipping at cap+0.4em."

## Caveats / unverified

- Full-binary *run* of the gpui probe blocked by `/tmp` tmpfs quota
  (sibling spikes), not by code; headless element construction + plugin
  registration are compile-proven, and gpui-base's own tests
  (`inline_flow.rs:2467`, `text_view.rs:1479+`) prove runtime baseline
  sharing. A visual run in lh-app remains wiring-batch work.
- Raster timings are unoptimized dev-profile means of warm runs (glyph
  mask cache inside ratex-render warm after first call); cold first
  raster and PNG decode add unmeasured time — pre-warm design absorbs it.
- Body-font ascent/descent values not measured headless (no Window);
  line-growth figures use the exact 1.5em box excess, which is
  font-independent as a lower bound; per-side split follows gpui-base's
  strut logic at runtime.
- Binary-size cost of `embed-fonts` (KaTeX TTFs) unmeasured *(verify)*
  during wiring.
- Reproduce: `CARGO_BUILD_JOBS=2 cargo check --manifest-path
  /tmp/opencode/math-gpui/probe/Cargo.toml`;
  `CARGO_BUILD_JOBS=2 cargo run --manifest-path
  /tmp/opencode/math-gpui/numbers/Cargo.toml` (output `numbers.log`).
