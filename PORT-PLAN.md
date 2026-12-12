# Port plan — next features (09 Dec 2026)

**Delegation (owner, 09 Dec 2026):** the owner removes themselves from the review
loop — "just use rust-anything to port everything to Rust… don't queue anything
for me, just continue executing." Design decisions below are taken by the agent
with rationale recorded here or in `spec/parity-deviations.md` (status stays
`pending` as an audit trail, not a blocking gate). Discipline is unchanged:
parity tests + rust-anything record/diff/gate per unit, no guessing on TS
semantics (read the TS when unsure), data compatibility sacred.

Owner direction (09 Dec 2026): build a **better, optimized** Rust LearnHarness.
Strategy: **optimize as you port** — idiomatic Rust per unit, benchmarked, parity-gated
(`AGENTS.md` rules 1/4/8). Oracle: `learnharness/` @ `f3622a82` (read-only).
Baseline: non-app test suite green (74/74 after the practice-prompt sync for oracle
`590dfb24`); `lh-app` builds run via Codespace (`scripts/remote`).

rust-anything (installed 09 Dec 2026, used per unit below): `analyze` on a scratch
copy of the oracle (`.scratch/ra-oracle/`, oracle untouched) maps 143 units —
57 ready / 73 caution / 3 blocked / 10 keep — but at package granularity
(`src/core` is one 10k-line caution unit), so the batching above comes from the
spec inventories; rust-anything earns its keep per pure unit via
bridge → record → diff → bench → gate (A2 precedent: bench across the napi
bridge is meaningless for a 291 ns function; gate in-process instead). Reports:
`.scratch/analyze.md`.

## Analysis summary

Sizes are TS source lines in the oracle; effort is Rust implementation + parity tests.

| # | Feature (plain name) | Gap | TS source | Spec | Rust home | Effort |
|---|---|---|---|---|---|---|
| A1 | Record what each turn cost (usage log) | G1, fixes D11 | `store/chats.ts:156` append, `core/contracts/chat.ts` `TurnUsage`/`CallUsage`, `server/chat-handler.ts:886`, `core/cost-summary.ts` (192), `core/prices.ts` (103) | 01 §chats, 03 §6.2 | `lh-core` types, `lh-store` append, `lh-server` settlement, `lh-app` stats row | S |
| A2 | Repair malformed tool arguments from the model | D10 | `core/argument-heal.ts`, `agent/tools/heal.ts` (48), used in practice/teacher tool execute | 02 | `lh-agent` heal module, applied before validation in tool execution | S |
| A3 | Clean invalid settings on save | D5 | `store/settings.ts` (149) + sanitizer parts of `core/settings.ts` (995) | 01 settings | `lh-store` settings save path | M |
| A4 | Extra delivery rule for Claude-family teachers | D9 | teacher prompt composition, `agent/teacher-agent.ts` | 02 | `lh-agent` `system_prompt` (needs model family) | S |
| A5 | User prompt overrides actually applied | D7 | `store/prompt-overrides.ts` (89), settings-driven dirs | 01/02 | `lh-agent` prompt composition (TODO there today) | S–M |
| A6 | Title model refines session title | G9 — **verified NOT a gap** (09 Dec 2026): no title model, setting, or job kind exists in oracle @ `f3622a82`; `titleFromPrompt` at creation (`app/api/chats/route.ts:28`) is the whole mechanism and Rust matches it (`lh-core/src/title.rs`) | — | — | — | Closed by verification |
| B | Long conversations: summarize old context instead of overflowing | G2 | `core/compaction.ts` (445), `server/compaction.ts` (361); tests: `compaction*.test.ts` ×4 | 03 §6.1 | `lh-agent` token estimation + summary serialization, `lh-server` settle-kick/turn-start gate, `lh-pi-client` one-shot summarizer run | M–L |
| C | Math/plan rendering in the app | G10, G11 | KaTeX/mermaid/dagre in TS UI; spikes in spec 06 §3.3 | 06 | `lh-app` transcript/plan views | M (spike-gated) |
| D | Background jobs (research, PDF reading) + their tools actually run | G3, D6/D8 remainder | `store/jobs.ts` (140), `core/contracts/jobs.ts` (496), `agent/tools/jobs.ts` (229), `agent/subagents/runner.ts`, `researcher.ts`, `pdf-reader.ts` | 03 §4, 02 | new `lh-store` jobs, `lh-server` job runner (FIFO 8, steer delivery), `lh-agent` job tools | L |
| E | Images/PDF attachments, `show_image` execution | G7 | `agent/tools/show-image.ts`, media handling in server | 03, M3 | `lh-server` + `lh-app` composer/transcript | M–L (after D) |
| F | Knowledge map: extraction, coverage, graph UI | G5 | `core/coverage.ts`, `agent/subagents/extraction.ts` (1677), `store/graph.ts`, layout settle | 04 | `lh-core` coverage (byte-exact), `lh-server` extractor/auditor, `lh-app` graph canvas | XL |
| G | Side chats; HTTP API; plugins/themes | G4, G6, G8 | `core/side-chat.ts` (620), `agent/side-chat.ts` (153); ~50 API routes | 03 §5 + App. A, 05 | `lh-server` side chats; new `lh-http`; M6 plugins | L each |

## Batches (dependency order)

**Batch A — small foundations (start now).** A1 → A2 → A3/A4/A5. A6 closed by
verification (see table). A2 went first in practice: it is a pure function, so
rust-anything bridged/recorded/gated it in a scratch copy of the oracle
(222/222 cases, 100% line coverage; scratch at `.scratch/ra-oracle/`, oracle
itself untouched) before Rust integration.

Status 09 Dec 2026 (wave 1 done, suite 116 Rust + 8 sidecar tests green):
A2 integrated — JS mirror in sidecar at Pi's synchronous `prepareArguments`
seam (deviation D10, owner-approved; Rust `lh-agent::heal` canonical, option-4
Rust-only-validation spike deferred to its own project). A3 sanitizer ported
(URL-parser edges = wave 2). A1 phase 1 (types + store) done; settlement +
pricing fold + A4/A5 `lh-server` wiring = wave 2. Batch B compaction design
(read-only) also running in wave 2.
Rationale: unblocks correct cost display everywhere, removes a class of model tool-call
failures, and finishes the settings/prompt surface the UI already exposes. Each is
parity-tested against TS tests (`cost-summary`, `practice-heal`, `render-settings`,
`prompt-segment-settings`).

**Batch B — compaction (G2).** Depends on A1 (compaction summary usage rides the same
money channel, keyed by marker id) and on token estimation. The summarizer is the
session's own model, one tool-less turn via the existing sidecar — no new machinery.
Bench: `estimateContextTokens`/`serializeForSummary` over golden chats.

Design (09 Dec 2026, read-only agent report): B1 pure core+projection → B2 service
shell (gate/kick/registry, injected summarizer) → B3 production summarizer.
Owner decisions: **B1 exact** (UTF-16 lengths, citations readable+wire, dangling-call
repair, plugin-status branch; view divider follows when `lh-server` frees up);
subscription-provider handling (Q3) and summarizer timeout (Q2) **deferred to B3**
(decided under delegation: Q2 parity — no timeout, as TS; Q3 plain tool-less run
for subscription providers + deviation line, since refusing compaction diverges
further from TS than bypassing dispatch admission).
Key finding: Rust `to_llm_messages` currently sends pre-cut history + inline markers
for TS-compacted records — B1 fixes that; golden fixture
`chat_mv27rrra_feff23b6.json` idx 92 has a real marker for zero-diff tests.

