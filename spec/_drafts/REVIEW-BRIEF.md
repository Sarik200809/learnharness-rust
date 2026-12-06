# Review brief (read BRIEF.md in this folder first, then this)

You are reviewing ONE draft spec section written by a different AI model. Your job is to
make it correct and complete, not to restyle it.

## Decisions made since the drafts were written (apply them)
- **Frontend is fixed: GPUI + `gpui-kit` (Longbridge, https://github.com/longbridge/gpui-kit,
  crates `gpui-component`/`gpui-kit` 0.12.0, which pins `gpui-pre =0.3.15`).**
  `gpui-webview` 0.12.0 (a `wry` wrapper inside gpui-kit) EXISTS and is the webview path.
- Pi runs in a Node sidecar driven over NDJSON JSON-RPC on stdio. Pi owns the Agent loop and
  provider streaming; tools, hooks policy, persistence, jobs, graph move to Rust
  (see `07-architecture.md` in this folder).
- Backend: in-process Rust library (`lh-server`) + thin optional `axum` HTTP adapter.
- The knowledge-graph canvas uses d3-force physics (`src/core/layout.ts`); dagre is only
  for the plan DAG.

## What to do
1. Check the draft's claims against the TS source in
   `learnharness/` (read-only). Prioritize numbers,
   limits, defaults, status codes, file formats and state machines: a wrong number becomes a
   regression later.
2. Fix errors **in place** in your draft file. Add missing must-not-regress items you find.
   Resolve *(verify)* marks you can settle (remove the mark, add the citation); leave the
   rest.
3. Do not touch any other file.
4. Append a final section `## Review log (<your model name>)` listing: each correction
   (old → new, with source), each addition, *(verify)* marks resolved, and anything you think
   is still wrong but could not settle.
5. Final reply: 10-line summary of what you changed.
