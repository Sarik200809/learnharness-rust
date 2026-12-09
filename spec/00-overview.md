# 00 · Overview

LearnHarness-RS is a full port of [LearnHarness](../learnharness/README.md) from
TypeScript (Next.js + React + Electron) to Rust. The TypeScript app stays in this
folder as the **reference implementation**: it is how we check the port has no regressions.

## What LearnHarness is

An agent harness for learning. AI agents:

1. **Measure** what the learner already understands (the *prober*).
2. **Plan** a dependency map from there to the goal (a Mermaid DAG, `plan_init`).
3. **Teach** one reasoning step at a time with predict/check questions (the *teacher*).
4. **Practice** with varied problems in separate sessions (the *practitioner*).

What is taught builds up in a persistent **knowledge graph** of propositions and reasoning
chains, which later sessions can read. Background workers do research, read PDFs, build
interactive HTML demos and draw annotated SVG visuals. Everything is saved as plain
JSON/JSONL files on the learner's machine.

Size of the reference app: about 90k lines of app code (≈43k `src/`, ≈42k `components/`,
≈19k plugins) and about 100k lines of tests in 467 files.

## Goals (in priority order)

1. **No regressions — parity is the floor.** Every user-visible behavior, limit, default,
   error and on-disk format survives. Existing data directories (`LH_DATA_DIR`) and auth
   files load with no migration step. "Regression" is defined in
   [Parity](#what-parity-means). On top of that floor, the port is expected to be a *better*
   app where Rust measurably allows it (owner vision, 09 Dec 2026): faster startup and local
   work (persistence, rendering, search), lower memory, and correctness by construction
   (ownership and types replacing runtime checks). Improvements are benchmarked and
   deviation-logged; see `AGENTS.md` rule 8.
2. **DevX: easy to work with and AI-native.** Most code will be written by AI agents, so the
   codebase is shaped for them: small crates with one job each, contracts written down next
   to the code, fast tests, deterministic fixtures, and a scripted fake provider so no test
   needs a real model or network.
3. **Replace both frontend and backend.** The end state has no Next.js, React or Electron.
   The UI is native Rust (GPUI, see [06](06-ui-design.md)); the backend is Rust
   (see [07](07-architecture.md)).
4. **Later, not now:** community plugins, the community plugin catalog, and community themes.
   The four **core plugins** (flashcards, coding-questions, drawing-pad, rich-code-blocks)
   ship with the app today, so they are *in* scope ([05](05-plugins-and-themes.md)).

## Fixed decisions

| Decision | Status | Notes |
|---|---|---|
| Pi (`@earendil-works/pi-agent-core`, `pi-ai` 1.7.0) stays the agent core | **Fixed** by owner | Rust drives Pi; Pi is not rewritten. Boundary in [07](07-architecture.md) and [02](02-agent-and-tools.md). |
| GPUI + `gpui-kit` (Longbridge) for the frontend | **Fixed** by owner (06 Dec 2026) | Chosen over Tauri/Dioxus with the risks in [07](07-architecture.md) known (fork pin to `gpui-pre`, webview limits on Wayland). |
| Backend stack | Proposed in [07](07-architecture.md) | Owner to confirm. |
| Data formats unchanged | Fixed (follows from goal 1) | [01](01-data-and-storage.md). |
| Licence AGPL-3.0 | Fixed | Same as upstream. |
| Optimize as you port | Fixed by owner (09 Dec 2026) | Idiomatic Rust and measured improvements ship per unit, parity-gated; not deferred to a post-parity pass. Replaces the earlier "no redesign during port" stance. `AGENTS.md` rules 1, 4, 8. |

## Non-goals

- Changing teaching behavior, prompts or pedagogy without an owner decision. Prompt files
  are copied, not rewritten. (Idiomatic restructuring of the Rust code around them is
  in scope; changing what the prompts *say* still needs the owner.)
- Unmeasured redesign. Improvements during the port are welcome — startup, memory,
  rendering, persistence, search, correctness by construction — but each carries
  before/after numbers and a parity-deviation line where behavior differs. Work that
  cannot be measured does not ship.
- New features that change product semantics. Bug fixes found during porting are logged in
  `spec/parity-deviations.md` (one line each, with the TS behavior) and fixed only after
  the owner approves them.
- Multi-user or web hosting. Like today, one local owner per data/auth profile.

## What parity means

A Rust feature is **at parity** when all of these hold:

1. **Data:** it reads every file the TS app writes for that feature, and the files it writes
   are read correctly by the TS app (two-way compatible, checked by round-trip fixtures).
2. **Contract:** every behavior listed in that feature's spec inventory has a passing test,
   and the test cites the inventory line.
3. **Differential:** where a black-box parity test exists ([08](08-testing-and-parity.md)),
   TS and Rust produce the same saved files and the same event sequence from the same scripted
   fake-provider run.
4. **UI:** the screen matches the TS app side by side at 1× and 2× zoom, in light and dark,
   for every state listed in [06](06-ui-design.md).
5. **Tracked:** the matching rows in the parity tracker (see [08](08-testing-and-parity.md))
   are ticked.

A difference that is deliberate (e.g. an Electron-only mechanism that no longer exists) is
written in `spec/parity-deviations.md` and approved by the owner.

## The spec

| # | File | Contents |
|---|---|---|
| 00 | [overview](00-overview.md) | This file |
| 01 | [data-and-storage](01-data-and-storage.md) | Every on-disk format, versions, settings, auth |
| 02 | [agent-and-tools](02-agent-and-tools.md) | Agents, tools, prompts, providers, subagents, the Pi cut line |
| 03 | [turns-streaming-and-recovery](03-turns-streaming-and-recovery.md) | Turn lifecycle, streams, jobs, side chats, compaction, API inventory |
| 04 | [knowledge-graph-and-imports](04-knowledge-graph-and-imports.md) | Extraction pipeline, graph store and view, notes imports |
| 05 | [plugins-and-themes](05-plugins-and-themes.md) | Plugin API v1, core plugins, themes |
| 06 | [ui-design](06-ui-design.md) | Every screen, component and interaction; GPUI mapping |
| 07 | [architecture](07-architecture.md) | Process model, backend stack, Pi boundary, crates, packaging, DevX |
| 08 | [testing-and-parity](08-testing-and-parity.md) | Test inventory and the no-regression strategy |
| 09 | [milestones](09-milestones.md) | Phased plan with exit criteria |

Each section has the same shape: **Scope → Current behavior inventory (the must-not-regress
list) → Rust design → Risks → Open questions → Parity tests.**

How this spec was made: each section was drafted by a separate AI agent reading the TS
source, then merged and edited by the lead. Claims not checked against code or a real source
are marked *(verify)*. Treat a *(verify)* as a task, not a fact.

## Source of truth

When the spec and the TS code disagree, **the TS code wins** for behavior, and the spec gets
fixed. When the TS docs (`learnharness/docs/`) and TS code disagree, flag it to the owner.
