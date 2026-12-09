---
name: autopilot-loop
description: Run the autonomous multi-agent porting loop for LearnHarness-RS — pick the next batch from PORT-PLAN.md, orchestrate ~5 parallel subagents on disjoint files, verify, commit, and merge directly into the fork. Use when asked to continue/restart the loop, keep going unattended, port the next features, or work the plan without owner review. Owner is AFK by default: never ask questions; take documented delegated defaults and log them.
---

# Autopilot loop (LearnHarness-RS)

The owner delegates entirely: **never ask the owner questions.** Ambiguities are
resolved by reading the TS oracle (TS code wins) or by taking the documented
delegated default and recording it in `PORT-PLAN.md` / `spec/parity-deviations.md`
(status `pending` is an audit trail, not a blocking gate). The loop is
disciplined, not improvisational: parity tests, byte-exact formats, and
clean-tree verification are what make unattended work safe.

## Read first every session (in this order)

1. `AGENTS.md` — golden rules (already loaded by harness; re-read if stale).
2. `PORT-PLAN.md` — batch order, delegated defaults, per-batch status.
3. `spec/parity-deviations.md` — open deviations D1…Dn (never renumber; append).
4. `git status` + `git log --oneline -5` — tree may hold halted partials from a
   previous session; treat them as the starting state to audit, not discard.
5. The spec section for the task (`spec/00`–`09` per AGENTS.md table) **and**
   the TS source files it cites **and** their TS tests. No guessing.

## State of the world (as of skill creation, 09 Dec 2026)

- Repo: `Sarik200809/learnharness-rust` (upstream, read-only in practice).
  Working fork: `amoghu1s1/learnharness-rust` — branches `loop` and `main`
  track the loop tip; **merge directly into fork `main` every wave**
  (fast-forward push). Upstream PR #1 is frozen historical — do not update
  it unless the owner asks. Never push to upstream `origin` directly.
- Oracle: `learnharness/` @ `f3622a82` (gitignored, separate repo). Read-only:
  never edit / `npm install` / build in it. Scratch copies go to `.scratch/`
  or `/tmp/opencode/` (rust-anything recordings run on scratch copies only).
- Installed app: `~/.local/share/lh-rust/` from an older commit; **never
  rebuild/reinstall unless explicitly asked.** `lh-app` is never built
  locally (Codespace/CI only per AGENTS.md) — GUI edits are textual,
  flagged compile-unverified.
- Build trees: `/home/amogh/lh-build` (release worktree), `/home/amogh/lh-stage`
  (verification worktree). **Never put cargo targets on `/tmp`** (7.7G tmpfs).

## The loop

### 1. Reconcile
- `git status` — identify committed vs partial state. Halted partials from a
  previous session are resumable: audit them against the batch scope, keep
  what verifies, finish what doesn't.