Status: B1 done (09 Dec 2026) — lh-core estimators/cut/serialize/citations/plan
statuses + exact `to_llm_messages`; golden zero-diff projection verified; deviation
D13 (plugin schema re-validation approximated). B2 done — service shell
(gate/kick/registry/money, injected summarizer) + view dividers; lh-app/lh-cli
match arms added centrally. B3 done — production Pi summarizer (parity: no
timeout; subscription plain-run deviation D14). **Batch B complete.**
D1 done — jobs core/store, golden bytes identical (deviation D15).
C0 phase 1 done — `math_delims`/`content_reader`/`tex_commands` in lh-core,
3447 differential cases byte-identical vs TS oracle (deviation D16).
C0p2 (plan projection/emission) running; D2 next (after C0p2 frees `turn.rs`). Wave 2 also landed: A1 settlement + pricing fold (D11 narrowed), A4/A5
server wiring (D7/D9 narrowed), D5 URL remainder via `url` crate. Full non-app
suite green at B1 integration (one wave-interaction fixed: turn-id UUID assertion).

**Batch C — rendering (G10/G11).** Math rendering is spike-gated (spec 06 §3.3): render
the TS math fixture set natively, compare with KaTeX screenshots, then build.
Plan-DAG and dock motion after. `lh-app` work: Codespace builds only.

Design (09 Dec 2026): C0 view-model plumbing first (headless): fix dead
`/details/tree` plan branch (TS writes `/details/block`), carry plan status/current
in `ViewItem::Plan`, port `transformMathDelimiters`/`repairMathForDisplay` to
lh-core (phase 1 running), wire `derive_plan_statuses_lh`, decide lh-server
plan-block marker emission (Rust-written records currently emit none).
Then C1 math spike (RaTeX recommended, Codespace-only),
C2 math integration, C3 plan DAG (`dagre` crate, byte-identical attempt first),
C4 merman fences, C5 G11 split (teach-check reveal in-batch; fold morphs +
adaptive two-column deferred post-math). Spike decisions (delegated, taken at
spike time with numbers in `spec/spikes/`): RaTeX accepted on semantic+visual
parity (not pixel identity); dagre topological-equivalence fallback acceptable
if byte-identical placement diverges; invalid TeX falls back to literal source;
math font assets bundled if license-clean; merman only if compile weight passes
the spike gate on the Codespace (else leaner renderer).

**Batch D — jobs (G3).** The big unlock: makes `research`/`pdf` (and later `demo`/
`visual`) executable, removing most of D6. Job store first (record format + recovery),
then runner + steer delivery, then one subagent at a time (researcher, then pdf).

Design (09 Dec 2026): D1 lh-core jobs types/steer builders + lh-store JobStore
(passthrough map records — key order is byte-load-bearing) → D2 runner/wake/abort/
recovery + dispatch wiring + worker admission (sidecar streamFn FIFO pool, default
8 — parity option; Claude continuation handoff verified at implementation) →
D3 researcher (HTTP/search providers ported; `web_fetch_pdf`/pdf-read tools deferred
to D4 with deviation if prompt is conditional otherwise included) → D4 pdf
(driver-loop over `run_agent` for unread-gate parity; lh-media pdf ops) → D5
demo/visual explicitly OUT (separate lh-browser/lh-media batch). Delegated
defaults: subscription `background_allowed=false` until that cycle ports; lazy
TS recovery triggers only (no startup sweep); JobsChanged emitted by lh-server
wrappers; per-kind faux script queues; practice research/pdf unfiltered exactly
as TS; App APIs only (lh-http routes later batch).

**Session-end (09 Dec 2026):** owner stopped the loop. D4 (pdf) and F2a (graph
core/store) were halted mid-flight; their partial edits remain uncommitted in
the local tree and are NOT part of the PR. Resume from D4/F2a partial state or
discard it (`git status` shows the files).

**Resumed (09 Dec 2026):** loop restarted by owner. D4-finish + F2a-finish
agents relaunched on the halted partial state. Custom-provider commit
(`e2d8f2a`) shipped meanwhile: `muse-ember-1.1-free` usable via custom
endpoint (Zen quota 429s outside OpenCode app; OpenRouter free variant
configured + verified live on the installed app).

Status: D1 done. D2 done — runner/wake/abort/recovery/dispatch in lh-server,
FIFO-8 sidecar pool (12 node tests), probe scans, settlement split; interim
kind runners + admission subset logged as D18/D19 (decls still hidden).
D4 done (resumed wave) — pdfium engine, pdf tools, driver-loop reader with
unread gate, researcher pdf tools, pdf decl enabled; D18/D19/D20 discharged
for pdf (D28 engine divergence). F2b (extraction service) running.
D3 done — researcher real (5 search providers, web_fetch, research decl
enabled); deviations D20 (pdf tools deferred), D21 (readability approx),
D22 (SSRF guard missing, hardening next).

**Batch E — media (G7).** After D: image snapshots make `show_image` executable
(currently pinned-but-not-sent, D6); vision slot for attachments.

Design (09 Dec 2026): new `lh-media` crate (mime sniff, header dimensions, EXIF
hand-port, Lanczos3 resize core via `image` crate — `fast_image_resize` deferred
until profiled). E1 show_image execution + snapshot store (sha256-verified,
deduped, in-record; re-encode byte divergence accepted per spec 08 tolerance,
deviation at E1) + practice `canAnnotate:false` decl variant → E2 byte-image
ingress on existing surfaces only (text/thinking/answer; `inputLimits` plumbed
from sidecar catalog as with `cost`, fallback TS defaults + deviation) + GPUI
path-chip attach (CLI: none, paths-as-text) → E3 model envelope + `read` images
→ E4 pdf render primitive behind `PdfEngine` trait (pdfium per spec 07, gated
on pdf batch D4 engine decision). No snapshot GC (TS parity).

