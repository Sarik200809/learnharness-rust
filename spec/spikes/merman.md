# Mermaid spike: `merman` 0.12.0 vs oracle `pele` + `temml` — Batch C4

Date: 10 Dec 2026. Scratch: `/tmp/opencode/merman-spike/` (standalone crate
`minimal/`, not a workspace member; corpus in `corpus/corpus.json`, raw outputs
`results.json` / `results-round1.json`, sample SVGs in `outputs/`).
Machine: 16-core Linux box, `CARGO_BUILD_JOBS=2` for every cargo invocation;
release profile (`strip=true` in scratch only) for latency. Disk: root disk
19–25G free throughout; `/tmp` is a 7.7G tmpfs — see quota note below.

Question (spec 06 §3.3 item 2, spec/06-ui-design.md:1614-1620): can pure-Rust
`merman 0.12.0` (features `all-diagrams, svg, layout-dagre, layout-cytoscape,
math, outlined-svg, draw-list`, **no EPL-2.0 `layout-elk`**) replace the
oracle's `pele`→SVG + Temml-`$$…$$` pipeline for ```` ```mermaid ```` fences
under the pinned contracts of `components/mermaid-render.ts` — `fontSize: 16`,
`images: false`, `links: false`, `%%{init}%%` ignored, TeX
`displayMode:false, trust:false, throwOnError:true, maxSize:[25,300]`
(`:43-57`), invalid TeX → literal `$$…$$` (`:29`), incomplete fence while
streaming → spinner skeleton (`md-blocks.tsx:151,168-174`), error →
`MermaidError` + Retry (`md-blocks.tsx:176`, `mermaid-error.tsx:13-49`), holder
cap `em = naturalWidth/16` (`md-blocks.tsx:166,185`)?

## Compile-cost probe (the spike gate)

Standalone minimal bin, clean builds, `CARGO_BUILD_JOBS=2`:

| Probe | Result |
|---|---|
| `merman = "0.12.0"` (resolves facade **0.12.3**), spec features, debug | **Fails to compile** (81.7s): `E0432` — `native-compact` (via `draw-list`) + `outlined-svg` without `native-fonts` references `merman_export::usvg`, gated behind `native-fonts`. Upstream feature-combination bug in 0.12.3. |
| `merman = "=0.12.0"` (exact pin), spec features, **debug clean** | **91.4s** wall; `target/` 2.4G; debug binary **546M** (unstripped, minimal main) |
| Same + `serde_json` direct dep (harness), **release clean** | **261s** (4m21s) wall; `target/` 717M; stripped binary **39M** |
| \+ `native-fonts` + `bundled-fonts` (amendment, see below), incremental release | deps +14s wall; binary **41M** (+2M bundled Cousine fonts) |

- `Cargo.lock` carries 222 package entries with the spec feature set (227
  with the fonts amendment). Note the facade `=0.12.0` still
  resolves subcrates `merman-render`/`merman-core`/… at **0.12.3** — pin the
  whole graph via the app's lockfile, not the facade version alone.
- Incremental rebuild of the harness crate on top of built deps: 1.5–2.7s.
  In-workspace cost profile is therefore: one heavy clean build, then normal
  incremental in the isolated `lh-ui-mermaid` crate.
- Disk-quota incident (scratch only): the first release attempt ran alongside
  the 2.4G debug target inside the 7.7G `/tmp` tmpfs and died with
  `EDQUOT` at 3.0G combined (root disk had 24G free). The scratch target was
  `cargo clean`-ed (3,938 files, 3.5GiB) and the release-only target
  (717–765M) fits tmpfs comfortably. On a normal disk-backed target dir this
  is a non-issue; it is recorded because the same trap awaits any spike that
  keeps debug+release targets under `/tmp`.

**Gate verdict: pass, with the exact pin.** Clean builds at 2 jobs are
1.5 min (debug) / 4.3 min (release) on this 16-core box; that is the honest
"compile weight" number for the 2-core owner machine to budget against
(jobs=2 was enforced throughout, so core count is not the variable — clock
is). +39–41M stripped binary for full-corpus Mermaid + RaTeX math + fonts.

## Corpus (provenance + counts)

