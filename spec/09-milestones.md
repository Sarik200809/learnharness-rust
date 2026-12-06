# 09 · Milestones

The port runs **headless-first**: data layer, then the turn engine, then background work and
the graph, all proven against the TS oracle before the GPUI app depends on them. GPUI risks
are retired early by spikes in M0 so a bad surprise cannot arrive late.

Each milestone has an **exit gate**. A milestone is done only when its gate passes in CI; the
parity tracker (`spec/parity-tracker.md`) shows which TS tests and inventory lines are covered.

```mermaid
flowchart LR
    M0[M0 Foundations + spikes] --> M1[M1 Data layer]
    M1 --> M2[M2 Headless turn engine]
    M2 --> M3[M3 Background work, media, providers]
    M2 --> M4[M4 Knowledge graph + imports]
    M0 --> M5[M5 GPUI shell + session UI]
    M2 --> M5
    M3 --> M6[M6 Graph UI, settings, core plugins, themes]
    M4 --> M6
    M5 --> M6
    M6 --> M7[M7 Desktop release + cutover]
    M7 --> M8[M8 Later: community plugins + themes]
```

M3, M4 and M5 can run in parallel (different crates, different agents).

## M0 · Foundations and spikes

Build the workbench and retire the biggest unknowns.

- Cargo workspace with all crates from [07](07-architecture.md) §3.5 as empty shells;
  `Justfile`, `xtask` (`check-boundaries`, `ts-export`), `cargo-deny`, nextest, insta.
- CI: `quality` job (no `lh-app`) on Linux; `desktop` job building `lh-app` on all three OSes.
- `.devcontainer/` for Codespaces (heavy builds, TS oracle tests).
- **TS oracle pinned**: record the `learnharness/` commit in `spec/08-testing-and-parity.md`;
  a script that runs the TS app headless against a scratch data dir in a Codespace.
- **Scripted fake provider** format (JSONL of model steps) that both the TS oracle (via Pi's
  faux provider) and the Rust sidecar replay. See [08](08-testing-and-parity.md).
- **Parity tracker** generated from `learnharness/tests/` (one row per TS test file + spec
  inventory sections), committed as `spec/parity-tracker.md`.
- Create `spec/parity-deviations.md` (empty table).
- **Spikes** (each ends in a short written report in `spec/spikes/`, pass/fail + numbers):
  1. Pi sidecar: Node `pi-host` runs one Agent turn with the faux provider; one `ToolExecute`
     and one `finishTurn` hook round-trip to Rust over NDJSON stdio; abort mid-stream.
  2. GPUI + gpui-kit window on Linux **Wayland (Niri)**, X11, macOS, Windows: text input
     with IME, a scrolling list of 1,000 Markdown messages at 60 fps.
  3. `gpui-webview` on Niri/Wayland: sandboxed demo HTML inside a docked pane; popover above
     it; Escape/focus ownership; resize bridge.
  4. Math: render the TS app's math fixture set natively (chosen approach from
     [06](06-ui-design.md)) and compare against KaTeX screenshots.
  5. Byte-exact JSON: serde writer that reproduces `JSON.stringify(x, null, "\t")` output for
     the golden fixtures, including number formatting.

**Exit gate:** `just check` and `just test` green in CI; all five spike reports written; the
owner has reviewed spikes 2–4 (they can change the UI plan).

## M1 · Data layer (`lh-core` types, `lh-store`)

- Every file family in [01](01-data-and-storage.md): types, readers, writers, version guards,
  corrupt-line policy, atomic writes, file modes, `.lock` single-owner guard.
- Settings resolution and sanitization; auth store with env precedence.
- Graph-store init behavior (incl. deleting retired ledgers) reproduced deliberately.

**Exit gate:** golden fixtures load; every file family round-trips **byte-identical**; the TS
oracle reads Rust-written fixtures (differential test); all TS storage/settings/auth tests
mapped in the tracker.

## M2 · Headless turn engine

The core: one teaching session works end to end with no UI.

- `sidecar/pi-host` complete protocol; `lh-pi-client` supervision, crash → surfaced failure.
- `lh-agent`: prompt composition + overrides; prober/teacher/practitioner registries;
  question tools, `plan_init`, `probe_done`, `problem`/`conclude`, fs tools + sensitive-path
  guard, argument healing, narration guard.