**Batch F — knowledge graph (G5).** Coverage fingerprint first (byte-exact, golden
chats must show zero uncovered where TS shows zero), then extractor/auditor subagents
(reuse D's runner), then graph UI (M6).

Layout design (09 Dec 2026): settle is off-mode only (no depth/center/collide);
warm-start path uses no transcendentals so bit-exactness plausible. Delegated:
Tier-1 ≤1e-9 / Tier-2 ≤1e-6 wu tolerances; `GraphLayoutSettler` owns store
handle; full `create_graph_simulation` API shape from start (depth modes S3);
dangling-edge = typed `Result` error; golden warm replay = diagnostic +
contraction check until Codespace differential vectors (S6).

Status: F1 coverage core done (09 Dec 2026) — byte-exact fingerprints pinned vs
TS-computed golden values (teach 32 slots/6257 tok, practice 5/758 uncovered on
empty ledger); SHA-256 via `sha2` crate (central swap from agent's hand-rolled).
F2a done (resumed wave) — graph core (merge/simplify/BM25/digest/chunk) + ledger
store byte-identical on all golden files; deviations D24–D27.
F2b done — extraction service (registry/audit gate/trigger/manual API/coverage/
abort) + extractor submit loop end-to-end; auditor stub + settler no-op are
deviations D29/D30 until F2c/layout batches.

Deletion design (09 Dec 2026): spec R21 is STALE — TS uses id-set dead-chain
computation (test-pinned: surviving stripped chains keep positions); DEL1
fixes spec 04 §2.15/R21 wording in-change. DEL1 pure plans+store executor →
DEL2 session orchestration (wind-down 50ms/10s, audit-gate purge,
`SideChatStopper` seam until S2) → DEL3 node/source/folder services
(reviewed-scope object, no hash). Delegated: wind-down predicate rows∪inFlight
with re-abort per tick; single-session deleteChat swallow mirrors TS.

F2 design (09 Dec 2026): extraction is NOT a job kind (own registry/audit-lock/
single-flight in `lh-server::extraction`); prompts/validators in `lh-agent`.
Delegated defaults: layout settler = trait + no-op for F2 (real d3 port own
batch, deviation); audit lock = tokio Mutex + cancellation select; no turn cap
(TS parity); admission = config+key only (engine-missing surfaces at first
stage call); corrupt `sources.json` wipe kept (TS parity); torn JSONL tail gets
inserted `\n`; `localeCompare` = byte cmp; sources typed+flatten; F2d text-only
until D4 lands pdf ops.

**Batch G — side chats / HTTP / plugins (G4/G6/G8).** Side chats need D's delivery
watermark machinery; HTTP adapter (`lh-http`) only if a consumer appears — desktop
calls `lh-server` in-process today; plugins/themes are M6 per spec 09.

lh-http design (09 Dec 2026): build as parity/headless surface (consumer =
black-box parity tests). 54 route files (spec 03 Appendix A says 50 — fix in
implementation change). Blocker is lh-server surface (≈1/3 of routes ready):
P0 adds `ProviderKeyMissing` AppError, `handle_chat_input` pub API,
`create_session` (no-turn), dismiss/steer pub, `turn_failure`,
`session_pricing`, settings/keys APIs, TurnLog for stream replay. Then
H1 skeleton+guard+chats+events (settled stream case), H2 settings/models/keys,
H3 jobs/activity/graph, H4 live stream replay, H5 deferred domains. Bin
`learnharness-server`, default `127.0.0.1:0` ephemeral + bound-addr first line,
no CORS ever, manual JSON body parsing (per-route fallbacks), guard =
desktop-secret/browser-host law ported verbatim.

Side-chat design (09 Dec 2026): threads live in `ChatRecord.sideChats`;
delivery watermark = append-only ledger reconstructed from `side-question`
entries (NOT the jobs pump). Delegated decisions: Q1 faithful protocol hooks
(`prepareNextTurnWithContext` + validate seam in sidecar/Pi, not `pi.steer`
interim); Q3 new AppError variants `SideBusy`/`ProviderKeyMissing`;
Q4 side-ask key gate = BYOK table via `provider_key_present`, subscription/
claude-code pass through (no cycle yet); Q5 catalog windows from retained
`ModelInfo`; Q6 `side_entry_points` in lh-server project; Q7 port needed
`messageMarkdown` pure fns in lh-core.

Dictation design (09 Dec 2026): oracle now has 5 engines (deepgram streaming;
parakeet/custom/openai/groq batch) — spec 06/03 Deepgram-only text is stale,
fix specs in-batch. STT1 token service+settings+custom-key store → STT2
streaming client+batch transcribe+pure assembly → STT3 GPUI capture (cpal,
linear resample first, no AEC — recorded risk) → STT4 local Parakeet
sherpa-onnx worker spike-gated (fallback: honest-unavailable deviation, never
silent Deepgram substitution). Delegated: token route keeps TS no-guard
asymmetry; model download pinned HF revision, existing TS-downloaded models
recognized by size.

G8 plugins design (09 Dec 2026): no `lh-plugin` crate v1 — manifest/types in
lh-core, record stores in lh-store (task records tab-indent byte-exact,
agent records trailing-NL), host in lh-server (`plugin_host.rs`, compile-time
native registry; JS community packages discovered/reported never executed),
per-turn contributions snapshot in lh-agent. P1 stores+host skeleton (faux
fixture) → P2 workers/agents + schema re-validation (closes D13/D41) → P3 core
plugins (Drawing → Coding → Flashcards → Rich) → P4 community DEFERRED.
Delegated defaults: core toggles default-disabled (parity), unsandboxed coding
runner kept with TS warning copy, hidden webview only for TeX/SMILES/ABC
engines, worker admission lives at engine seam (pool 8).

Status: V1+V2+V3 done. D18 demo discharged (visual interim remains, V4 next).
P1a (plugin stores/core) running; P1b host after F2d-pipeline frees `app.rs`.

**Wave H3/H5 (10 Dec 2026) — lh-http route-table completion.** H1/H2/H4 landed
(chats/chat/events/settings/models/keys/prompts/custom-provider/claude-code/
search); remaining Appendix A routes are H3 (jobs/activity/graph) and H5
(chat-extra: dismiss/steer/markdown/side-chats; stt; themes; subscriptions;
plugins). Six agents, disjoint new route files; `routes.rs` wiring is done
centrally by the orchestrator at integration (agents never edit it, `app.rs`,
spec, or this plan). Delegated defaults: App wrappers go in a new agent-owned
`lh-server` module file (`impl App`), one `pub mod` line in `lib.rs`; no new
crates/deps (graph-import multipart is hand-parsed bounded, restoring the TS
route preflight D44 deferred); subscriptions keep the desktop-owned-mode
unavailable shapes (no subscription cycle yet, D14 family); plugin-catalog
and the plugin documents/markdown route are implemented only if they are pure
host delegations in TS — otherwise deferred (community P4) with a deviation
line. Next after this wave: P3 core plugins (Drawing first). **P3 CANCELLED
(owner, 10 Dec 2026): do not implement the four core plugins as plugins —
rebuilding those features natively in Rust later is strictly better. The
P1/P2 plugin host stays (community plugins are a separate later decision);
core-plugin feature work (drawing pad, coding questions, flashcards, rich
code blocks) returns as native Batch-C/UI features, not via the plugin API.**
Next in dependency order after the H3/H5 wave: Batch C headless remainder
(plan-DAG layout in lh-core; math spike stays Codespace-gated) and the
subscription cycle design (D14 family), per the wave plan written at
integration.

Status (10 Dec 2026): H3/H5 wave landed — lh-http route table complete
except plugin-catalog + documents/markdown (D79/D80 deferred) and the
subscription enabled-branch (D77). D44/D47 discharged. New deviations
D77–D89 (incl. `SourcesChanged`/`record-changed` bus gaps D84/D89, fixing
App start plugin discovery D78). Spec 03 Appendix A corrected: render-
settings bodies are bare settings/null; sources POST has no emit finally.
Next wave: Batch C headless (plan-DAG layout port) + subscription-cycle
design agent + STT3/GPUI-capture textual wiring assessment.

**Batch C wave (10 Dec 2026, resumed session `ses_da2a91b09…` audit):**
H3/H5 committed `cbc9ee2` + pushed fork `loop`/`main` after clean-worktree
verify (prior session died mid-verify on ENOSPC — disk was 100%; freed
regenerable `lh-build`/`lh-verify-h3h5` targets). Owner corrections this
session: **max 3–4 subagents** (RAM — prior 6-agent waves OOM'd the box);
cargo jobs capped at 2 per agent; **math features are NOT Codespace-gated**
(owner, 10 Dec — supersedes the "math spike stays Codespace-gated" line
above; the 09 Dec math-spike agent in fact ran locally and got KaTeX ref
147 ok / 6 intentional-invalid before stopping, scratch lost with `/tmp`).
Wave: C1 math spike completion (RaTeX harness in scratch → `spec/spikes/math.md`),
C3 plan-DAG layout port into `lh-core` (09 Dec findings: oracle `dagre-d3-es@7.0.14`
≡ `dagre@0.8.5` bit-exact on fixtures; Rust `dagre 0.1.2` `tie_keep_first=true`
is the candidate; `curveBasis` port included), subscription-cycle design doc
(read-only). lh-app local build feasibility to be checked at C2 integration
time with jobs=2 (16-core box now, not the assumed 2-core laptop).

**C1 math spike done (10 Dec 2026):** RaTeX 0.1.16 integrate-as-is verdict
(`spec/spikes/math.md`): 149/149 valid corpus cases render (0 gaps), 0
security-bearing invalid renders (`\includegraphics`/`\input`/`\write18`
parse-rejected; `\href` label-only; no `<a`/`href=`/`<image>`/`<script>` in
163 SVGs — structural: `DisplayItem` has no link/image variant), heights
exact (2×2 matrix 2.40em = KaTeX strut; 3×3 Δ0.018em), median 7.3µs vs 2ms
gate. Deviations D90–D92. Next: C2 integration (thin `lh-ui-math` wrapper:
literal fallback + 300em clamp per D91; `InlineElement` baseline alignment
spike item 1.2 + `ratex-gpui 0.4.2` evaluation still open).

**C3 plan-DAG done (10 Dec 2026):** `lh-core::plan_layout` — Rust `dagre 0.1.2`
with `tie_keep_first=true` is **bit-exact (max delta 0.0)** vs both oracle JS
engines (`dagre-d3-es@7.0.14` ≡ `dagre@0.8.5`) on 18 fixtures incl. cycles,
crossings, CJK titles; `curveBasis` port includes d3-path 3-decimal rounding;
all §3.3#3 constants verified at oracle file:line. No deviation (parity
achieved); oracle-private constants exported `pub` for the UI layer.
**C2 step 1 done:** new `lh-ui-math` crate (zero `lh-*` deps): RaTeX wrapper
with `Rendered|Literal` outcome (exact source retained), post-layout 300em
clamp (D91 implemented; 10000em `\rule` refused), LRU cache keyed
`(tex, DisplayMode)`, recursion/expansion errors surface as `Literal` (no
panic, no `catch_unwind`). 37 tests pass. Remaining C2: `InlineElement`
baseline-alignment spike (item 1.2) + `ratex-gpui` evaluation + lh-app wiring.

**C2-step2 GPUI spike done (10 Dec 2026):** `spec/spikes/math-gpui.md`.
`ratex-gpui 0.4.2` compiles against locked `gpui-pre 0.3.15` (56s check,
jobs=2) but is **not adoptable as-is**: display-style-only layout, padded
total size only (no height/depth split), grayscale recolor hides
`\textcolor{red}`. Native hooks suffice: gpui-base `MarkdownPlugin`
claims `InlineMath`/`Math`, lh-app `TextView::markdown(..)` exposes
`.plugin(..)`; baseline mapping exact (`height_em × font_size`, ≤0.5
device-px quantization). **Route B chosen:** hand-rolled plugin over
`lh-ui-math` + `ratex-render` PNG cache (~300–450 LOC). Option-label
`calc(100%+0.4em)` cap not computable in-plugin (no container width) —
interim atomic wrap, deviation candidate recorded in spike.

**C4 merman spike done (10 Dec 2026):** `spec/spikes/merman.md`. Adopt
`merman =0.12.0` exact pin (0.12.3 breaks the feature combo:
`native-compact+outlined-svg` without `native-fonts` → E0432; subcrates
still resolve 0.12.3 under the facade — pin via lockfile), features amended
+`native-fonts, bundled-fonts`. Compile gate passes (release clean 261s
jobs=2, stripped +2M→41M binary). Corpus 71: 63 rendered, all 8 errors
intentional-invalid, 0 panics; median 142µs. **DrawList-first** wrapper
(synthesized classic frontmatter, null interactions per D94, `themeVariables`
from `--pele-*`), outlined→resvg fallback for mindmap/block/sankey.
Deviations D93–D96. Next Batch C items: lh-ui-mermaid wrapper crate,
C5 teach-check reveal in the dock batch.

**Subscription-cycle design done (10 Dec 2026, read-only):**
`spec/spikes/subscription-cycle.md` (736 lines). Key findings: TS cycle is
admission/durability/accounting only (no pedagogy); `usageWasAdmitted` is
object identity (`WeakSet` on `globalThis`) and cannot cross the sidecar JSON
seam — needs transient stripped wire annotation (DD-2); D10's synchronous-seam
problem does **not** transfer (dispatch is awaitable via existing host
round-trips), recommended topology is sidecar-resident cycle (DD-1, TS shape);
compaction has NO cycle instance — its delta is the `canStart` consent half
only (D14 reworded). Batches: **S1 (M)** protocol `background` field + core
scope types + registry skeleton (disabled) + compaction consent + D57
narrowing · **S2 (L)** sidecar bridges/streams/cycle + annotation consumers ·
**S3 (L)** owners/catalog/extraction engine leg/routes enabled-branch.
Delegated defaults DD-1…DD-8 recorded in the brief; owner decisions OD-1
(rule-6 exception expansion, gates S2 only), OD-2 credential custody, OD-3
GPUI sign-in UX, OD-4 ChatGPT OAuth shape flagged non-blocking. S1 queued
after the Batch C wave (file-collision avoidance with plan-DAG in lh-core).

**S1 done (10 Dec 2026):** protocol `AgentRunParams.background` (serde
default-false, omitted on wire when false — BYOK bytes unchanged; mechanical
`background: false` literals at 8 exhaustive sites) + DD-2 annotation const
reserved + `lh-core::subscription` scope/status/registry-skeleton types
(flip OFF) + exact `can_start_compaction` predicate (D14 consent half;
Claude-Code key half deliberately excluded) + wake refusal narrowed to
subscription providers (D57 scope half discharged). 688 scoped tests pass
(orchestrator re-verified). No persisted shape changed. Next: S2 (gated on
OD-1 owner decision) after Batch C completes.

**STT3 assessment done (10 Dec 2026, read-only):**
`spec/spikes/stt3-assessment.md`. Backend contract fully formed (mono
s16le 16kHz, 2048-sample frames; finals-only — no interim events, nothing
renders during recording; `finish()`=CloseStream+3s settle). lh-app side
greenfield behind the inert "Dictate" slot: no cpal in tree, insertion is
end-append (`join_dictation`, no cursor API needed). Plan: STT3a (M)
capture trait+cpal+linear resample+batch sink · STT3b (M) streaming wiring
(spawn-inside-Tokio trap; async finish-before-submit) · STT3c (S–M) RMS
meter + key handling. Five stale spec 06 spots listed in the assessment —
corrections ride the STT3a commit. STT3a queued after C2 leaves lh-app.

**C4 step 2 done (10 Dec 2026):** route-A DrawList-direct replay in lh-app
(`mermaid_plugin.rs`): typed `DrawList` + baked markers from wrapper
(`with_expand_markers(true)`, interactions nulled pre-parse), fence claim by
exact `lang=="mermaid"`, canvas replay of all 8 item kinds, outlined→resvg
fallback (transparent pixmap, no PNG round-trip). Deviations D104–D106.
lh-ui-mermaid 41 tests, lh-app 50 tests green (agent-run; orchestrator
re-verifying). Pan/zoom overlay + visual run still unverified/deferred.

**Session-end (10 Dec 2026):** owner stopped the loop. Everything committed
and pushed to fork `loop`/`main` at `64e902e`; tree clean, no partials, no
agents running. Local app rebuilt + reinstalled at owner's request (release
build from `64e902e`, jobs-capped; see installed binary timestamp). Disk:
watch — verify-worktree targets removed, main `target/debug` is the big
residue (~18G, regenerable). Resume: invoke `autopilot-loop` / say restart
the loop under the 3–4 agent + jobs=2 discipline; next queue: STT3c (meter +
keys), S2 (gated on OD-1), pan/zoom overlay + visual verification of math/
mermaid rendering, graph UI, dock motion (teach-check reveal).

**Wave (10 Dec 2026, resumed session):** queue = STT3c + C5 teach-check
reveal + pan/zoom stage (3 agents, jobs=2). Delegated defaults: STT3c meter =
48-cell/60ms ring polling executor `last_rms` (oracle width-fit cellCount
deferred — no container width in GPUI render; deviation candidate); keys =
root-div Mod+D toggle + Esc-cancel-only-while-dictation-active (never swallow
other Esc); keyless idle click deep-links to best existing Settings surface.
C5: reveal state in `QuestionDraft`; mount law `expanded=!requiresReveal`,
arrival-after-question via `reveal_arrival(wasQuestion)` from lh-core
`dock_state`; reading-thinking field above dock while reveal-pending, rides
submit as `readingThinking` only when requiresReveal (server already gates
applicability). Pan/zoom: pure math ported to lh-core `pan_zoom` (translated
`pan-zoom.test.ts`), GPUI shared stage shell in new lh-app `stage.rs` wired
for mermaid first (plan/image reuse later); 180ms settle animation deferred
if GPUI-awkward (deviation). Agents: STT3c `ses_da0af9dbdffe8xS4bvfdRtIlbs`,
C5 `ses_da0af9dbbffeVpfXH0G8YkY7eZ`, PZ `ses_da0af9db3ffeOs6w6D9bM9Do59`.
Status (10 Dec 2026): STT3c done (meter ring+60ms tick, Mod+D/Esc root keys,
keyless deep-link; D107–D109). C5 done (reveal gate + reading field; the
agent found native `readingThinking` had no carrier — fixed same wave in
lh-core `QuestionAnswer` + lh-agent `answer_tool_result` key order + lh-http
pass-through, so submit parity is complete; D110–D113 for the residue).
Pan/zoom: `lh-core::pan_zoom` pure port (9/9 `pan-zoom.test.ts` cases exact)
+ lh-app `stage.rs` state machine (8 tests) + presentation shell landed but
**unreachable from UI** — click→overlay wiring blocked on plugin callback
seam (no view Context in `MermaidPlugin::render`, D105 family; 6 constructor
sites) + no container-size feedback hook in gpui-pre. Wiring is the next
wave's first agent (inject `Arc<dyn Fn>` into plugin ctors, app_view overlay
state, measuring-canvas size feed). D114–D116. Next queue: PZ wiring, graph
UI phase 1, S2 (still gated OD-1).

