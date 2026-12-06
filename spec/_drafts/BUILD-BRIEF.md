# Build brief (read before writing code)

You are building one crate of LearnHarness-RS, a Rust port of the TypeScript app in
`learnharness/` (READ-ONLY reference: never edit it).
Read `AGENTS.md` first.

Tonight's goal: a **functional, tested vertical slice**: a learner can start a session, the
Pi agent probes/teaches with question tools, the learner answers, everything is saved in the
TS app's exact on-disk format, and a GPUI desktop app shows it. Not perfect: working.

## How to build and test (IMPORTANT)
- The laptop is weak. **Never run `cargo` locally.** Build on the Codespace:
  `cd the repo root && scripts/remote "cargo test -p <your-crate>"`
  (it rsyncs the tree and runs there; needs network). First build is slow (minutes).
  `scripts/remote "cargo check -p <crate> --message-format short"` for quick checks.
- Other agents build other crates at the same time; cargo may wait on a lock. That's fine.
- Only edit files inside your own crate directory (and files your task names explicitly).
  Do not edit other crates; if you need something from another crate, write it down in your
  final reply instead.
- Do not run `git commit`. The lead commits.
- Workspace deps are in the root `Cargo.toml` (`[workspace.dependencies]`); use
  `dep.workspace = true`. If you need a new crate, add it to your crate's Cargo.toml with an
  exact major version and say so in your reply.

## Style
- `thiserror` errors in libraries, no `unwrap()` outside tests.
- Doc comments name the TS source file each piece mirrors.
- Tests next to code (`#[cfg(test)]`) or in `tests/`. Use the golden fixtures in
  `learnharness/tests/fixtures/golden-data/` (reachable from a crate as
  `concat!(env!("CARGO_MANIFEST_DIR"), "/../../learnharness/tests/fixtures/golden-data")`).
- Chat records and Pi messages are `serde_json::Value` (with `preserve_order`), not structs,
  so they round-trip exactly.

## Final reply
What you built, the public API, test results (paste the summary line), anything left
undone, anything you need from another crate.