- Quick sanity: `cargo test -p <touched crates>` scoped (never two heavy
  builds at once; never `--workspace` casually — it's minutes).

### 2. Plan the wave
- Next batch from `PORT-PLAN.md` dependency order. Analyze the oracle area
  first (file sizes, TS tests, spec section, open `(verify)` marks — resolve
  by reading code). Big unknowns (>1 day uncertainty) get a **read-only
  design agent** first; its report becomes the implementation brief.
- Record delegated defaults in `PORT-PLAN.md` *before* launching (tolerances,
  fallbacks, scope cuts). Deviations discovered mid-flight go in
  `spec/parity-deviations.md` in the same commit, never silently.

### 3. Launch subagents (~5 concurrent)
Partition by **disjoint file sets** — one owner per file. Shared files
(`app.rs` EOF appends, `lib.rs` mod lines) are the recurring collision:
instruct "read fresh before editing, additive regions only", and expect to
hunk-filter at commit time (below). Hot files (`turn.rs`, `extraction.rs`,
`jobs.rs`, `app.rs`) get exactly one owner per wave.

Brief template (self-contained; subagents start with zero context):

```
Task + batch id. AGENTS.md rules. Oracle read-only.
CONTEXT ALREADY ESTABLISHED (trust, verify cheaply): <findings, prior waves>
READ FIRST: <spec sections + TS files:lines + TS tests>
IMPLEMENT: <numbered contract, exact strings/shapes, edge laws>
YOU OWN: <files>  DO NOT touch: <siblings' files, spec, PORT-PLAN>
TESTS: <translate which TS tests, where they live, citation format>
Run: export PATH="$HOME/.cargo/bin:$PATH"; cargo test -p <crates> ...
REPORT BACK: files changed, test counts, evidence (file:line), suggested
deviation lines (do NOT edit spec), blockers. Concise.
```

Pure single functions (no imports, deterministic) go through
**rust-anything** first: `bridge` on a scratch oracle copy → `record`
(+ `--inputs` for branch coverage to 100% lines) → port `src/port.rs` →
`diff` must be N/N → `gate` must pass. Bench across the napi bridge is
meaningless for tiny functions (9× slower crossing); the Rust port is then
integrated in-process where no bridge exists. Never run rust-anything
write operations inside the real oracle.

### 4. Integrate a finished agent
1. Read its report; skim the diff (`git diff <files>`). Check claims against
   code (test counts, line citations) — agents can be wrong.
2. Deviations: apply centrally to `spec/parity-deviations.md` (append-only
   numbering; discharge by rewriting the row text, keep the number).
3. Update `PORT-PLAN.md` batch status + any new delegated defaults.

### 5. Commit (the fragile part — filtered staging rules)
- Prefer **whole-file staging** when the agent owns the whole file.
- Multiple agents append `impl App` blocks at EOF of `app.rs`: they merge
  into ONE diff hunk. Filter by extracting the agent's block by its section
  marker comment (`// ─── name (TAG) ───`) and appending to HEAD text via
  `hash-object`/`update-index --cacheinfo` — never trust keyword-filtered
  mega-hunks (exclusion substrings like `side` in "outside" silently drop
  hunks; adjacent-field hunks amputate declarations).
- `Cargo.lock`: stage whole only when no agent is mid-flight on manifests;
  otherwise filter by package names and verify with `cargo test --locked`.
- **Always stage-verify before committing**: fresh worktree at HEAD +
  `git diff --cached | git apply` + scoped `cargo test`. HEAD must compile
  standalone in a clean tree — the main tree masks missing hunks because
  partials from other agents complete the picture. (Two incidents shaped
  this rule: dropped `DisplayOption` alias removal and `Inner` field
  declarations. Whole-file supersets + clean-worktree verification are
  the fix.)
- Revert pure-fmt churn on files no wave owned (`cargo fmt -p <crate>`
  reformats everything; keep diffs reviewable).
- Message: what + why + deviation ids; end with
  `Assisted by Muse Ember 1.1 Free in OpenCode`.
- Push: `git push fork loop` then fast-forward `git push fork HEAD:main`.
  Never open/update upstream PRs unless asked.

### 6. Relaunch
Refill freed slots from the queue immediately. Keep ~5 concurrent. Update
the owner only via background-result handling — no check-in questions.

## Standing disciplines (from AGENTS.md, condensed)

- TS oracle is truth for behavior; spec wrong → fix spec in same change, say so.
- Data compatibility sacred: never change on-disk formats; round-trip tests.
- Tests: temp data dirs + faux provider only; no network/real keys in tests.
- Parity test first, with citation `// parity: learnharness/<path>:<line> — spec NN §x`.
- No `unwrap()` in library code; `thiserror` libs / `anyhow` bins; no
  `unsafe` without profile + `// SAFETY:` + differential fuzz test.
- Profile before optimizing; speed claims need before/after numbers in the
  commit/PR text; model/network latency dominates turns — optimize local
  work (startup, persistence, rendering, search), not the model's wait.
- Heavy builds (lh-app, release, oracle suite) run in Codespace/CI only,
  never two at once.

## Stop function (exact procedure)

When the owner says stop (any phrasing: "stop here for now", "we'll stop"),
execute in this order — no judgment calls, no final tidy-up commits:

1. **Halt every running subagent first.** Send a STOP follow-up to each live
   session ID **copied verbatim from its launch result** (never guess an ID
   from memory — a wrong ID either errors "session not found" or, worse,
   restarts a finished session with the STOP text; if an ID is not found,
   note it and move on — that agent will idle-finish into uncommitted
   partial state, which step 3 records). Exact STOP prompt:

   > STOP immediately. Owner is wrapping up. No further edits or builds.
   > Leave partial work uncommitted exactly as-is and reply with a one-line
   > status of files touched.

2. **Freeze.** From the stop instruction onward: no commits, no pushes, no
   rebuilds/reinstalls, no new subagent launches, no "quick verification"
   builds (the tree may be mid-edit broken by design). The **only** write
   permitted is step 3's plan note.
3. **Record state.** Append a session-end note to `PORT-PLAN.md` (what is
   partial and resumable, what is committed exactly where) — that edit may
   itself sit uncommitted until the resume commit; that is correct.
4. **Inventory, read-only.** `git status --short`, `git log --oneline -3`,
   `git ls-remote fork main loop` (or equivalent). Name precisely: fork
   branch tips, upstream PR state (frozen — do not update/close it), what
   the installed app contains vs what is only in the tree (`~/.local/share/lh-rust`
   is not rebuilt by stopping), and each halted agent's partial files.
5. **Report once, plainly:** what's committed/pushed where, what's partial
   and resumable, what's installed, and the one-line resume instruction
   ("invoke `autopilot-loop` / say restart the loop; next session audits
   partials first"). Do not ask questions.
6. **After stopping, stay stopped.** Late background results from halted
   agents arrive as harness messages: acknowledge each in at most a line
   (what partial state it left), never integrate, commit, or launch
   follow-up work from them. A second "stop" is a no-op — already stopped.

Partial state in the tree is the resume point — next session audits and
finishes it (see Reconcile).

## Verification cheat sheet

```bash
export PATH="$HOME/.cargo/bin:$PATH"
cargo test -p lh-core -p lh-store            # cheap pure crates
cargo test -p lh-server -p lh-agent          # engine suites
cargo test --workspace --exclude lh-app      # full non-app gate (minutes)
node --test sidecar/pi-host/test/            # sidecar (needs node_modules)
cargo test --locked -p <crate>               # lock consistency check
```