**Wave 2 (10 Dec 2026):** PZ-wiring (owns app_view.rs + mermaid ctors +
transcript sites; measuring-canvas size feed is the known risk — if it
repaint-loops, fall back to reporting the precise blocker with the
callback plumbing landed), graph-UI component (new lh-app `graph_view.rs`
only; app_view hookup next wave by design, mirroring the stage.rs
precedent), visual-verification probe (scratch LH_DATA_DIR only, debug
build jobs=2, never touch/rebuild the installed app in
`~/.local/share/lh-rust`; timeboxed environment report if headless
capture is impossible). Agents: PZ-wire `ses_da0a39541ffebNFTTUJcfC6oQ5`,
graph-UI `ses_da0a39540ffe4GQM3muJcsr4F9`, VIS `ses_da0a3953fffeDdNoojYJrJRpUO`.
VIS done: headless sway+grim capture WORKED (`/tmp/opencode/lh-vis/`,
recipe reusable as standing gate). Math inline+block render correctly
(baselines sane at 200% crop). **Mermaid defect found:** node fill white +
text near-white on dark theme (~1.15:1, pixel-probed) — fix agent
`ses_da09fdf17ffe98MG64Nq5SwixB` on lh-ui-mermaid (fill ignores surface
token on DrawList route, hypothesis). Re-capture with same seed after fix.

