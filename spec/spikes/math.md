# Math spike: KaTeX 0.18.2 (oracle) vs RaTeX 0.1.16 — Batch C1

Date: 10 Dec 2026. Scratch: `/tmp/opencode/math-spike/` (standalone crates, not
workspace members). Machine: 16-core Linux box, `CARGO_BUILD_JOBS=2` for builds;
timing harness single-threaded, release profile. Disk: 25G free throughout
(no cleanup needed).

Question (spec 06 §3.3 item 1, spec/06-ui-design.md:1606-1612): can pure-Rust
RaTeX 0.1.16 replace KaTeX 0.18.2 for transcript math — `trust:false` security,
`\text{...}`, `\land`/`\implies`, fractions, roots, matrices, aligned
environments, invalid-TeX literal fallback, `maxSize` bounds — at `<2 ms` per
formula?

## Oracle options (citations)

- Transcript path: `components/transcript-math.ts:5` selects
  `createMathPlugin({ singleDollarTextMath: true })`; `:9-11` keeps
  streamdown's `[rehype-katex, options]` defaults and `:19` overrides only
  `output: "html"`. Source is retained as `data-tex` (`:46`).
- Mermaid TeX path (separate): `components/mermaid-render.ts:50-57` pins
  Temml `displayMode:false, trust:false, throwOnError:true, maxSize:[25,300]`;
  `:14-16` names the blocked commands: `\includegraphics`, `\style`, `\class`,
  `\id`, `\data`.
- Security contract exercised by `tests/katex-security.test.ts:15,38,54`: no
  `<a href>`, `<img>`, `<script>`, `[src]` may be emitted for
  `\href{https://…}{blocked}` even under prototype pollution of `trust`.

Reference run below uses `{ trust:false, throwOnError:true, output:"html",
strict:false }` (strict sensitivity also recorded; only 3 probes differ,
`\htmlClass/\htmlStyle/\htmlId`, which KaTeX rejects under `strict:true` but
drop-renders under `strict:false`).

## Corpus (provenance + counts)

Extractor: `/tmp/opencode/math-spike/extract.py` → `corpus.json`.