Extractor: `/tmp/opencode/merman-spike/make_corpus.py` → `corpus/corpus.json`
(**71 cases**). The oracle corpus is thin — agents are told any mermaid works
(`src/agent/prompts/shared/40-formatting.md:7`), but the repo only ever
exercises flowchart/graph plus one sequence:

| Slice | Count | Provenance |
|---|---|---|
| Docs fences | 2 | `docs/architecture.md:25-37,114-121` (flowchart LR ×2, verbatim) |
| Golden plan maps | 3 | `tests/fixtures/golden-data/chats/chat_mv27rrra…json` messages[45]/[61] `arguments.mermaid` (`graph TD`, 792/845 chars) + a 3-line streaming teaser of [45] |
| Test literals | 19 | `tests/render-md-blocks.test.tsx:69,90,100,104,109,113,117-119,239`, `tests/light-surfaces.test.tsx:31,36,40,43`, `tests/render-markdown.test.tsx:194,204,211,226`, `tests/host-markdown.test.tsx:120,171,178,190`, `plugins/ui-showcase/src/gallery.ts:239-243` |
| Synthetic valid families | 16 | canonical minimal: sequence, class, state, ER, mindmap, gantt, pie, gitGraph, journey, quadrant, timeline, block, sankey, xychart, flowchart-subgraph, C4 |
| Synthetic contract/error probes | 31 | `%%{init}%%` (dark/red, fontSize 99, loose+click, invalid JSON, curve), frontmatter ×2, click href/javascript/callback, `<img>`/`<script>` labels, style directive, TeX ($…$, plain-`$$`, unclosed, `\class/\id/\data`, `\href`, `\tag/\label`, `\rule` 30em/10000em, 3×3 pmatrix, aligned), incomplete ×4 (truncated edge/quote/sequence/header-only), invalid ×2 (empty, comment-only) |

## Render matrix (default `Renderer::new()`, SVG path)

- **SVG: 63/71 render; the 8 errors are exactly the intentional
  invalid/incomplete set** — `NoDiagram` for `not a diagram @@@`,
  `invalid <diagram>`, `broken`, empty, comment-only; structured
  `Parse(TerminalDiagnostic { … span … })` for truncated edge/quote/sequence.
  **0 valid-corpus failures, 0 panics** (`catch_unwind` around every
  svg/draw-list/outlined call in every probe).
- All 24 oracle cases render except the 3 intentional-invalid oracle literals
  (`O-invalid-diagram`, `O-host-invalid`, `O-broken-short`), which error
  cleanly — the `MermaidError` path. All 16 synthetic families render.
- Notable edge: header-only (`flowchart LR\n`) **renders** an empty 16×16
  diagram instead of erroring — the streaming gate must not feed it.
- `supported_diagrams()` reports 37 ids with the spec feature set
  (incl. `architecture`, `zenuml`, `wardley`, `radar`, `packet`, …).
- SVG sizes: 3.8k (pie) – 57k (golden61); flowchart SVGs carry a large
  embedded `<style>` block (2-node chart = 30k).

### DrawList matrix (the spec's preferred GPUI route)