- `lh-server`: admission order, liveness (409), write-ahead input, settlement, retry,
  steering, replay + live fan-out (100 ms coalescing), `/api/events`, compaction, usage and
  cost accounting.
- `lh-http`: chat/chats/settings/models/keys routes from Appendix A of [03](03-turns-streaming-and-recovery.md).

**Exit gate:** differential tests: scripted teaching session, practice session, abort, retry,
409 race, compaction, and restart recovery produce the **same saved chat files and the same
normalized event sequence** in TS and Rust. All class A/B tests for turns, prompts and tools
ported.

## M3 · Background work, media, providers

- Jobs, delivery (live steer + idle wake), restart recovery, worker FIFO admission (default 8).
- Research (search adapters + guarded fetch), PDF reader (`pdfium-render`), visual maker
  (`resvg`), demo builder + CDP verifier, learner images (`image` + `fast_image_resize`).
- Side chats with the delivery-watermark contract.
- Providers: API keys, custom OpenAI-compatible endpoint, ChatGPT and native subscriptions,
  Claude Code CLI bridge, remote model catalog, pricing.

**Exit gate:** job-delivery and side-chat differential tests; media outputs within the
tolerance set in [08](08-testing-and-parity.md); provider wire tests (fake CLI, fake HTTP)
pass; tracker rows for these areas ticked.

## M4 · Knowledge graph and imports

- Coverage fingerprint (**byte-exact**), extractor + auditor, deterministic merge and
  simplification, FIFO audit lock, checkpoints.
- d3-force layout settle port (positions stable for existing users).
- Notes import (limits, PDF → Markdown), source organization, deletions.

**Exit gate:** existing golden chats show **zero** uncovered tokens in Rust where TS shows
zero; differential extraction run with scripted provider produces identical ledgers; layout
settle matches TS positions within tolerance.

## M5 · GPUI shell and session UI

- App shell, window chrome, zoom (0.75–2.0), themes and appearance tokens, keyboard action
  registry with rebinding, interaction-layer stack (Escape ownership, focus).
- Home, session view: composer + thinking fields + citation chips, dictation (native audio
  capture → Deepgram), question/problem docks, streaming Markdown + code + math, plan DAG,
  artifacts (visual cards, image cards, demo webview pane), activity dock, side-thread
  window (floating/docked).
- Client session model: reattachment, bounded 409 recovery, one recovery attachment.

**Exit gate:** side-by-side screenshot review of every state listed in
[06](06-ui-design.md) at 1× and 2×, light and dark; class C tests ported as GPUI view-model
tests; owner sign-off on feel (typing latency, scroll, streaming).

## M6 · Graph UI, settings, core plugins, themes

- Knowledge-graph canvas and chains browser, notes import UI.
- Settings: every tab and row.
- Core plugins (flashcards, coding-questions, drawing-pad, rich-code-blocks) per the approach
  approved in [05](05-plugins-and-themes.md); saved type ids, tool names and record paths
  unchanged.
- Theme presets and custom themes (12 colors).

**Exit gate:** all remaining tracker rows ticked or listed in `parity-deviations.md` with
owner approval.

## M7 · Desktop release and cutover

- `cargo-packager` builds: macOS signed + notarized DMG, Windows NSIS, Linux AppImage + .deb.
- Auto-update from GitHub Releases; Linux `.desktop` repointing.
- **Same default data location as the Electron app** on each OS, so an upgrade finds the
  learner's data with no action.
- Single-instance lock; logs; crash handling; sidecar bundling and signing.
- Dogfood: owner uses the Rust app on a **copy** of real data for at least two weeks.

**Exit gate:** packaged smoke test on all three OSes; dogfood finds no data or behavior
regressions; owner approves cutover.

## M8 · Later

Community plugins (API strategy decided then), community plugin catalog, community themes,
and any UI redesign. Not started until M7 ships.

## Working in parallel with AI agents

- One agent per crate or per spec subsection. Agents never share a file in one round.
- Each task brief = spec section + TS source paths + the tracker rows it should tick.
- A different model family reviews each merged change against the TS source.
- Heavy builds and the TS oracle run in Codespaces, never two at once on the laptop.