Status (10 Dec 2026): VIS re-capture pending post-commit. Wave 2 landed:
PZ-wire (click callback at 6 sites, measuring-canvas size feed, wheel/drag/
step/fit live in stage overlay; runtime paint loop unverified — no input
injection headless), graph-UI phase-1 component (`graph_view.rs`, projection
+ canvas + oracle empty state; app_view hookup next wave), mermaid contrast
fix (`mainBkg` emission in lh-ui-mermaid prepare; fill now surface token,
geometry pinned identical; stroke token gap D117). Deviations D117–D120.
Next queue: graph hookup (app_view/home), stage live-check via VIS harness
if input injection becomes available, S2 (gated OD-1).

**VIS re-capture done (10 Dec 2026):** contrast fix confirmed visually +
pixel probe (node fill `srgb(255,255,255)` → `srgb(28,28,28)`;
`/tmp/opencode/lh-vis/shot-big-after.png`). Note: harness script must run
with cwd=repo root (sidecar discovery is cwd-relative).

**Wave 3 (10 Dec 2026):** graph hookup (owns app_view.rs/home.rs, runtime.rs
only if a bridge fetch method is needed), VIS harness adoption
(`scripts/headless-shot.sh` + extended seeds incl. teach-check reveal
capture; tooling only, no app behavior change), graph initial-layout pure
port (lh-core seeded-ring/initial positions for unpositioned nodes per
oracle; closes G-UI1 gap 3). Disk watch: 9G free — no new worktrees.
Agents: graph-wire `ses_da097a55bffeZAqb3LUs9g6hs5`, VIS2
`ses_da097a559ffeYDqfcvJqDMGhoS`, layout `ses_da097a54bffesN5dss7tDwcF1A`.
Status (10 Dec 2026): all three landed. Graph hookup (fetch on Ready/Home/
run-finished/deletion; Home renders canvas; D121). VIS harness committed
(`scripts/headless-shot.sh`); teach-check reveal VISUALLY PASS (invitation +
reading field captured); wide block math scales-to-fit instead of scrolling
(D122, fix queued); first-paint stable by t+2s. Initial-layout: settle-time
seeds were already ported; render-time ring law (`graph-view.tsx:185-219`)
ported to `lh-core::graph_initial_layout` with Node-verified pins (incl.
plain-`*` vs `Math.imul` trap); spec 04 §2.19 updated in-change. Next queue:
wide-math fix (math_plugin.rs), D110 reading-field dictation destination,
graph_view placeholder → `seed_missing_node_positions` consumption.

**Wave 4 (10 Dec 2026):** wide-math natural-width fix (owns math_plugin.rs;
VIS re-capture with lh-vis2 seed required), D110 reading-field dictation
destination (owns dictation.rs + question_card.rs claim sites), graph
placeholder consumption (owns graph_view.rs only; empty-ledger bootstrap
via incremental_layout if pure-callable, else reported). Agents: MATHWIDE
`ses_da08de553ffebXihE0NmCvd6Ww`, DICTREAD `ses_da08de544ffeZDq1RhZtEPmUPK`,
G-LAYOUT1 `ses_da08de51dffexnbJKaXOlPqd60`.
Status (10 Dec 2026): all landed. MATHWIDE (routing fix: sole-child `$$`
paragraph promotion + natural-width scroll wrapper; VIS PASS, D122
discharged). DICTREAD (QuestionReading destination + finish-then-reveal
gate; D110 discharged; post-reveal dock claim = new D123). G-LAYOUT1
(graph_view placeholder replaced by both oracle laws incl. empty-ledger
incremental_layout bootstrap; no residue). lh-app 100 tests green.
Next queue: D123 question thinking/answer dictation destinations, graph
detail card (phase 3), STT4 Parakeet spike (read-only).