Default renderer, no frontmatter: flowchart (every oracle chart), sequence,
and class **fail** with `UnsupportedSvgOutputProfile { NativeCompact, … }`
(`flowchart-requires-classic-dagre-linear-svg-labels`, `sequence-look-or-palette`,
`class-look`); state/ER/gantt/pie/gitGraph/journey/quadrant/timeline/xychart/C4
succeed (3.5–16k JSON); mindmap/block/sankey fail ("no compact renderer for
this family" in 0.12.0).

With the upstream-documented frontmatter recipes
(`merman-0.12.0/tests/draw_list.rs:7-17`, `draw_list_math.rs:11-19`) prepended
by the *wrapper* — flowchart: `layout: dagre, look: classic, htmlLabels:
false, flowchart:{htmlLabels:false, curve:linear}`; sequence/class:
`look: classic, theme: default` — **all tested families produce DrawList**:
flowchart `O-graphTD` = 2,428B JSON (byte-identical size to upstream's own
test expectation), golden45 = 23k/556µs, sequence 5.9k, class 3.6k, TeX
flowchart 9.0k (math as draw items). The same flowchart frontmatter makes the
SVG path emit `<text>` labels instead of `<foreignObject>`
(`htmlLabels:false`): FO count 10→0 on the probe chart.

### Outlined-SVG (the resvg-safe route)

Without a font context: math-only charts outline fine (RaTeX glyphs are
already paths: 3.1k/5.4k), text-bearing charts fail
`FontSourceUnavailable`. With the upstream example recipe
(`examples/render_outlined_svg.rs`: `bundled-fonts` +
`NativeFontContext::from_font_bytes(bundled_font_data(), …)` +
`with_default_layout(Dagre)`): **6/6 probe charts outline** (flow/seq/class/
state/er/TeX-flow, 6.5–11.5k, 2.4–4.2ms single-shot), output is paths only —
0 `<foreignObject>`, 0 `<text>`, 0 `<a>`/`href` even for the click chart.

### Latency (release, median of 7 after warmup, per case)

Median-of-medians **142µs**; p95 **580µs**; worst **801µs** (3×3 pmatrix TeX).
Slowest: TeX-matrix 801µs, `$$\frac+\mathbb{R}^n$$` edge-label 723µs, `\href`
TeX 627µs, golden61 580µs, plain-`$$` 530µs, aligned 523µs. Whole 71-case
corpus × 8 renders ran in 0.17–0.23s total. DrawList JSON: 138–556µs on
probe3 charts. No latency gate exists in spec for mermaid (unlike math's
2ms); the heaviest single render here is <1ms warm.

## TeX labels (merman `math` feature = RaTeX, spec §3.3 item 1 inheritance)

Mirrors the oracle Temml contract (`mermaid-render.ts:50-57,138-159`) closely:

- Valid `$$…$$` renders to glyph paths inside
  `<span class="merman-prepared-math">`: `\frac12`, `\vec{v}`, `x^2`,
  `\frac{a}{b}+\mathbb{R}^n` (node + edge label), 2×2 and 3×3 `pmatrix` —
  no literal `$$` leaks. Heights order correctly (frac > x; the probe3
  classic-preparation viewBoxes track the oracle's height assertions'
  direction).
- **Blocked/invalid → literal source fallback**, exactly like Temml
  `throwOnError` + pele: `\includegraphics{…}`, `\style{…}`, `\unknowncmd{x}`,
  unclosed `\frac{a}{b`, `\class`, `\id`, `\data`, `\tag{1}…\label{…}` all keep
  the literal `$$…$$` text (`data-merman-prepared-math-fallback="source-text"`).
  Diagram still renders — oracle behavior preserved.
- `\href{https://…}{blocked}`: URL dropped, label "blocked" typeset as glyphs,
  no anchor (same safe shape as RaTeX direct, math spike §gap 6).
- XSS probe `\text{</math><script>alert(1)</script>}`: math preparation
  collapses to a 0×0 box; no `<script>`, no `alert` text anywhere. Oracle's
  `light-surfaces` assertion shape holds.
- Single-`$…$` stays **literal text** (`<p>$x^2$</p>`) — matches pele's
  `$$`-only matching (`mermaid-render.ts:20`). Paired `$$` in plain text
  (`$$5 and $$10`) is treated as TeX — also matches the oracle comment.
- `aligned` environment **renders** (oracle `displayMode:false` disables AMS
  environments). More capable than oracle; benign deviation candidate.
- `\rule{9999em}{9999em}` (oracle `render-md-blocks:109`): plain/native
  preparation gives viewBox **140034×140026 — no `maxSize` clamp at all**.
  Under the classic frontmatter preparation the same chart collapses to a
  small 196×78 box (math preparation fails closed). Either way the wrapper
  must enforce the cap itself (below) — it cannot rely on the plain path.

## Contract verdicts

| Contract (oracle) | Merman native | Evidence |
|---|---|---|
| `%%{init}%%` ignored | **Honored — wrapper must strip** | `init theme:dark` switches renderer to classic profile (12.1k vs 30.2k, `trebuchet 16px` CSS, `#ccc` fill); `fontSize:99` via site config blows sequence up (450×281 → 535×827). Frontmatter `config:` likewise honored (dark). Invalid-JSON init renders fine (ignored on parse failure). |
| `links: false` | **Violated natively** | `click A href "https://…"` → `<a xlink:href="https://example.invalid/" title="tip">`; `javascript:` href is dropped but the `<a>` wrapper remains; DrawList JSON carries the href in group `interaction` metadata. Outlined-SVG drops links entirely. Site `securityLevel:"loose"` makes no difference (already emitted). |
| `images: false` | **Violated in FO labels** | `<img src=https://…>` in a node label is emitted verbatim inside the `foreignObject` div. `<script>` label content is emptied (antiscript). Routes that avoid FO (DrawList text items, outlined paths) carry no image. |
| TeX `maxSize:[25,300]` | **Absent on plain path** (above) | No size knob found in config; classic preparation fails closed instead. Wrapper: rewrite `\rule{<n>em}` with n>25 → 25em inside `$$…$$` spans pre-render (oracle test asserts the clamped `25em` appears, `render-md-blocks:110`). |
| TeX trust/displayMode | Enforced by RaTeX/merman preparation as above | Blocked list `\includegraphics/\style/\class/\id/\data` all literal-fallback; `\tag/\label` literal (display-only disabled, matching `displayMode:false`). |
| `fontSize: 16` | Native default is 14px (`Recursive Variable`); classic themes are 16px (`trebuchet ms`) | Wrapper pins classic theme + `fontSize` via site config; holder `em = vbWidth/16` then matches oracle arithmetic. Site-config `fontSize:99` did **not** move flowchart geometry (identical bytes to default) but did move sequence — pin per-family expectations in wrapper tests. |
| Dark/light re-tint, no geometry jump | **Classic themes: yes. Native presets: no** | Site `theme:dark` vs `theme:default` vs custom `themeVariables`: flowchart viewBox **796×190 in all three**, sequence 450×281 in all. Custom hexes `#445566/#778899/#aabbcc` appear verbatim (background `#112233` does not — canvas is transparent/derived). Native `Studio` light→dark jumps 825×219 → 841×235: do not map LH themes onto native presets. DrawList items carry explicit RGBA `DrawPaint`/text fills, so post-hoc palette remap without re-layout is also possible. |
| Incomplete fence → skeleton | Errors are structured `Parse`/`NoDiagram` with spans | Wrapper must keep the streaming gate (never call merman on an incomplete fence, `md-blocks.tsx:151`); header-only renders empty — gate must also require ≥1 diagram line. |
| Error → `MermaidError`+Retry | New error strings (`NoDiagram`, `Parse(TerminalDiagnostic…)`) | Wrapper maps to the oracle card (message text will differ — deviation line below); source+retry UI unchanged. |
| `idPrefix` / duplicate ids | SVG always `id="merman"`, node ids `merman-…-node-N` | Oracle sanitizes a per-chart prefix (`mermaid-render.ts:109-113`). DrawList route has no DOM ids; outlined/resvg route renders standalone documents. Only a raw-SVG-in-DOM route needs id rewriting. |

## Recommendation

**Adopt `merman =0.12.0` (exact pin; lock the 0.12.3 subcrates deliberately)
behind a thin `lh-ui-mermaid` wrapper — no fallback crate.** Numbers: clean
compile 91s debug / 261s release at jobs=2, stripped binary +39M (+2M fonts);
63/71 corpus renders with 0 valid failures and 0 panics; warm latency
median 142µs, worst 801µs; all 37 supported diagram ids compile in (no elk).

Feature set amendment: the spec's list needs **`native-fonts` +
`bundled-fonts`** added (outlined-svg is unusable for text without a font
context; +2M binary, +~14s incremental compile). Without them, DrawList
still covers most families, but mindmap/block/sankey-class charts would have
no GPUI-safe route (their default SVG labels are `foreignObject` HTML).

Routing inside the wrapper: **DrawList first** (synthesized classic
frontmatter per family; drop `interaction`), **outlined-SVG → resvg pixmap**
for families without a compact renderer, classic `<text>`-label SVG only as
a further fallback. The oracle's `foreignObject`+MathML limitation
(spec 06 §2.10) is thereby removed on both routes: DrawList carries math as
typed items, outlined carries it as paths.

Fallback (`mermaid-rs-renderer 0.3.1`) was **not built**: no gate failed
outright — every native-contract miss (init, links, images, maxSize) has a
wrapper-side fix proven in the probes above, and the fallback lacks RaTeX
labels, so it cannot meet the TeX contract without re-implementing this
wrapper's hardest half anyway.

Wrapper duties (all small; none blocked on merman):

1. Strip any source `%%{init}%%` directive and frontmatter `config:` (oracle
   ignores both), then prepend the wrapper's own frontmatter
   (dig: flowchart recipe / sequence-class recipe / plain for others).
2. Clamp `\rule` dimensions inside `$$…$$` spans to ≤25em (rewrite, don't
   reject) — restores oracle `maxSize` behavior on the plain path.
3. Null every DrawList group `interaction` (links:false); on any SVG route,
   strip `<a …>` wrappers and neutralize `<img>` in labels (or don't take
   the SVG route for untrusted labels).
4. Pin classic theme from LH tokens (`themeVariables` ← `--pele-*` palette,
   `fontSize:16`); cache key includes theme; holder cap
   `em = viewBoxWidth/16` from the returned viewBox.
5. Keep the streaming incomplete-fence gate in the Markdown layer (skeleton);
   map `Parse`/`NoDiagram` errors to `MermaidError` + source + Retry.
6. Install the bundled `NativeFontContext` once at startup for the outlined
   route; DrawList replay shapes text with GPUI fonts at paint time.

Suggested deviation lines for `spec/parity-deviations.md` (not edited here):

- `%%{init}%%`/frontmatter config: TS pele ignores host-injected directives
  → Rust wrapper strips source directives and injects its own classic
  frontmatter. Why: merman honors them; stripping is the only way to keep
  house tokens authoritative. Measured: init dark flips output 30.2k→12.1k
  natively.
- Diagram links: TS pele `links:false` emits no anchors → Rust merman emits
  `xlink:href` anchors and DrawList interaction hrefs natively; wrapper
  nulls interactions / strips anchors and prefers outlined output (links
  dropped). Measured: click case carries `https://example.invalid` in both
  SVG and DrawList JSON by default.
- TeX `\rule` cap: TS Temml `maxSize:[25,300]` clamps in-engine → Rust
  wrapper rewrites oversize `\rule` dims to 25em pre-render. Why: merman has
  no cap (9999em rule → 140034px viewBox measured).
- TeX `aligned`/AMS: TS Temml `displayMode:false` rejects → Rust renders.
  Why: RaTeX supports it; harmless superset. Measured: 1 synthetic case.
- Error strings: TS pele parse messages → Rust `TerminalDiagnostic` messages
  (with spans). Why: different engine; the `MermaidError` card shape is
  unchanged.

## Caveats / unverified

- No pixel/visual diff against pele was attempted (spike scope); geometry
  comparison is viewBox-level. Classic-preparation viewBoxes differ from
  native-preparation ones (e.g. graphTD 196×160 vs 168×156) — the wrapper
  must use one preparation consistently so holder math is self-consistent.
- DrawList dark-mode geometry equivalence is proven for SVG (identical
  viewBoxes); for DrawList it is inferred (same layout preparation), not
  directly probed.
- Mindmap/block/sankey DrawList under frontmatter recipes was not probed
  (plain-default failure recorded); outlined route covers them.
- Outlined route depends on bundled Cousine coverage; CJK/emoji labels via
  outlined were not tested. DrawList+GPUI shaping handles host fonts.
- Latency is single-box warm-cache release; first-render (lazy engine/font
  init) was warmed out, per the math spike's precedent.
- Reproduce: `python3 /tmp/opencode/merman-spike/make_corpus.py`;
  `CARGO_BUILD_JOBS=2 cargo build --release --manifest-path /tmp/opencode/merman-spike/minimal/Cargo.toml`;
  `/tmp/opencode/merman-spike/minimal/target/release/merman-minimal corpus/corpus.json results.json`.
  Raw outputs: `results.json`, `results-round1.json`, `outputs/*.svg` in the
  same scratch dir.
