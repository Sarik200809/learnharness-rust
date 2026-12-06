# Shared brief for spec drafters (read this first)

## The project
- **LearnHarness** is an "agent harness for learning": AI agents probe what a learner knows,
  plan a dependency map (Mermaid DAG), teach step by step with questions, run practice
  sessions, and build a persistent knowledge graph of propositions and reasoning chains.
- Reference implementation (TypeScript, public AGPL-3.0 repo):
  `learnharness/`. **READ-ONLY. Never edit,
  install, build or run anything in it.** `node_modules` is not installed.
- Today it is Next.js 16 + React 19 (UI and API routes in one Node process, about 60
  `app/api/**/route.ts` routes, SSE streaming) inside an Electron 44 desktop shell.
  Persistence is plain JSON/JSONL files under `LH_DATA_DIR` (no database).
  ~90k lines of app code, ~100k lines of tests (467 files in `tests/`).
- Start with `README.md`, `docs/architecture.md`, `docs/README.md`, then the docs and
  source for your area. The docs are dense and precise: treat every sentence as a
  behavior contract.

## The goal: a full Rust port
Owner's priorities, in order:
1. **No regressions.** Every user-visible behavior, every limit/number, every on-disk
   format must survive. Existing user data directories must load unchanged.
2. **DevX: easy to work with and AI-native** (agents will write most of the code:
   small crates, clear contracts, fast tests, fixtures, docs next to code).
3. **Replace both frontend and backend** (no Next.js/React/Electron in the end state).
4. Community plugins and community themes can come later (but say what that costs).

Fixed decisions:
- **Pi stays the agent core.** LearnHarness uses `@earendil-works/pi-agent-core` and
  `@earendil-works/pi-ai` 1.7.0 (TypeScript npm packages: provider streaming, Agent class,
  tool loop, events). Do not propose replacing Pi. The Rust app must drive Pi somehow
  (the architecture draft decides how; assume "Pi runs where it must, Rust owns the rest"
  unless your area says otherwise).
- Frontend is **probably GPUI** (Zed's Rust UI framework). Not final.
- Backend stack is **undecided**.

## Spec layout (so you know your boundaries)
| File | Topic |
|---|---|
| 00-overview.md | goals, non-goals, parity definition (lead writes) |
| 01-data-and-storage.md | every on-disk format, versions, ports, settings, auth |
| 02-agent-and-tools.md | agents, tools, prompts, providers, subagents, Pi usage |
| 03-turns-streaming-and-recovery.md | turn lifecycle, streams, jobs, side chats, compaction, full HTTP API inventory |
| 04-knowledge-graph-and-imports.md | extraction pipeline, graph store/view, imports, sources |
| 05-plugins-and-themes.md | plugin host API v1, core plugins, themes |
| 06-ui-design.md | every screen/component/interaction, GPUI mapping |
| 07-architecture.md | process model, backend stack, Pi boundary, crates, packaging |
| 08-testing-and-parity.md | test inventory and the no-regression strategy |
| 09-milestones.md | phased plan (lead writes) |

## Your output
Write ONE markdown file: `spec/_drafts/<your file>`.
Do not create or edit any other file. Use this structure:

1. **Scope**: what this section covers and what it leaves to other sections.
2. **Current behavior inventory**: the must-not-regress list. Be exhaustive and concrete:
   contracts, state machines, edge cases, error/status codes, limits and defaults (exact
   numbers), file paths. Cite the source file for each item (`path:line` where useful).
   This is the most important part. Bullet lists and tables, no padding.
3. **Rust design**: crates/modules, key types (sketch Rust structs/traits where it helps),
   crate choices with one-line reasons, how it talks to Pi / the UI / storage.
4. **Risks and hard parts**: what is genuinely difficult to port and why.
5. **Open questions for the owner**: decisions you could not make from the code. Do not
   guess design decisions; list them.
6. **Parity tests**: which existing files in `tests/` cover this area, and what new
   black-box tests the port needs.

Rules:
- Verify before you claim. Anything you did not check in code or a real source gets
  *(verify)* after it. Do not invent APIs, crate names or versions.
- Web research is allowed for Rust crates, GPUI, Pi. Never send anything from outside the
  project folder to any service.
- Plain, direct English. Short sentences. Tables where they help.
- Your final reply: a 10-line summary of your findings plus the path of your file.