**Wave 5 (10 Dec 2026):** D123 (owns dictation.rs + question_card.rs +
additive app_view), graph detail card (owns graph_view.rs + app_view.rs
additive + home.rs mount), STT4 spike (read-only, owns
`spec/spikes/parakeet.md` only). app_view additive-region discipline as
prior waves. Agents: DICTDOCK `ses_da0816fdaffe5BazXepTIXtiAE`, G-UI3
`ses_da0816fceffeuYfyssqTJNnZlw`, STT4 `ses_da0816fc8ffeh0jeWN6w4AvgWu`.
Status (10 Dec 2026): all landed. DICTDOCK (mode-decided dock destinations;
D123 discharged; executor now has Composer/Reading/Thinking/Answer).
G-UI3 (detail popover w/ oracle copy + nodeSessions law; anchored
placement/deep-links = 3b). STT4 spike ADOPT (`spec/spikes/parakeet.md`):
worker-process design, `sherpa-onnx =2.0.3` pinned (static needs
glibc≥2.43 → shared on Linux), model pinned rev `ed5d7456…` 670MB
CC-BY-4.0 download-at-runtime, RTF 0.07 probed; STT4a model service →
STT4b worker+supervisor → STT4c faces (discharges D62/D81). Integration
note: G-UI3's crate-wide `cargo fmt` churn on 5 unowned lh-app files was
reverted at staging (fmt-only, tests identical). Next queue: STT4a,
graph 3b (anchored card placement + dismissals + deep-links), D112
measured invitation preview.

**Wave 6 (10 Dec 2026):** STT4a (owns lh-server `local_stt.rs` new + additive
app/lib wiring; model service only, no sherpa dep, worker is STT4b),
graph 3b (owns graph_view.rs/home.rs + additive app_view; anchored
placement + dismissals + session deep-links), D112 (owns question_card.rs;
measured one-line preview). Disk 7.9G free — jobs=2, no new target dirs,
no model downloads (fake seams in tests). Agents: STT4A
`ses_da0773efcffedWPiHWL00u6JRC`, G-UI3B `ses_da0773efaffeuEuZKlPZCPX6o0`,
D112 `ses_da0773ebdffeCvTGpr63296gOH`.
Status (10 Dec 2026): all landed. STT4a (model service complete incl.
409 fence/single-flight/stall watchdog; transcribe 502 byte-identical;
lh-http faces still echo — STT4c). G-UI3B (anchored placement vs pure
height estimate D124; empty-click/Esc dismissals; session deep-links
chat-only D125). D112 narrowed (measured `...` truncation + source law;
math-glyph preview remains). D126 (lastError char slice). Integration
note: `cargo test -p lh-app -p lh-server` combined fails ~19 lh-server
sidecar-spawn tests at BOTH 70a271e and HEAD (pre-existing invocation
artifact — separate-package gates pass: lh-app 121, lh-server 116+all
binaries). Next queue: STT4b worker+supervisor, graph camera via stage,
STT4c http faces (after 4b seam).

**Session-end (10 Dec 2026):** owner stopped the loop mid-integration of
wave 6. Committed/pushed: fork `loop`+`main` at `73bda53` (wave 5). Wave 6
(STT4a model service, G-UI3B anchored card, D112 narrowed preview) is
**fully staged in the index, verified, but NOT committed**: verify-worktree
gates passed (lh-app 121, lh-server all binaries incl. 116 lib) after
bridging the worktree's missing oracle symlink + `sidecar/node_modules`
symlink (fresh worktrees lack both — lh-core tests include_str golden
fixtures, lh-server tests spawn the sidecar). Resume = commit the staged
diff as-is (message drafted in the stop inventory), remove
`/home/amogh/lh-verify-w6`, push fork loop:loop + HEAD:main. No agents
were running at stop. **Disk critical: 3.5G free, `target/` is 25G** —
prune regenerable `target/debug/incremental` (and stale verify trees)
before any resume build. Installed app (`~/.local/share/lh-rust`, from
`64e902e`) untouched by stopping. Upstream PR #1 frozen, untouched.
Resume: invoke `autopilot-loop` / say restart the loop; next session
audits partials first (this staged wave-6 diff is the resume point).

**Resumed (10 Dec 2026, wave 7):** audit found the tree clean — wave 6
was committed as `e7dd199` + README/session-end docs `a6d6b87`, pushed to
fork `loop`/`main` (the stop note above predates that commit; superseded).
Disk critical again (3.5G free): pruned regenerable `target/debug/incremental`
(→6.7G free); agents run `CARGO_BUILD_JOBS=2`, `CARGO_INCREMENTAL=0`, no new
worktrees/target dirs, no installed-app rebuild. Queue (3 agents, disjoint):
STT4b worker+supervisor (`lh-stt-worker` crate + `local_stt.rs` supervisor +
BatchDeps wiring), graph camera (oracle `graph-canvas.ts` d3-zoom law in
`graph_view.rs` + additive app_view/home state), STT4c HTTP faces (lh-http
`routes/stt.rs` delegations + App wrappers in a new lh-server module).
Delegated defaults: sherpa-onnx `=2.0.3`; Linux/Windows shared, macOS static
(spike §3.3); framed-pipe protocol + argv model dir + supervisor
`LD_LIBRARY_PATH` prepend on Linux (spike §4.1/§4.3, internal-only, no
deviation); xtask staging only if trivially additive, else reported deferred.
Graph camera persistence: oracle is browser-`localStorage`-only per-device
state (`lh.graph.camera.v1`, deliberately NOT the settings ledger) — no
persistence format is invented; transient camera + deviation suggestion if
no existing per-device KV seam is found. Graph camera law is the oracle's
free `{k,x,y}` d3-zoom transform (scaleExtent [0.02, 40]), NOT the
session-overlay floored-fit machine; stage measuring-canvas idiom may be
reused for size feedback only. STT4c: GPUI settings row + pre-mic gate stay
deferred to the dictation-settings batch (spike §4.5 follow-up), keeping
app_view single-owned this wave.

Status (10 Dec 2026, wave 7 landed): STT4b done — `lh-stt-worker` crate
(sherpa-onnx `=2.0.3` verified shared feature, macOS static / Linux+Windows
shared target-cfg) + `LocalSttService` supervisor (busy/timeout 300s/idle
300s/stop-in-remove, env allowlist, LD_LIBRARY_PATH prepend, discovery
env→sibling→PATH) + production BatchDeps wiring; D62 discharged; xtask
staging deferred (no `xtask/` exists — `scripts/package` follow-up pulled
beside the binary). STT4c done — local faces delegate to the service
(D81 discharged); integration dedupe kept the STT4a `parakeet_model_*`
wrappers and dropped STT4c's duplicate module. GCAM done — oracle
graph-camera law in `graph_view.rs` (extent [0.02,40], wheel
`exp(-ΔY·0.002)` pixel pin from `graph-canvas.ts:939-946`, dblclick
disabled, fit-once + center-anchor resize; fit/resize DO dismiss via
`zoomBehavior.transform` per oracle — brief assumption corrected by
agent, TS wins); transient persistence D127, instant glide D128. EVENTS
done — `RecordChanged`/`SourcesChanged`/`ActivityChanged` variants +
SSE mapping + parity-site emissions (D84 discharged; D89 narrowed —
`reconcilePluginQuestionCompatibility` has no Rust function yet).
STT4d done — GPUI pre-mic gate status-aware (D98 discharged; settings
row still deferred). Next queue: S2 subscription cycle (OD-1 delegated
DD-1 sidecar-resident per design), dictation-settings row batch,
plugin-question reconcile port, VIS re-capture of graph camera.

**Wave 8 (10 Dec 2026):** committed `fd6db1e` (STT4b/c/d + GCAM + EVENTS),
stage-verified in clean lh-stage (lh-app 130, lh-server lib 126, lh-http
56+27, worker 11+3+1ignored), pushed fork `loop`/`main`. Disk: shared-target
verify duplicated path-hashed artifacts (1.9G free) — pruned to newest-10
hash dirs per crate in `target/debug/build` (610 dirs, 11.5G recovered →
12G free); next verify should prefer its own target or accept the rebuild
cost consciously. Queue (3 agents, jobs=2): S2a subscription cycle slice
(sidecar-resident per design DD-1 + DD-2 wire annotation, sidecar/pi-protocol/
pi-client only — lh-server consumers are S2b), dictation settings row GPUI
(local-model Download/Remove + 1s poll states), plugin-question reconcile
port (closes D89 residual). Delegated defaults: OD-1 taken as the design's
DD-1 (rule-6 exception expansion in the D10 family, recorded as a pending
deviation for owner audit, not a gate); S2a scope cut recorded here before
launch (no lh-server edits this slice).

