# Parity deviations

Every deliberate difference between the Rust port and the TS app. One line each:
TS behavior → Rust behavior → why. **Status** is `pending` until the owner approves.

## Known gaps in the first working slice (06 Dec 2026)

These are features not ported yet, not design changes. They block M7, not M2.

| # | Area | TS behavior | Rust behavior now | Why | Status |
|---|---|---|---|---|---|
| G1 | Usage log | Every turn appends a row to the usage `turns` log | No usage log written | Not ported yet | pending |
| G2 | Compaction | Context is compacted past `compaction.threshold` | No compaction; long chats will hit the model's context limit | Not ported yet (spec 03) | pending |
| G3 | Jobs | Background jobs (extraction, title, imports) | None | Not ported yet (M3) | pending |
| G4 | Side chats | Side chats on a message | None | Not ported yet | pending |
| G5 | Knowledge graph | Graph extraction, coverage, notes import | None | Not ported yet (M4) | pending |
| G6 | HTTP API | 50 Next.js API routes + SSE | In-process `lh-server` API only; no HTTP adapter | Desktop app calls the library directly (spec 07) | pending |
| G7 | Media | Image/PDF attachments, vision slot | Text prompts only | Not ported yet (M3) | pending |
| G8 | Plugins, themes | Core plugins, theme files | None | Not ported yet (M6) | pending |
| G9 | Title | Title model refines the title after the first turn *(verify)* | Title is `titleFromPrompt` only | Not ported yet | pending |

## Behavior choices made without a TS reference (need owner review)

| # | Area | TS behavior | Rust behavior | Why | Status |
|---|---|---|---|---|---|
| D1 | Typing past an open question | *(verify)* | Sending a new message marks open question calls as dismissed (`details.dismissed: true`) before the user message | Pi needs a toolResult for every toolCall before the next user turn | pending |
| D2 | Retry after a failed turn | *(verify)* | Retry drops trailing assistant messages with `stopReason: "error"` from the context sent to the model; they stay in the saved file | Matches what the model should see; keeps the file append-only | pending |
| D3 | Probe handoff | *(verify against `src/core/` handoff code)* | After `probe_done`, a `probe-handoff` custom marker is saved and a teacher turn starts at once | Same visible result as TS in manual runs | pending |
| D4 | Lone surrogates in JSON | JS strings can hold half an emoji (a lone UTF-16 surrogate) and save it | `parse_ts_json` keeps it as a 2-char stand-in (U+FDD0 + a private-use char) and writes the original back byte for byte; the stand-in is visible to the UI and Pi if one ever occurs | Rust `String` must be valid UTF-8 | pending |
| D5 | Settings sanitizer | `save` cleans every settings field | Accessors treat invalid values as absent; `save` does not clean them yet | Not ported yet | pending |
| D6 | Tools the model sees | Full registry per agent (`src/agent/tools.ts`, `src/agent/tools/*.ts`) | Every tool that is sent matches TS byte for byte (text, schema, key order, registry order; pinned by `crates/lh-agent/tests/tool_decls.rs`). `research`, `pdf`, `demo`, `visual`, `show_image`, `list_sessions`, `list_propositions` are ported and pinned but not sent. When they are, `ToolSettings` also needs the TS job toggles and graph gate | Rust cannot execute them yet (G3, G5, G7) | pending |
| D7 | Prompt overrides | User prompt overrides in settings are applied | Ignored (TODO in `lh-agent`) | Not ported yet | pending |
| D8 | File tools limits | Full TS limits and file-access policy paths | Partial | Not ported yet | pending |
| D9 | Claude teacher prompt | Claude-family teachers get an extra `send_to_user` delivery rule and a guard against questions posed without delivered prose | Not added (`system_prompt` does not know the model family) | Not ported yet | pending |
| D10 | Tool argument repair | Badly encoded tool arguments (e.g. `options` as a string, `target: []`) are repaired before validation | No repair step; Pi may reject them first *(verify)* | Not ported yet | pending |
| D11 | Session cost in the stats row | Cost re-priced from `chat.turns` through Pi's pricing catalog | Sum of `usage.cost.total` saved on assistant messages (differs, e.g. $0.1153 vs $0.0209 on the golden teaching chat) | Turn usage log (G1) not ported | pending |
| G10 | Math, Mermaid, plan DAG, demos | KaTeX math, Mermaid fences, dagre plan graph, webview demos | Math shows as raw `\(…\)` text; plan shows node chips / a node list; demos show dispatch cards | Rendering spikes not done (spec 06 §3.3) | pending |
| G11 | Dock motion and layout | Fold/expand morphs, adaptive two-column question layout, reveal for teach checks | Static dock, single column, checks shown open | Not ported yet | pending |
