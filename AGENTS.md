# AGENTS.md: LearnHarness-RS

Read this file fully before doing anything in this folder.

## What this is

A full Rust port of **LearnHarness** (an AI agent harness for learning), aiming for zero
regressions. The TypeScript original lives in `learnharness/` and is the **reference
implementation (the oracle)**. Everything we build is checked against it.

| Path | What | Rules |
|---|---|---|
| `learnharness/` | TS reference app (Next.js 16 + React 19 + Electron 44), its own git repo | **Read-only.** Never edit, commit, `npm install` or build in it locally. Pinned to one commit (see `spec/08-testing-and-parity.md`). |
| `spec/` | The port spec: what to build and what must not regress | Read the relevant section before touching code. Keep it true (see "Spec upkeep"). |
| `spec/_drafts/` | Raw drafts and research the spec was built from | Background only. The numbered files in `spec/` win. |
| `crates/` | Rust workspace crates (created in milestone M0) | Dependency law below. |
| `sidecar/pi-host/` | Minimal TS package hosting Pi over stdio JSON-RPC (M0) | No LearnHarness logic in it, ever. |
| `xtask/`, `Justfile` | Build, codegen, packaging, parity tooling (M0) | |

Start with `spec/00-overview.md`, then the section for your task:

| Working on | Read |
|---|---|
| Anything touching files on disk | `spec/01-data-and-storage.md` |
| Agents, tools, prompts, providers, Pi | `spec/02-agent-and-tools.md`, `spec/07-architecture.md` §Pi |
| Turns, streaming, jobs, side chats, compaction, API routes | `spec/03-turns-streaming-and-recovery.md` |
| Knowledge graph, extraction, notes import | `spec/04-knowledge-graph-and-imports.md` |
| Plugins, themes | `spec/05-plugins-and-themes.md` |
| UI (GPUI + gpui-kit) | `spec/06-ui-design.md` |
| Crates, process model, packaging, tooling | `spec/07-architecture.md` |
| Tests and parity | `spec/08-testing-and-parity.md` |
| What to do next | `spec/09-milestones.md` |

## Golden rules

1. **No regressions — parity is the floor, not the ceiling.** Before porting a behavior, find
   it in the spec inventory **and** in the TS source. Port what the code does, not what you
   think it should do. Every number, limit, default, status code and error string is a
   contract. Deliberate improvements on top of parity are the point of this port (see rule
   8): they must be measured, gated, and recorded — never silently folded in.
2. **No guessing.** All design authority belongs to the owner (inherited from upstream
   `learnharness/AGENTS.md`). Designing idiomatically in Rust during the port — ownership,
   typed state machines, async and data-layout choices — is expected under rule 8 and is not
   "inventing a design". What still needs the owner: ambiguous behavior, a silent spec, TS
   code and docs disagreeing, or any change to teaching behavior, prompts or pedagogy. Stop
   and ask there; do not invent semantics to keep moving.
3. **TS code is the source of truth for behavior.** If the spec is wrong, fix the spec in the
   same change and say so.
4. **Deviations are recorded, then approved.** A deliberate difference from the TS app
   (including fixing a TS bug, or an optimization-driven restructuring) goes in
   `spec/parity-deviations.md` as one line (TS behavior → Rust behavior → why → measured
   effect where the claim is speed), in the same change, and the PR still waits for owner
   approval (draft-first, see "Git and PRs"). The blanket direction — build a better,
   optimized Rust app, optimize as you port — is owner-approved 09 Dec 2026; individual
   behavior changes are not pre-approved by it.
5. **Data compatibility is sacred.** Never change an on-disk format. The Rust app must read
   every existing `LH_DATA_DIR` / `LH_AUTH_FILE` unchanged, and the TS app must still read
   what Rust writes. Round-trip fixture tests guard this.
6. **Pi stays the agent core.** Pi (`@earendil-works/pi-agent-core`, `pi-ai`) runs in
   `sidecar/pi-host/`. The sidecar only hosts Pi and forwards hooks/tool calls to Rust. All
   LearnHarness rules (tools, hooks policy, persistence, jobs, graph) live in Rust. Sole
   exception (owner-approved 09 Dec 2026, deviation D10): `sidecar/pi-host/src/heal.mjs`,
   a synchronous mirror of `lh-agent::heal` at Pi's synchronous `prepareArguments` seam,
   which cannot await a host round-trip in Pi 1.7. Keep the two copies pinned by tests.
7. **Never touch real user data or real keys in tests.** Tests use temp `LH_DATA_DIR` and
   `LH_AUTH_FILE`, and the scripted fake provider. No test may hit the network or a real
   model.