**Batch C completion queue (owner, 10 Dec 2026 — "complete the remaining
batch C items"):** audit found C0/C1/C2/C4 + PZ landed; remaining = (1)
C3-UI plan DAG rendering (lh-core `plan_layout` is bit-exact but lh-app
still renders title chips inline + a numbered list popup — `transcript.rs`
`render_inline_plan_card`/`render_plan_popup`), (2) G11 dock machine
(fold `COLLAPSE_DIST=96`/`EXPAND_DIST=16` + mutes, height budget +
`MIN_VISIBLE_LINES=3` scroll fallback, adaptive two-column width morph;
spec 06 §2.3 DockOverlay — WAAPI morphs have no GPUI primitive, expect
instant end-state deviations in the D128 family), (3) math/mermaid polish
residuals D97 (option-label width cap), D105 (mermaid Retry inert),
D100/D102/D106 (assess, likely remain deviations), (4) VIS verification
of plan/dock/stage states via `scripts/headless-shot.sh`. Plan-DAG agent
launched immediately (4th slot); dock + polish + VIS queue as wave-8/9
slots free. Plan marginalia fold-integration rides the dock agent.

Status (10 Dec 2026, waves 8+9 landed): S2a done — sidecar-resident
ChatGPT subscription cycle substrate (DD-2 annotation `lhUsageAdmitted` on
notification copies, BYOK wire unchanged; 72 sidecar tests); S2b (native
leg), S2c (Rust consumers: annotation-gated usage, durable commit/restore),
S3 (owners/writes/catalog/routes, OD-2 custody) remain. D134 recorded
(pending OD-1), G1 narrowed. Dictation settings row done (D135).
Reconcile ported + GET/dismiss doors wired at integration (D89 fully
discharged). Plan DAG GPUI done (D129–D133; VIS found blank-canvas defect
— aspect-height indefinite for %-children — fixed explicit-px, re-captured
1530+ colors). Dock G11 done (D136/D137; VIS found marginalia proxy
defect — fixed to oracle no-solver branch, re-captured flank paints under
default Full). Polish: D105 Retry wired (then render re-entrancy panic
found by VIS and fixed via gpui-Global slot — zero `entity().read` in
lh-app now); D97 blocked on paint semantics + dock-owned measuring seam
(follow-up design recorded in D97); D100/D102/D106 census updated rows.
VIS: settings/graph/math/mermaid PASS; collapsed bar + plan popup +
transient graph camera remain headless-unverifiable (no pointer injection).
Next queue: S2b native leg, S2c consumers, question-layout two-column
solver port (unblocks D97 measuring + adaptive widening), D97 paint-mode
probe, scroll-handle exposure in question_card (wheel forwarding).

**Wave 10 (10 Dec 2026):** waves 8+9 committed `d8deb2b`, stage-verified
(clean lh-stage: lh-core 374, lh-app 149, lh-server 126+3+17, lh-http
56+27, pi crates, sidecar 72), pushed fork `loop`/`main`. Disk pruned
again after shared-target verify (12G free). Queue (3 agents, jobs=2):
S2b native subscription leg (sidecar native bridge/stream/owner + main
engine branch + native-cause completion decision), S2c Rust consumers
(annotation-gated usage, durable commitStaged, restoreAutomatic wake,
consent re-pump — lh-server only), QLAYOUT pure question-layout solver
port in lh-core (solveColumns/stackedWidth/geometry; GPUI two-column
wiring is the follow-up slice, unblocks D97 measuring + adaptive widening).
Delegated defaults: S2b completes plugin-authority classification in JS
only if the spike's injectable-seam alternative isn't cleaner (agent
decides from spike §S2b, records choice); QLAYOUT is pure-only this slice.

**Session-end (10 Dec 2026):** owner stopped the loop. Committed/pushed:
fork `loop`+`main` at `d8deb2b` (waves 8+9: S2a, dictation settings row,
reconcile+D89 doors, Batch C completion — plan DAG/dock G11/D105/D97-blocked,
G10/G11 rows updated, D129–D137 recorded). Wave 10 (S2b/S2c/QLAYOUT)
halted mid-flight by STOP; partials uncommitted in the local tree and NOT
part of the push: S2b — `sidecar/pi-host/src/main.mjs` + `native-cause.mjs`
modified, new `native-bridge.mjs`/`native-owner.mjs`/`native-stream.mjs`
untracked; QLAYOUT — `crates/lh-core/src/question_layout.rs` modified;
S2c — no files touched yet (read/plan phase only). This PORT-PLAN wave-10
note + session-end note are also uncommitted (correct per stop protocol;
they ride the resume commit). Tree may not compile mid-wave-10 by design —
no verify build was run after the STOP. Installed app
(`~/.local/share/lh-rust`, Dec 10 08:26 build) untouched by stopping, and
predates waves 7–9 (contains ≤ `64e902e`-era code + wave-6-era rebuild per
earlier session note — do not mistake it for current tree). Upstream PR #1
frozen, untouched. Disk 12G free after newest-10 hash-dir prune.
Resume: invoke `autopilot-loop` / say restart the loop; next session
audits the wave-10 partials first (finish S2b/QLayout from partials,
relaunch S2c), then stage-verifies before committing.

**Resumed (11 Dec 2026):** audit — QLAYOUT accepted as landed (solver
pre-existed in lh-core; wave-10 added gated `Option` hook layer +
`layout_width` + fingerprint join; orchestrator re-ran lh-core
question_layout 26 + dock_state 18 green). S2b partial compiles against
the 72-test sidecar baseline (re-run green by orchestrator); native
modules + main branch exist, tests missing. Wave 10 resumed: S2b-finish
(tests + spike audit), S2c implement (lh-server consumers), QGW
(question_card two-column consumption of the solver + dock adaptedW
input — the GPUI slice QLAYOUT deferred). Disk 11G free.

**Session-end (11 Dec 2026):** owner stopped the loop. Committed/pushed
remains `d8deb2b` (fork `loop`+`main`, waves 8+9) — wave 10 is NOT
committed. Completed-but-uncommitted in tree: S2b (native leg, sidecar
110/110 incl. 38 new tests), S2c (Rust consumers, lh-server 340 green;
G1 discharged + D70/D14 narrowed centrally in spec), VIS3 harness
(`scripts/headless-shot.sh` injection flags + `vp-inject.c`/`wlr-...xml`;
collapsed bar + graph zoom VIS PASS, plan popup defect found).
Halted partials (STOP sent, one-line statuses received): QGW —
`question_layout_gpui.rs` (new) + `question_card.rs`/`composer.rs`/
`app_view.rs`/`main.rs`; lh-app test compile BLOCKED on `#[test]`
recursion-limit/stack overflow at `question_layout_gpui.rs:680`
(limit raised to 4096 in main.rs as workaround; resume = bisect/shrink
the test module or card restructure rather than ship the big limit;
final verification run interrupted). Popup-fix — `plan_view.rs` +
`transcript.rs` popup region + `app_view.rs` planDAG; definite-height
fix done and VIS-proven (560px card paints, wheel/step/X live), lh-app
test run interrupted mid-compile. S3a — protocol/pi-client/sidecar/
lh-server wires implemented (`subscription-change.mjs` +
`subscription-wires` tests new), sidecar test run in flight at halt,
Rust suites not yet run, registry flip NOT taken (audit pending).
Spec/PORT-PLAN edits for wave 10 uncommitted (ride resume commit).
Tree may not compile (QGW test-blocker) — no verify build after STOP.
Installed app (`~/.local/share/lh-rust`, Dec 10 08:26) untouched and
predates waves 7–10. Upstream PR #1 frozen. Disk 7.8G free (prune
hash dirs at resume before heavy builds).
Resume: invoke `autopilot-loop` / say restart the loop; next session
audits partials first (finish QGW compile blocker + popup-fix tests,
complete S3a suites + flip audit), then stage-verifies before committing.