| Slice | Count | Provenance |
|---|---|---|
| Golden occurrences `\(`…`\)`/`\[`…`\]` | 273 in 2 files under `learnharness/tests/fixtures/golden-data/chats/` | string-walk of both chat JSONs |
| Golden unique (raw) | 111 `(tex, display)` pairs | dedupe |
| Golden unique (post-repair) | **97** | 24 occurrences sit in double-encoded (JSON-inside-JSON) strings; their closing fence `\\ )` leaves one trailing `\` under naive extraction. Stripping that one artifact is exactly the oracle's extra-encoded-fence repair (spec 06 §2.10:1129, `repair-math-display` corpus). 111 raw → 97 unique after repair. |
| Synthetic valid | 48 | task list (fractions, roots, `pmatrix/bmatrix/vmatrix/cases/aligned/array`, `\text`, `\land/\implies`, sub/superscripts, `\limits`-style `\sum/\prod/\int/\lim`, binomial, over/underbrace) + fixtures lifted from `repair-math-display.test.tsx` / `render-streaming-math.test.tsx` (det/`\lambda` polynomial, `\sigma…\text{S/m}`, `F_X(2)`, `P[-1<X\le2]`) |
| Height probes | 4 | 2×2 `pmatrix`, 3×3 `pmatrix`, `\frac{a}{b}`, `x` (display) |
| Intentional-invalid | 10 | `\includegraphics{https://…}`, `\href{…}{blocked}`, `\input{/etc/passwd}`, `\write18{…}`, unclosed `\frac{a}{b`, unknown command, mismatched env, unclosed `\sqrt{`, unclosed `a^{`, stray `\end{pmatrix}` |
| Macro/security probes | 21 | `\gdef/\def/\newcommand` (+arg form), `\htmlClass/\htmlStyle/\htmlId`, `\url`, `\href`, `\href{javascript:…}`, `\includegraphics`, `\input`, `\write18`, `\rule{100em}`, `\rule{1em}`, `\class/\style/\id/\data`, `\tag`, `\label` |
| **Total** | **180** (149 valid, 10 invalid, 21 probe) | |

Top golden commands: `\text` (26), `\mid` (15), `\big` (8), `\star` (7),
`\frac` (7), `\times` (7). (9 additional `$…$` spans exist in the same golden
strings; not added — the 273 `\(…\)`/`\[…\]` population is the tracked one.)

## KaTeX 0.18.2 reference (`katex-ref/run.mjs`, npm `katex@0.18.2` in scratch)

- Valid: **149/149 render**. Invalid: **8/10 throw**; the 2 exceptions are
  `\includegraphics` and `\href`, which under `trust:false` do **not** throw —
  KaTeX renders the command name as error-red text (`color:#cc0000`,
  e.g. literal `\includegraphics`) and drops the arguments. No `<a href>`,
  no `<img>` in any output (matches the security test's assertion shape).
- Probes: `\gdef/\def/\newcommand` expand and render (both engines agree).
  `\href{javascript:alert(1)}` → red-text drop, no anchor. `\rule{100em}{100em}`
  renders at 100em — **KaTeX direct API has no `maxSize` cap by default**
  (the `[25,300]` cap exists only on the oracle's Temml/mermaid path).
  `\class/\style/\id/\data/\label` throw "Undefined control sequence";
  `\tag` inline throws ("works only in display equations").

## RaTeX 0.1.16 harness (`ratex-harness/`, parse → layout → `to_display_list` → SVG)

Standalone crate: `ratex-parser + ratex-layout + ratex-svg + ratex-types
=0.1.16` (cached registry copies; `fancy-regex` fetched once into scratch).
Per case: parse, layout (`MathStyle::Display/Text` by delimiter),
`validate_layout`, display-list, SVG (`SvgOptions::default`, `<text>` glyphs,
no embedded fonts). Panics would be caught (`catch_unwind`) — **0 panics**
across all 180 cases.

### Category matrix

By intended class:

| | RaTeX rendered | RaTeX rejected |
|---|---|---|
| valid (149) | **149** | 0 |
| invalid (10) | 1 (`\href`, label-only — see security) | 9 |
| probe (21) | 13 | 8 |

Cross-tab vs KaTeX ok/err (all 180): both render 162; both reject 15;
KaTeX-only render 2 (both `\includegraphics` — KaTeX red-text drop vs RaTeX
parse-reject); RaTeX-only render 1 (`\tag` inline).

### Gap list (complete — every divergence in the corpus)

1. **No valid-rendered gaps.** All 97 repaired golden spans and all 48
   synthetic constructs (matrices incl. `cases`/`aligned`, `\text`,
   `\land/\implies`, `\binom`, overbrace, `\det…pmatrix`, limits) render.
2. `\includegraphics{…}`: KaTeX drop-renders red command text; **RaTeX
   rejects** ("Undefined control sequence"). Stricter and safer; the UI's
   invalid-TeX→literal fallback (spec 06 §2.10) covers the visible difference.
3. `\tag{1} x` inline: KaTeX throws; **RaTeX renders** `(1)x`. Benign.
4. `\htmlClass/\htmlStyle/\htmlId`: KaTeX `trust:false` renders the red
   command name and drops the content argument; **RaTeX renders the content
   (`x`) and drops the attribute** — `DisplayItem` has no attribute carrier
   (below). Safe divergence, arguably better.
5. `\url{https://example.invalid}`: KaTeX drops to red `\url`; **RaTeX
   typesets the URL string as ordinary glyphs** (12.08em wide). Visible text
   only — no link item exists to carry authority. Safe.
6. `\href{https://…}{blocked}` (and `javascript:` variant): both engines emit
   **no anchor**; RaTeX renders label text only (`blocked` / `x`). This is the
   single "invalid-rendered" cell and it carries zero URL authority.
7. **No `maxSize` cap in either engine** on the transcript path:
   `\rule{100em}{100em}` renders 100em in both; RaTeX also renders
   `\rule{10000em}{10000em}` (10.4µs). Parity with the transcript KaTeX
   default is exact, but parity with the *mermaid* Temml cap `[25,300]`
   (`mermaid-render.ts:56`) is not — see recommendation.

### Security verdict

- **Security-bearing invalid-rendered = 0.** `\includegraphics`, `\input`,
  `\write18` are parse-rejected by RaTeX. `\href` renders label-only.
  Across all 163 rendered SVGs: no `<a`, no `href=` attribute, no `<image>`,
  no `<script>` (the only `http` substring in outputs is the constant
  `xmlns="http://www.w3.org/2000/svg"`, plus the visible glyph text of the
  `\url` probe).
- Structural guarantee: `DisplayItem` (`ratex-types-0.1.16/src/display_item.rs:19-56`)
  has exactly four variants — `GlyphPath`, `Line`, `Rect`, `Path`. There is
  no link/image/foreign-object variant for a URL to ride on; `\href` layout
  discards its first argument by construction.
- DoS probes (extra run, same harness): recursive `\def\a{\a}\a` → RaTeX
  "Too many expansions" error (KaTeX: identical error); 60-deep nested
  `\frac` → "Recursion limit exceeded" (no stack overflow, no panic);
  2001-term formula renders in 3.6ms (pathological input, >2ms gate — normal
  corpus worst is 0.33ms, below).

### Heights (em; RaTeX height+depth vs KaTeX `katex-strut` total)

| Case | RaTeX h / d / total | KaTeX strut total / depth / ascent |
|---|---|---|
| 2×2 `pmatrix` (display) | 1.45 / 0.95 / **2.40** | 2.4 / 0.95 / 1.45 |
| 3×3 `pmatrix` (display) | 2.05 / 1.568 / **3.618** | 3.6 / 1.55 / 2.05 |
| `\frac{a}{b}` (display) | 1.108 / 0.686 / 1.794 | 1.7936 / 0.686 / 1.1076 |

Exact for 2×2 and `\frac`; 3×3 total differs by 0.018em (depth +0.018).
Baseline alignment inputs (`height`, `depth` separate, per spec) are
available directly from `DisplayList`.

### Latency (full parse+layout+display-list+SVG per formula, 21 runs/case, median)

- Pooled median **7.3µs**; per-formula median-of-medians 7.3µs (n=163 rendered).
- p95 ≈ 51–55µs across two runs; worst valid per-formula median **333µs**
  (longest golden display span). Gate is `<2ms` (spec 06 §3.3 item 1.3):
  **passed with ~6–270× headroom** on every corpus case.
- Caveat: SVG here uses `<text>` glyphs (no embedded-font outlining). The
  GPUI integration consumes the `DisplayList` directly, so the measured
  parse+layout+display-list core is the relevant cost; embedded-glyph SVG
  export was not timed (not the production path).

## Recommendation

**Integrate RaTeX 0.1.16 as-is, behind a thin `lh-ui-math` wrapper — no
fallback crate needed.** Numbers: 149/149 valid render (0 gaps), 0
security-bearing invalid renders, heights exact-to-0.018em, median 7.3µs vs
the 2ms gate.

Wrapper duties (all small, none blocked on RaTeX):

1. Parse-error → literal `$$…$$` fallback (existing oracle contract; covers
   the `\includegraphics` divergence).
2. **Size clamp** pre-layout: reject/clamp `\rule` dimensions and total box
   beyond a cap (suggest mirroring the mermaid-path `[25,300]` spirit, e.g.
   reject width or height >300em). This is a deliberate deviation from
   *both* engines' uncapped transcript default — see suggested deviation.
3. Optional: reject inline `\tag` if strict KaTeX parity is wanted (1-line
   pre-filter; not recommended — RaTeX behavior is harmless).

Suggested deviation lines for `spec/parity-deviations.md` (not edited here):

- `\includegraphics` trust:false: TS KaTeX renders red command text → Rust
  RaTeX parse-rejects and UI falls back to literal source. Why: RaTeX has no
  such command; rejection is stricter/safer. Measured: 2/180 corpus cases,
  both intentional-invalid/security probes.
- `\rule`/oversize math: TS KaTeX transcript default uncapped → Rust wrapper
  caps box dims at 300em. Why: layout-DoS bound (10000em rule renders today);
  matches oracle's own mermaid-path cap `[25,300]`. Measured: `\rule{10000em}`
  currently renders uncapped in both engines.
- `\htmlClass/\htmlStyle/\htmlId`, `\url`: TS drop-renders red command name,
  arguments hidden → Rust renders content/URL as plain glyphs, attributes &
  link authority dropped (structurally impossible in `DisplayItem`). Why:
  no attribute/link carrier exists in the display-list model. Measured:
  4 probe cases; 0 anchors/images/scripts in all outputs.

## Caveats / unverified

- Streamdown/rehype-katex's exact default `strict` mode could not be read
  locally (oracle `node_modules` absent; read-only checkout). Spike used
  `strict:false` per `katex-security.test.ts:38`; under `strict:true` only
  the 3 `\html*` probes change (KaTeX throws). This does not affect the
  RaTeX verdict (RaTeX has no strict-warning channel).
- Metric parity measured; glyph-shape/visual fidelity not diffed (no raster
  comparison in this spike).
- `ratex-gpui 0.4.2` is in the local registry cache; per task scope it was
  **not** integrated or evaluated here. GPUI `InlineElement` baseline
  alignment at prose sizes 12–24px remains spec 06 §3.3 item 1.2 (next spike).
- Reproduce: `python3 /tmp/opencode/math-spike/extract.py`;
  `node /tmp/opencode/math-spike/katex-ref/run.mjs`;
  `CARGO_BUILD_JOBS=2 cargo run --release --manifest-path /tmp/opencode/math-spike/ratex-harness/Cargo.toml`.
  Raw outputs: `katex-results.json`, `ratex-results.json`, `ratex-run.log`
  in the same scratch dir.
