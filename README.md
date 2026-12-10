# LearnHarness-RS

> [!CAUTION]
> # ⚠️ EXPERIMENTAL — EXPERIMENTAL!!!! ⚠️
> **This is an experimental, unfinished port. Do not trust it with data you care about.**
> Large parts of the app are not ported yet, behavior may differ from the real LearnHarness,
> and it may corrupt or lose your sessions. Only ever point it at a **copy** of your data
> (see [Data location](#data-location)). No support, no stability promises, no releases.
> For real use, run the original [LearnHarness](https://github.com/amosblomqvist/learnharness).

A Rust port of [LearnHarness](https://github.com/amosblomqvist/learnharness). Pi still runs the
agent, in a small Node sidecar (`sidecar/pi-host`); everything else is Rust. Read `AGENTS.md`
and `spec/00-overview.md` before changing anything. `PORT-PLAN.md` tracks what is being ported
and in what order; `spec/parity-deviations.md` records every deliberate behavior difference
from the TypeScript original.

## What works (10 Dec 2026)

- Desktop app (`learnharness`, GPUI + gpui-kit): session list, new teaching or practice
  session, streaming tutor replies, question cards (choice, multi-select, free text,
  "I don't know", confidence, skip; teach-phase checks start collapsed behind the
  "Check your understanding" reveal with a thinking-while-reading field), plan cards
  with the dagre plan graph, stop / retry, model picker, API keys, settings.
- Rendering: KaTeX-style math (RaTeX) inline and block — wide block formulas keep natural
  size in a horizontal scroll region — and Mermaid diagrams (merman, canvas replay with
  an outlined-SVG fallback), both visually verified headlessly. Clicking a diagram opens
  the shared pan/zoom stage (fit floor, wheel zoom-to-cursor, drag pan, step zoom).
- Turns: context compaction, usage/cost accounting, malformed tool-argument repair,
  background jobs that actually run (`research`, `pdf`, `demo`, `visual` subagents),
  image/`show_image` execution, PDF reading, side chats, and steer delivery.
- Knowledge graph: coverage tracking, extraction + audit pipeline, notes import, and
  the graph home view (canvas with oracle initial placement, click-select, node detail
  card, session deep-links).
- Plugins and themes: the native plugin host (compile-time plugins, workers/agents) and
  theme files. Community JavaScript/core plugins are not executed — see D68/D79 in
  `spec/parity-deviations.md`.
- HTTP API (`lh-http`, `learnharness-server` binary): the Next.js route table (chats,
  streaming events, settings, models, keys, jobs, graph, plugins transport, dictation)
  served by axum, for parity testing and headless use.
- Dictation: batch engines (OpenAI/Groq/custom) and Deepgram streaming, GPUI microphone
  capture (cpal, 16 kHz mono), a 48-cell level meter, Mod+D toggle and Esc-cancel. The
  on-device Parakeet model service is committed through its spike verdict (adopt,
  worker-process design); the engine itself is in progress.
- Command line (`lh`): the same turns without a window, for scripting and testing.
- Reads and writes the TS app's data files unchanged (chats, settings, `auth.json`,
  graph ledgers, job records) — round-trip fixture tests guard this.

Not ported yet / incomplete: subscriptions (design done, implementation gated), community
plugin execution and the plugin catalog, the Parakeet worker, dock fold morphs and
two-column layout, graph camera/search (see `spec/parity-deviations.md` G1–G11).

## Status

Experimental port in active development (autopilot loop, owner-delegated). Test suites
run per crate (`lh-core`, `lh-server`, `lh-agent`, `lh-app`, `lh-ui-mermaid`, `lh-http`)
plus the sidecar's Node tests; all green at the last commit. Visual rendering is gated
by `scripts/headless-shot.sh` (nested sway + grim captures) rather than a display.

## Data location

Same as the Electron app: Linux `~/.config/LearnHarness/{data,auth.json}`. Set
`LH_DATA_DIR` and `LH_AUTH_FILE` to use a different place. **Try it on a copy first:**

```bash
mkdir -p /tmp/lh-try && cp -r ~/.config/LearnHarness/data /tmp/lh-try/data
LH_DATA_DIR=/tmp/lh-try/data LH_AUTH_FILE=/tmp/lh-try/auth.json ./learnharness
```

## Run

Needs Node ≥ 22.19 on `PATH` (or `LH_NODE=/path/to/node`).

```bash
# from a packaged folder (out/learnharness-rs): binaries next to pi-host/
./learnharness             # desktop app
./learnharness --smoke     # open, load, print "SMOKE OK <n> chats", exit
./lh set-key OPENROUTER_API_KEY sk-...
./lh set-model openrouter deepseek/deepseek-v4.1-flash
./lh new "teach me Bayes' rule"
./lh answer <chat> <tool_call_id> --pick 1
./lh view <chat>
```

## Build and test

The GPUI app builds locally (cap parallelism on small machines:
`CARGO_BUILD_JOBS=2 cargo build -p lh-app`); heavy/Codespace builds still run through
`scripts/remote`. Create a Codespace with `scripts/codespace-setup` (about 10 minutes;
it checks out the TS oracle at `/workspaces/learnharness`) and delete it when done
(`gh cs delete -c <name> --force`).

```bash
cargo test -p lh-core -p lh-store            # cheap pure crates
cargo test -p lh-server -p lh-agent          # engine suites
cargo test -p lh-app                         # desktop app (local builds confirmed)
node --test sidecar/pi-host/test/            # sidecar (needs node_modules)
scripts/remote "cargo test --workspace"      # full suite on a Codespace
scripts/remote "cargo build --release -p lh-app -p lh-cli"
scripts/package    # pull the release binaries back and assemble out/learnharness-rs
```

Note: fresh git worktrees need two bridges before tests pass — the TS oracle sibling
directory (lh-core tests `include_str!` golden fixtures from it) and
`sidecar/pi-host/node_modules` (lh-server tests spawn the sidecar). Run
`cargo test -p lh-app -p lh-server` as separate invocations (the combined form trips a
pre-existing sidecar-spawn artifact in the lh-server lib tests).

Tests never touch real data or a real model: they use temp data dirs and Pi's scripted
faux provider.

## License

AGPL-3.0-only, the same as upstream LearnHarness, which this port is derived from (its prompts,
tool definitions and behavior are ported from the TypeScript code). See `LICENSE`. Bundled
fonts carry their own OFL licenses in `crates/lh-app/assets/fonts/`. This is an unofficial
port and is not affiliated with the LearnHarness project.