8. **Optimize as you port, idiomatically, with numbers.** Rust is chosen for what it makes
   cheap and impossible: ownership-driven design (one owner per piece of state, actors over
   lock maps where that is cleaner), types and enums that make illegal states
   unrepresentable, bounded channels and backpressure in async code, typed values at crate
   boundaries (`serde_json::Value` only at the Pi protocol seam), zero-copy and pre-sized
   buffers in hot paths, and parallelism where the data is independent. Speed claims need a
   before/after benchmark in the same change; correctness claims need the parity tests for
   the unit. Profile first — model and network latency dominate turn time, so optimize
   startup, persistence, rendering, search and other local work, not the model's wait. No
   `unsafe` without a profile showing the need, a `// SAFETY:` comment, and a differential
   or fuzz test. Performance work that cannot be measured does not ship.

## Porting workflow (one behavior or one module at a time)

1. Read the spec section and the TS source file(s) it cites. Read the TS tests for it.
2. Write the Rust test first. Cite the source in the test:
   `// parity: learnharness/src/core/coverage.ts:42 — spec 04 §2.3`.
3. Implement idiomatically in Rust (rule 8). Keep the TS module's structure where it is
   sensible, so a reviewer can put the two side by side; restructure where ownership,
   types or async design measurably improve it, and say so in the PR.
4. Run the checks (below); for any performance claim, record before/after numbers in the
   PR. Tick the row(s) in the parity tracker (`spec/parity-tracker.md`, created in M0).
5. If you found a spec error or a TS/doc disagreement, fix the spec or ask.

## Crate dependency law

Lower layers never import higher ones. Cargo enforces this (`cargo deny` + `xtask
check-boundaries`); do not work around it with feature flags or re-exports.

```
lh-core        pure types, algorithms, storage traits (no IO, no tokio, no gpui)
  ↑
lh-pi-protocol lh-store  lh-media  lh-browser
  ↑               ↑         ↑         ↑
lh-pi-client    lh-agent (tools, prompts, subagents; gets storage through traits)
  ↑               ↑
lh-server      (composition root: turns, jobs, extraction, events)
  ↑
lh-http (axum adapter)   lh-app (GPUI + gpui-kit desktop)   lh-server-bin
```

The full table with forbidden dependencies is in `spec/07-architecture.md` §3.5.

## Build smart on weak machines

Assume a weak dev machine (2 cores, 16 GB RAM).

- Day-to-day: `cargo check -p <crate>` and
  `cargo nextest run --workspace --exclude lh-app`. These must stay fast.
- **Do not build `lh-app` (GPUI) or run the full suite locally** unless asked. Heavy builds,
  release builds and the TS oracle's test suite run in a GitHub Codespace (see
  `scripts/codespace-setup`) or CI.
- Never run two heavy builds at once.

## Commands

Created in M0. Until then they do not exist; do not pretend they do.

| Command | Does |
|---|---|
| `just check` | fmt check, clippy, boundary check (no `lh-app`) |
| `just test` | nextest over all crates except `lh-app` |
| `just test-app` | `lh-app` tests (Codespace/CI) |
| `just ts-bindings` | regenerate sidecar protocol types from Rust (`ts-rs`); CI fails on drift |
| `just parity <area>` | run differential tests for an area against the TS oracle |
| `just dev` | run the desktop app against a scratch data dir |

## Code style

- Small files and small crates. One module = one concept from the spec.
- Errors: `thiserror` in libraries, `anyhow` only in binaries. No `unwrap()` in library code.
- Every public type or function that mirrors a TS contract gets a doc comment naming its
  TS source path.
- Serde types for on-disk files must round-trip unknown fields and keep key order
  (details in `spec/01-data-and-storage.md`).
- Logging with `tracing`, span per `chat_id` / `run_id` / `job_id`. Never log secrets,
  keys, or full prompts at info level.
- Plain, direct English in docs and comments.

## Spec upkeep

- The spec describes **current TS behavior + the Rust design**. When you learn something the
  spec lacks, add it in the right section's inventory, with the TS source citation.
- `*(verify)*` marks an unchecked claim. Check it before relying on it, then remove the
  mark and add the citation.
- Open questions live at the end of each section. Do not resolve them yourself; the owner
  does.

## Git and PRs

- This folder (`learnharness-rust`) and `learnharness/` are separate repos. Never commit to
  `learnharness/`.
- Commit per logical change; message says what and why.
- Pull requests: open as **draft** first; the owner approves before it is marked ready.
- End every PR description with `Assisted by <model> in <harness>` naming the model and tool
  that actually did the work.
- Never commit secrets, `.env` files, auth files or real user data.
