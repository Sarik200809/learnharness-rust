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
and `spec/00-overview.md` before changing anything.

## What works (first slice, 06 Dec 2026)

- Desktop app (`learnharness`, GPUI + gpui-kit): session list, new teaching or practice
  session, streaming tutor replies, question cards (choice, multi-select, free text,
  "I don't know", confidence, skip), plan cards, stop / retry, model picker, API keys.
- Command line (`lh`): the same turns without a window, for scripting and testing.
- Reads and writes the TS app's data files unchanged (chats, settings, `auth.json`).

Not ported yet: see `spec/parity-deviations.md` (compaction, jobs, side chats, knowledge
graph, media, plugins, themes, the HTTP API).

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

Rust builds of the GPUI app are heavy, so they run on a GitHub Codespace through
`scripts/remote`. Create one with `scripts/codespace-setup` (about 10 minutes; it checks out
the TS oracle at `/workspaces/learnharness`) and delete it when done
(`gh cs delete -c <name> --force`).

```bash
scripts/remote "cargo test --workspace"
scripts/remote "cargo build --release -p lh-app -p lh-cli"
scripts/package    # pull the release binaries back and assemble out/learnharness-rs
```

Tests never touch real data or a real model: they use temp data dirs and Pi's scripted
faux provider.

## License

AGPL-3.0-only, the same as upstream LearnHarness, which this port is derived from (its prompts,
tool definitions and behavior are ported from the TypeScript code). See `LICENSE`. Bundled
fonts carry their own OFL licenses in `crates/lh-app/assets/fonts/`. This is an unofficial
port and is not affiliated with the LearnHarness project.