**Wave 10 completed (12 Dec 2026):** QGW blocker root-caused — gpui-kit
`#[test]` macro glob-shadowed std's in the new test module (`use super::*`
pulled `gpui_kit::*`), rustc stack-overflowed in macro expansion;
`recursion_limit=4096` removed, explicit imports per in-repo precedent,
lh-app 157 green (149 + 6 QGW + 2 popup). S3a: native-protocol hang fixed
(harness `events[]` polluted by `subscription.change` `{}` frames; filter +
kill-all `after()`), sidecar 113/113, lh-server 340 re-verified with S3a
present. Flip audit verdict **keep OFF** (D140): no status-snapshot RPC,
no App-held registry, key leg hardcoded false, catalog merge + owner
control plane missing — S3 remainder is the next slice. Deviations
D138–D140 added; G1 residual discharged (S3a substrate), D57/D137 updated.
Next queue: S3 remainder (status RPC + App-held registry + key leg +
catalog merge → flip), D97 paint-mode probe, scroll-handle exposure in
question_card, VIS re-run of plan popup + two-column question card.

**C2 route B + C4 step 1 done (10 Dec 2026):** lh-app math plugin wired
(transcript 5 sites + question_card 6 sites + 2 option labels; hand-rolled
inline/block `MarkdownPlugin`s over `lh-ui-math` + `ratex-render` PNG cache,
baseline guard never emits invalid baseline, `\textcolor` preserved;
deviation D97 for the option-label cap). `cargo check -p lh-app` green
locally (3m01s cold, jobs=2) and lh-app tests 16/16 — local GPUI builds
confirmed. New `lh-ui-mermaid` crate (zero `lh-*` deps): D93–D96 duties
implemented, DrawList-first with interaction nulling, outlined fallback
behind fail-closed scan, 38 tests pass. Pins hoisted centrally
(`ratex-render`, `lh-ui-math` path, `merman =0.12.0` facade in workspace
deps; subcrates ride lockfile at 0.12.2 — decision in root Cargo.toml).
Unverified: visual run (block scroll under MaxContent measurement,
baseline appearance 12–24px, wide-formula first-paint raster).

**STT3a done (10 Dec 2026):** GPUI dictation capture core in lh-app —
`AudioCapture`/`FrameSink` seam with `ScriptedCapture` tests through the
production `CapturePipeline` (downmix → streaming linear resample → 2048
frames → `PcmAccumulator`), cpal 0.18.2 (hoisted; local ALSA 1.2.16 links,
CI `libasound2-dev` still to confirm), batch transcribe via bridge-derived
recording-time snapshot (no lh-server edit), end-append insert, oracle
toggle/cancel lifecycle by generation. Deepgram refused pre-mic honestly
(D98; streaming is STT3b), cancel discards generation-side (D99). Five
stale spec 06 spots corrected in-change. 33 lh-app tests pass (orchestrator
re-verifying); no real device opened in tests.

**STT3b done (10 Dec 2026):** Deepgram streaming live in GPUI — ordered
unbounded channel sink (never blocks capture callback), bridge-spawned
session on the existing `handle.spawn` mechanism (spawn-inside-Tokio trap
avoided), Start-after-mic-live ordering, Stop=finish-with-transcript,
Esc/cancel=discard (oracle two-gesture law), finish-before-submit gate
(`begin_finish_for_submit`, oracle `finishFor("main")`; cancel drops the
gated submit — flagged nuance vs oracle resolving finish-waiters on cancel).
Warm-token App-persistent via `Inner.deepgram_warm` (D64 discharged; socket-ready
`on_ready` still not folded in). D98 Deepgram half discharged. Remaining
dictation: STT3c (RMS meter 60ms, Mod+D/Esc keys; executor ready), STT4
Parakeet spike.

**C4-step2 replay spike done (10 Dec 2026):** `spec/spikes/mermaid-gpui.md`.
DrawList JSON is directly replayable (8 item kinds, path ops map 1:1 onto
gpui `PathBuilder`, explicit RGBA; TeX arrives as quadTo glyph paths).
Compile probe passes (57.6s check jobs=2, runtime construction 0 errors).
Dark/light geometry proven identical (closes C4 caveat). **Route A chosen:**
DrawList-direct canvas replay (~550 LOC) + route C outlined→resvg fallback
for mindmap/block/sankey (~150–250 LOC); route B dominated, don't build.
Wrapper fixes queued with implementation: typed `DrawList` alongside Value
(facade re-exports it), `with_expand_markers(true)` one-liner (bakes markers,
deletes replay placer). Deviations D100–D103. Pan/zoom overlay feasible with
existing primitives (deferred UI shell).

Demo/visual design (09 Dec 2026): V1 lh-media svg+annotation (resvg, headless) →
V2 lh-browser thin CDP client (system Chrome only per spec 07 Option A; new
unavailable wording + deviation since no Electron helper exists in Rust;
persistent serialized session; `setContent` spike delegated) → V3 demo runner →
V4 visual driver-loop. Delegated defaults: preserve TS visual unavailable-gate
quirk (fails without Chrome despite native resvg), unbounded iterations (TS
parity), puppeteer-style console formatting pinned by tests.

## Per-unit recipe (every unit, no exceptions)

1. Read the spec section + TS source + TS tests for the unit. Resolve *(verify)* marks
   by reading code; if semantics are ambiguous, stop and ask (AGENTS rule 2).
2. Rust test first, citing TS source + spec line (`// parity: …`).
3. Implement idiomatically (rule 8): typed `lh-core` values, `Value` only at the Pi
   seam, one owner per state, bounded channels, no `unsafe` without profile + fuzz test.
4. Bench before/after where a speed claim is made (criterion; harness added with A1).
   Where no speed claim: note "no measurable change expected" in the PR.
5. Log any behavior difference in `spec/parity-deviations.md` (same change, measured
   effect if speed). Run `cargo test --workspace --exclude lh-app`; `lh-app` via
   `scripts/remote` when touched. Draft PR, owner approves.

## First steps (Batch A1)

1. Read TS: `store/chats.ts` `appendTurnUsage`, contracts `TurnUsage`/`CallUsage`,
   chat-handler usage collector + append site, `cost-summary.ts` read path,
   `prices.ts`/`pricing.ts` pricer (where does Rust get Pi's pricing catalog?
   `lh-pi-client` `list_models` — verify cost fields ride along).
2. Rust: typed `TurnUsage`/`CallUsage` in `lh-core/src/chat.rs`
   (today `ChatRecord` is a `Map<String,Value>` passthrough; `turns` is preserved
   opaquely). Add typed append in `lh-store/src/chats.rs`: idempotent by `id`,
   single-writer per chat (per-chat lock already exists in `lh-server`; store-level
   append must be safe under concurrent calls — spec 01 test §400).
3. Wire collector in `lh-server` turn settlement (`turn.rs` `persistTurn` equivalent):
   one `CallUsage` step per model call, keyed by turn/message id exactly as TS.
4. Stats row in `lh-app` re-prices from `chat.turns` (fixes D11's wrong sum) — or
   defer UI to Batch C if pricing catalog access is missing; report which.
5. Update `spec/parity-deviations.md`: G1 → ported, D11 → resolved or narrowed.
