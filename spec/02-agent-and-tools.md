# 02 - Agent and tools

## 1. Scope

This document specifies the current LearnHarness agent/runtime behavior for:

- Prober, teacher, practitioner/practice, side-question, plugin, and background-agent composition.
- Agent tools, tool validation/healing, file and image limits, and sensitive-path policy.
- Prompt composition and prompt overrides.
- Model slots, providers, subscriptions, Claude Code, custom endpoints, model catalog, and pricing behavior.
- The cut line between `@earendil-works/pi-agent-core` / `pi-ai` and Rust-owned application logic.

It leaves HTTP route inventory, turn/stream transport, knowledge-graph storage, plugin UI/transport details, and GPUI screen design to the other section drafts. It assumes the fixed decision that Pi remains the agent core and can run in a Node sidecar.

## 2. Current behavior inventory

### 2.1 Agent phases and registries

| Item | Exact behavior | Pi/app split | Source |
|---|---|---|---|
| Teaching session phase | A normal teaching chat starts as `prober`. A successful `probe_done` call and matching result switches later turn construction to `teacher`; bare/refused calls do not. | Pi: native `Agent` loop and tool-loop state. App: phase seam in persisted transcript. | `src/agent/teacher-agent.ts`, `src/agent/tools/probe.ts`, `docs/architecture.md` |
| Prober | Built from a fresh Pi `Agent` per turn from saved history. Tools: chosen quiz mechanic, `ask_user_question`, read/ls/find/grep, `probe_done`, research/PDF; graph readers only when master graph + graph-tools switches are enabled. | Pi: `Agent`, `AgentTool`, stream, tool calls. App: registry and phase validation. | `src/agent/tools.ts`, `src/agent/teacher-agent.ts` |
| Quiz mechanic: choice | Prober gets `probe`; teacher gets `quiz`. Choice probing has no `nodeId`; teaching `quiz` requires `type` (`predict` or `check`) and live plan `nodeId`. | Pi: TypeBox tool declarations and Pi tool loop. App: cross-field/live-map validation. | `src/agent/tools.ts`, `src/core/question-core.ts` |
| Quiz mechanic: free recall | `explain === true` arms `explain` for teacher and `recall` for prober. These are replacements, not both tools. Quiz/explain switches are mechanics, not toggleable tools. | Pi: tool schema and loop. App: settings resolution and committed-answer validation. | `src/agent/tools.ts`, `src/core/pending.ts` |
| Teacher | Tools: active quiz/explain, `ask_user_question`, read/ls/find/grep, `show_image`, `plan_init`, research/demo/visual/PDF. Practice-specific tools are absent. | Pi: tool loop. App: registry, plan/gating, dispatch. | `src/agent/tools.ts` |
| Practitioner/practice | The practice agent starts from the practice prompt on turn one. Tools: `problem`, `conclude`, read/ls/find/grep, research/PDF, and graph readers under the graph gate. Demo/visual are not available. Ordinary practice settlement skips extraction. | Pi: Agent loop. App: practice gate and problem semantics. | `src/agent/tools/practice.ts`, `src/agent/teacher-agent.ts`, `docs/architecture.md` |
| Plan | `plan_init` accepts a Mermaid subset and replaces the whole plan. It does not mutate individual nodes. Node ids are lowercase permanent slugs matching `[a-z0-9]+(?:[-_][a-z0-9]+)*`. The parser supports `graph|flowchart` headers and TD/TB/LR/RL/BT; titles are single-line; subgraphs/styles/classes are rejected. | Pi: tool call. App: parser and DAG validation. | `src/agent/tools/plan.ts`, `src/agent/tools/mermaid-plan.ts`, `src/core/plan-tree.ts` |
| Plan DAG limits | 5-15 nodes is prompt doctrine, not a schema limit. Enforced invariants: unique node ids, non-empty titles, known edge endpoints, no self-loops, no duplicate edges, acyclic graph. | Pi: none. Pure app/core. | `src/core/plan-tree.ts`, `src/agent/tools/plan.ts` |
| `probe_done` | Input: one assessment object with `strands` min 1 plus optional summary. A strand has `strand` and `assessment`. It refuses unresolved questions or an already-concluded probe. A matching success queues the teacher handoff and cleanly ends the turn. | Pi: tool call and turn stop. App: persisted assessment, liveness/handoff recovery. | `src/agent/tools/probe.ts`, `src/core/contracts/probe.ts`, `docs/architecture.md` |
| Mixed question/probe batches | A clean question batch stops. An invalid/question batch does not stop, so the model can retry. In a probe batch, any matching successful `probe_done` stops even if another tool in the batch fails. | Pi: native tool-result loop plus finishTurn hook. App: stop predicate. | `src/agent/teacher-agent.ts` |
| Turn/max count | No maximum-agent-turns net for teaching turns; subagents may have role-specific/optional turn caps. | Pi: agent loop. App: stop policy and subagent options. | `src/agent/teacher-agent.ts`, `src/agent/subagents/pi-run.ts` |

`CONVERSATION_TOOL_NAMES` reserves question tools, toggleable job tools, `probe_done`, read/ls/find/grep, plan, graph readers, practice tools, and `send_to_user` even if settings or mechanics hide their registry entry.

### 2.2 Tool availability and toggles

| Setting/key | Default/behavior | Agents |
|---|---|---|
| `agent.tools.research` | Explicit `false` removes research. Otherwise enabled. | Prober, teacher, practice |
| `agent.tools.demo` | Explicit `false` removes demo. Demo is not in prober/practice registries. | Teacher |
| `agent.tools.visual` | Explicit `false` removes visual. Visual is teacher-only. | Teacher |
| `agent.tools.pdf` | Explicit `false` removes PDF. | Prober, teacher, practice |
| `agent.tools.explain` | `true` replaces choice quiz with free recall. | Prober and teacher |
| Always-on | `quiz/probe/recall/explain`, `ask_user_question`, read/ls/find/grep, plan, and `probe_done` are not toggleable. | Per registry |
| Graph tools | Require graph master switch and `agent.graphTools`; if absent, graph tools are not registered. | Prober/practice |

These settings resolve server-side and absent/undefined means enabled. Unknown tool settings are generally rejected by the settings write path; mechanics keys are separately writable.

### 2.3 Claude-family `send_to_user`

| Item | Exact behavior |
|---|
| Availability | Only Claude-family models: provider is `claude-code` or model id contains `claude`, ignoring explicit caller tool registries. Applies to prober and teacher, not practice. |
| Tool | `send_to_user(message)`; nonblank whitespace-free text, Markdown/LaTeX. It does not end the turn. |
| Result | Text result: `Message received for display.` It remains in native history and is projected as learner-facing prose. |
| Guard | Teacher-only. At most 2 narration blocks per run. A question following narration without a valid prior `send_to_user` prose call is blocked, asking the model to deliver prose and retry. The guard is private response state, not transcript. |
| Claude CLI bridge | The call is exposed to Claude through the MCP bridge. Bare-name calls are rejected; use the `mcp__learnharness__send_to_user` name. |

This touches Pi in `AgentTool`, Pi tool-loop hooks, and `AssistantMessage` event types. The message/card semantics and guard state are app logic.

### 2.4 Built-in tool inventory

The 30-second per-call guard applies to all tools; on abort it returns Pi's wording (`Operation aborted`) and on timeout `Tool "<name>" timed out after 30s - the result was discarded`, followed by a 250 ms cooperation grace.

| Tool | Parameters/validation | Execution and side effects | Result/limits | Pi touch |
|---|---|---|---|---|
| `probe` | Question string, 2+ options, optional multiSelect, explanation, correctAnswer string/array, optional details. Option labels must be nonempty/distinct; correctAnswer must match exact value/label. JSON-stringified `options` is healed before validation. | Client-answered, read-only server execute. No job/graph write. | Synthetic non-persisted question placeholder; learner answer becomes later tool result. | Extends Pi `AgentTool`; app schema/grade logic. |
| `recall` | Free-text explanation schema: question, explanation/correctAnswer, optional details; no nodeId. | Client-answered. Committed answer is shown on submit and graded by learner-facing logic. | Synthetic question placeholder; no server result until learner submit. | Pi tool type; app core. |
| `quiz` | Choice schema plus required `type=predict|check` and live plan `nodeId`; 2+ options and the same grading rules. | Client-answered; execute rechecks live plan node. | Invalid input is a retryable error; valid pose ends a clean mixed batch. | Pi tool type; app validation. |
| `explain` | Free recall plus required live plan `nodeId`; no options. | Client-answered; committed answer is never revised after seeing learner text. | Invalid input retryable; valid pose terminal to learner answer. | Pi tool type; app validation. |
| `ask_user_question` | Question, 2+ ungraded options, optional multiSelect/details. Descriptions are allowed and no grading. | Client-answered; browser shuffles and records choice. | Synthetic question placeholder; sibling pending questions require sibling resolution. | Pi tool type; app UI/ledger. |
| `probe_done` | `{ assessment: { strands: [{strand, assessment}], summary? } }`, at least one strand. | Refuses open question/already concluded; otherwise queues one handoff and records success. | Fixed ack text plus `{ok:true}` details; refused shape contains `ok:false,error`. | Pi tool type; app delivery seam. |
| `plan_init` | `{mermaid:string}` minimum 1 char. | Parses, creates/validates DAG, and replaces saved tree. | `{ok,nodeIds,reminder}` model context; full tree in details/UI. | Pi tool type; app parse/tree/storage. |
| `list_sessions` | Empty object. | Read graph session index. | Names/kind/proposition count/dates/id; empty graph message. | Pi tool type; pure app graph projection. |
| `list_propositions` | `{session:string}` nonempty. | Read graph. | Names only for one birth-session; no statement text. | Pi tool type; pure app graph projection. |
| `read` | `{path,offset?,limit?}`; path nonempty, offset/limit positive integers. | Resolves local path, sensitive guard/file policy, reads text or image. | Text: 2,000-line and 50 KiB cap; first oversize line may be truncated; continuation offset in notice. Images: processed according to model resize envelope and delivered as Pi image content. | Pi `AgentTool` + Pi image content; app filesystem/image logic. |
| `ls` | `{path?,limit?}`. Default 500 entries. | Readdir/stat only. Restricted mode with no path lists allowed roots. | Alphabetical case-insensitive; entry limit default 500; 50 KiB output; directories end in `/`; dotfiles included. | Pi tool type; app fs. |
| `find` | `{pattern,minLength 1,path?,limit?}`. Default 1000. | Recursive walk, no symlink following. 10-second wall budget. | Relative paths for explicit roots, absolute paths for default restricted union. Default 1000 or 50 KiB. Partial + timeout/abort notices. | Pi tool type; app fs. |
| `grep` | `{pattern,path?,glob?,ignoreCase?,literal?,context>=0,limit>=1}`. Default 100 matches. | Regex or escaped literal, 2 MiB max file size, NUL binary skip, 10-second collection/scan budget. | Pi/rg-style `path:line: text`, context `path-line- text`; 500-char lines, 50 KiB output. | Pi tool type; app fs. |
| `show_image` | `{path,minLength 1,caption?}`. | Loads/bounds/normalizes image and saves an image snapshot. | One text confirmation; card details carry path/caption/mime/snapshot/dimensions. | Pi tool type; app image/storage/projection. |
| `research` | `{question:string,context?}`. | Creates/deduplicates job and starts runner; dispatch is fire-and-forget. | Ack includes job id; no wait/poll; result later steers live/idle chat. | Pi tool type; app job runner/delivery. |
| `demo` | `{title:string,brief:string}`. | Creates/dedupes demo job and starts builder. | Ack/job id; later result has title, HTML, `tested`, notes. | Pi tool type; app job. |
| `visual` | `{brief:string,image?,pdf:{path,page}?}`; image/PDF are mutually exclusive. | Preflight image/PDF; creates visual job. | Ack/job id; later result `{svg,notes}` or failure. | Pi tool type; app image/PDF/job. |
| `pdf` | `{path:string,question:string}`. | Resolves protected-policy path and requires regular file; rechecks at job start. | Ack/job id; later brief/citations/pages or failure. | Pi tool type; app fs/job. |
| `problem` | Practice statement, mode enum, optional target ids, model solution. | Turn-scoped gate rejects a second active problem/unknown target; normalizes names to proposition ids. | Synthetic `problem` pose; ends turn. | Pi tool type; app core gate/contract. |
| `conclude` | `{outcome,verdict,rung,missClass,retest}`; enums and nulls as defined. | Requires active problem; reveals committed solution; clears gate. | Normal terminating result; next problem waits for explicit learner Next/go-ahead. | Pi tool type; app core gate. |

Question tools use `executionMode:"sequential"` and invalid authoring returns an isError result with text and `{tool,problems}` details rather than a thrown model-facing validation. Pi performs TypeBox validation before execute; app refinements run in execute.

### 2.5 Argument healing

`src/agent/tools/heal.ts` wraps every registered tool record. It runs the tool's own `prepareArguments` first, then `healEncodedArguments` against the tool schema before TypeBox validation.

Pure healing in `src/core/argument-heal.ts`:

- String-encoded JSON is parsed for schema literals, `null`, booleans, numbers, and arrays.
- Literal/healed values must satisfy the property schema.
- Unhealable values remain unchanged for normal validation.
- Array heals include `healStringifiedArrays` for extraction `propositions`/`chains`.
- Practice normalizes target names to ids and removes an explicit empty target.
- Well-formed arguments pass through by reference.
- Persisted raw arguments remain raw; display parsing performs its own matching coercion.

Every tool registry used by core/prober/teacher/practice/subagents/auditor/submit/worker is meant to use `healToolRecord`; plugin tools also retain plugin-owned prepare functions.

This is app logic next to Pi's `prepareArguments` hook. It can be tested in Rust core and applied at the Node-side Pi boundary.

### 2.6 Local filesystem and sensitive-path guard

| Contract | Exact behavior |
|---|---|
| Roots | Relative paths and omitted roots resolve to learner OS home. In restricted file-access mode, omitted search roots are the union of allowed folders. |
| Sensitive locations | `.claude`, `.codex`, `.cursor`, `.gemini`, `.ssh`, `.gnupg`, `.aws`, `.azure`, gcloud/kube/docker config, `.netrc/.npmrc/.pypirc`, git credentials, macOS Keychains/Cookies/Safari/Chrome/Brave/Edge/Firefox stores, Windows browser stores, Mozilla configs. |
| Credential denials | `.env` and `.env.*`, configured auth file, subscription credential files (`chatgpt-credentials.json`, GitHub/XAI credentials), auth temp names and UUID temp names. |
| Canonical checks | Named/case-insensitive locations, realpaths, symlink aliases, auth temp names, and walk descendants are checked. Walks skip protected locations, node_modules, `.git`, `Library`, `.Trash`. |
| Policy | Path-based defense in depth only; it is not a sandbox or content scanner. Learning data remains readable; only app-private/sensitive locations are denied. |
| Limits | Shared tool output 50 KiB; read 50 KiB/2,000 lines; find 1,000 results/10 seconds; grep 100 matches/2 MiB/file/500 chars/line/10 seconds; ls 500 entries/50 KiB. |

`fs-shared.ts` depends on Pi only for the tool interface around it; resolution and walks are Node app code that must keep behavior if moved to Rust or remain in the sidecar.

### 2.7 Web and PDF tools

| Tool/source | Exact behavior and limit |
|---|---|
| `web_search` | Count default 5, 1-10. Providers: Tavily, Brave, Exa, Firecrawl, hosted Ollama. Missing provider returns a recoverable text result. |
| `web_fetch` | HTTP/HTTPS only. HTML/readability/markdown and plain text extraction; private/local addresses are refused. |
| SSRF guard | Public-address check at the actual undici connection, after DNS, rejects IPv4/IPv6 loopback/private/link-local/cloud-metadata ranges and IP literals; redirects and rebinding use the guard. |
| Researcher's web PDF | 25 MiB; 60-second fetch timeout; 200 body; requires PDF content-type or `.pdf` pathname and readable PDF probe. Downloads scoped to one random job temp dir. |
| PDF text/extract | Triage, page spec extraction, case-insensitive regex/literal search. Research PDF render is absent. |
| Learner PDF dispatch | 64 MiB local PDF limit for `visual`; file must exist and be regular. Page exists check at dispatch and again at job start. |
| Learner PDF reader | Long side ~1600 px for the visual page; crop re-render max 300 DPI; crop minimum 16x16 page pixels. |

The fetch address guard and PDF JS/native rendering are Node-side app logic; tool schemas/result parts touch Pi.

### 2.8 Question, practice, and plan result shaping

Question tools return a synthetic `"Question posed"`-style result and terminate cleanly. It is not saved. The browser owns option shuffle and grading. The app stores the native call until the learner sends the answer; sibling pending questions are consumed in call order and cannot be answered by a later sibling while earlier unresolved.

Free recall exposes the committed answer for strict model judgment. Practice `problem` commits solution text and target IDs before posing. `conclude` reveals the solution verbatim and records outcome/verdict/rung/miss class/retest. Practice pause and next-problem behavior are prompt doctrine plus explicit Next/learner text, not an enforceable terminal result. A turn-scoped gate rejects overlapping or premature operations.

### 2.9 Background subagents

| Subagent | Agent/tools/loop | Limits and side effects | Pi touch |
|---|---|---|---|
| Researcher | Separate Pi `Agent`; isolated context; tools `web_search`, `web_fetch`, optional scoped PDF info/extract/search. | 2-4 facets, 2-3 source pages doctrine. Research jobs fail honestly; missing search key is a tool result. | Uses Pi `AgentTool`/stream; app prompt, sources, temp PDF. |
| PDF reader | Hand-written Pi streaming loop, not native execute tool loop for image injection. Tools `pdf_info`, `pdf_extract`, `pdf_render`, `pdf_search`. | ≤10 short, 11-40 medium, >40 long. Render batch max 6; extract cap 24,000 chars; render DPI 72-300. Never finishes without consulted pages. | Pi type/stream; app hand-written loop. |
| Demo builder | Pi `Agent`; tools `write_demo` and `run_demo`, headless browser. | Single-file sandboxed HTML. `run_demo` waits ~2 seconds and reports console/page/failed request errors. Tested=true means verify ran, even failure; failed HTML is empty. | Pi agent/tools; app builder/headless. |
| Visual maker | Hand-written Pi loop for image-in-loop. Tools write/edit/render, plus crop for PDF. | Current SVG is `write`/`edit`-only; native SVG repair for missing namespace and `&nbsp;` only. No finish unless current SVG was rendered and looked at. | Pi stream/image types; app loop, SVG/PDF. |
| Extraction | Pi submit/auditor loops. Extractor sees teacher prose + graph digest and submits propositions/chains; auditor sees propositions/current graph and explores via graph tools. | Batch oldest uncovered messages serially per source. Source anchor required for session propositions. | Pi submit/agent; app pipeline/graph merge. |
| Submit agent | One TypeBox submit tool; optional extra tools; captures only schema-valid submission. | Heals stringified arrays and optional missing fields. `shouldStop` after clean submit. | Pi tool loop/TypeBox; app capture/semantics. |
| Job runner | Core runner invokes kind-specific agent, persists usage/activity, and saves result before delivery. | Only computing workers are abortable. Failure still steers a failure brief. | Pi streams; app jobs/recovery. |

The shared subagent runner is a fresh `Agent`, `role/engine/systemPrompt/messages/prompt`, optional turn cap, abort signal, usage and on-event hooks. It wraps model streams with worker admission and optional provider/background capture.

### 2.10 Background capture

Opt-in `LH_BACKGROUND_CAPTURE=all|<role>` captures one last request/reply pair per worker under `data/debug/background-captures/<role>-<runId>.json`, mode 0600. Authorization headers and credential fields are redacted recursively. It is diagnostic only and is not recovery state or retention infrastructure.

This uses Pi `StreamFunction`, `AssistantMessage`, and payload events; capture persistence is app logic.

### 2.11 Worker-request admission

- Process-global FIFO pool, stored on `globalThis`, shared across route modules and plugin/detached workers in one server process.
- Default limit 8; includes when unset.
- Positive safely representable integers accepted. Invalid/noninteger/nonpositive values throw; no clamping.
- Live increase drains queued immediately. Live decrease does not cancel active work; no more admission until active falls below limit.
- Permit releases when the model stream ends, before tools/child waits or whole agent completion.
- Direct teacher/prober/practice and compaction; interactive plugin conversations; and standalone raw plugin inference are excluded.
- Core extractor/auditor/research/demo/visual/PDF and `ctx.workers` tasks share the pool.
- `purpose` governs subscription consent, not pool membership.
- Independent server processes do not share one pool.
- Queue cancellation prevents provider dispatch.

This wraps Pi `StreamFunction` and therefore lives next to Pi in the Node sidecar. Rust UI/server can configure and observe it but should not replicate streaming-admission semantics.

### 2.12 Prompt composition

| Agent | Composition order |
|---|---|
| Prober | `system-prompt.md`, sorted `prompts/prober/*.md`, sorted `prompts/shared/*.md` |
| Teacher | `system-prompt.md`, sorted `prompts/teacher/*.md`, sorted `prompts/shared/*.md` |
| Practice | Sorted `prompts/practice/*.md`, then allowlisted shared: 10-voice, 15-accuracy, 16-mental-model, 35-side-conversations, 40-formatting |
| Side question | Side base, shared voice/accuracy/formatting, side-only style |

Only filenames matching `^\d+-[\w.-]+\.md$` are segments. Each segment is trimmed and nonempty segments join with `\n\n---\n\n`. Directory `README.md` and nonnumeric docs never enter prompts.

Fixed assets:

- `src/agent/system-prompt.md`
- `src/agent/prompts/{prober,teacher,practice,shared,side-chat}/*.md`
- Subagent instruction strings in implementation modules

User-editable:

- Prompt override files under `LH_DATA_DIR/prompts/` or `PROMPTS_OVERRIDE_DIR`: `system-prompt.md`, `prober/*.md`, `teacher/*.md`, `practice/*.md`, `shared/*.md`.
- An override is effective only if `settings.agent.prompts[segmentPath] === true` and the file is readable. Presence alone is ineffective.
- An enabled empty override contributes no text and does not fall back to source.
- Source-only composition is cached at module load. Switch-provided composition reloads override/source text each newly constructed agent.
- Side base is fixed and not listed in Settings; side shared-appendix segments honor the shared switches.
- Removing a source segment disables its override key but does not delete an old override file.

This is app logic and prompt/asset I/O. Pi receives only the final `systemPrompt`.

### 2.13 Providers and model slots

| Area | Exact behavior |
|---|---|
| Slots | Strong = prober/teacher and new-session default; Cheap = researcher/demo/extractor/auditor and role overrides; Vision = visual-maker/PDF-reader. |
| Role resolution | Session model or role override → tier slot → unconfigured refusal. There are no factory model pins. |
| Strong/Cheap/Vision | Slots hold provider/id/optional thinking/cache retention. Missing slot refuses with `models_not_configured`; missing provider key refuses with `provider_key_missing`. |
| Thinking | Explicit preference clamps to nearest supported Pi level. Unset uses first supported level in `medium, low, high, minimal, xhigh, max`, or `off` for nonreasoning models. |
| Providers | Pi 1.7.0 federated catalog/provider collection; app overlays remote catalog and custom/subscription providers. |
| Environment/saved keys | Real environment values override saved keys. Saved keys are reflected into process.env for Pi providers. Custom and subscription keys have separate binding/lease rules. |
| Pricing | Pi catalog owns model metadata and `calculateCost`; app uses provider-qualified model stamps. Claude CLI and custom endpoints remain unpriced; subscriptions have no dollar cost/unknown not $0. |

Provider environment keys in `src/core/auth-keys.ts` include Anthropic, Google, OpenAI, OpenRouter, DeepSeek, Groq, Mistral, xAI, Together, Fireworks, Cerebras, Hugging Face, NVIDIA, MiniMax, Moonshot, Qwen plans, Xiaomi plans, Z.AI, Radius, Vercel, OpenCode, Ant Ling, etc. Generic provider-key validation requires 12+ chars/no whitespace. Search/dictation keys have separate shape rules.

### 2.14 ChatGPT and subscription bridges

- ChatGPT is available only through supported desktop IPC or web subscription runtime; no API-key fallback.
- Lease admission checks account, epoch, authority revision, selected model, and background consent. State changes abort matching requests.
- ChatGPT replays stateless history and keeps at most 30 MiB of base64 image data, newest images first. It replaces an over-budget image and older images with omission notes for that request only; text/tool/history remain intact.
- Native subscriptions (GitHub Copilot, xAI, and other configured native providers in the subscription contract) use connection-scoped leases and background consent. Provider usage remains subscription/unpriced, not API-costed.
- Subscription `purpose` affects consent and admission, not whether a request belongs in the worker pool.

All subscription and ChatGPT bridges are app/provider-adaptation logic using Pi `Model`/`StreamFunction`; Pi's core agent loop remains beneath them.

### 2.15 Claude Code CLI bridge

- Opt-in `off` by default. Minimum CLI 2.1.259, current check only runs `--version` with a five-second timeout.
- CLI aliases: `opus`, `sonnet`, `haiku`, `fable`; aliases are not pinned versions.
- Child runs in an empty temporary directory with no shell, no built-in tools/hooks/slash commands/session persistence/permission prompts. LearnHarness tools run over authenticated loopback MCP.
- Tool calls require matching stream identity, name, and arguments. Bare names are left for the CLI to reject.
- Learner-Harness key-store credentials are removed from the child environment. Native CLI authentication/routing remains.
- Persisted LearnHarness transcript is authoritative. A held child is reused compatible with history/tools/model/prompt/effort/environment and expires after 10 idle minutes.
- On lost/expired/incompatible reuse, replay is labelled text plus tool/user data and images; it is not native CLI resume.
- Normal abort closes MCP/listeners/temp dir. Cleanup is not guaranteed after crash/forced termination.
- Usage comes from CLI stream; context/window metadata is best-effort and costs remain unpriced.
- Fixed instruction controls disable Claude memory/import/auto-memory channels, but managed settings and runtime verification limitations remain.

This is mostly app-owned provider adaptation around Pi types, streaming, tools, and transcript projection. Node is required unless a Rust implementation reproduces the CLI protocol/MCP bridge exactly.

### 2.16 Custom OpenAI-compatible endpoints

- One custom endpoint with one model snapshot. Complete base URL required; no `/v1` append. HTTP/HTTPS/private addresses allowed; embedded credentials/query/fragment and discovery redirects are rejected.
- Keyless or API-key mode. Env `CUSTOM_OPENAI_API_KEY` overrides saved key only within matching URL/binding/mode.
- Discovery: `GET <base>/models`, 15 seconds, 8 MiB, 10,000 models, 64 KiB config body. 401/403, redirect, size/count violations fail even with entered IDs.
- Entered model IDs are fallback only; discovery metadata wins. Reconnect at same URL preserves model snapshot/pins; different URL starts fresh.
- Context pin → reported limit → 8192. Output pin → reported limit → 4096. Reasoning declaration → reported support. Pins are budgets, not backend configuration.
- All custom models permit image attempts and Pi local image delivery even if discovery omitted image support.
- Pricing remains unpriced/unknown, not $0. Existing `models.json` configuration is not migrated.

This is Pi catalog/stream compatibility plus app credential binding and catalog projection.

### 2.17 Remote model catalog and pricing

The remote pi.dev catalog overlays Pi provider catalogs. A shard snapshot:

- 2 MiB per shard, 8 MiB snapshot, 2,000 rows/shard, 10-second refresh.
- Only supported chat model IDs/routes are accepted. Invalid compatibility/routes fail closed.
- Model metadata validation bounds rates to `<=1,000,000`, tokens to `100,000,000`, dimensions to 8192, cache durations to 30 days, and image counts to 10,000.
- Arbitrary sampling parameters and unsupported templates are rejected.
- Pricing is server-calculated with Pi metadata; subscriptions/custom/Claude CLI costs are unpriced or excluded from dollar totals.

The catalog data types and overlay are app logic; Pi model/stream types remain at the sidecar.

### 2.18 Image processing and learner snapshots

| Bound | Exact behavior |
|---|---|
| Input source | 25 MiB, 16 megapixels, 8192 px per side. Header-only geometry checks before decode. |
| Supported source types | JPG, PNG, GIF, WebP, BMP for learner image tools. |
| Stored form | Worker converts/bakes orientation to PNG/JPEG; stores max 1600 px/side and max 1 MiB base64 payload. |
| Identity | SHA-256 of normalized stored bytes. Snapshots are deduplicated per chat and stored in `ChatRecord.imageSnapshots`; cards use snapshot ids, not original path. |
| Model delivery | Pi model resize envelope can further resize images. GIF/BMP/WebP conversion follows app image pipeline. |
| ChatGPT | Request budget is 30 MiB of base64 image data newest-first, with omission notes; this is separate from its HTTP request limit. |

The input/normalization worker is Node/Photon/worker-threads today; the Rust port can preserve the contract by retaining processing in Node or implementing equivalent bounded decode/resize. Pi image content types remain Pi.

### 2.19 Narration and background capture

The Claude narration guard marks Claude-native thinking signatures containing the word `narration`; if a question follows narration and no prior `send_to_user` was delivered, it blocks the question twice per run. Ordinary text is not treated as reliable learner delivery for Claude-family teacher runs.

Provider events and background capture are app diagnostics. Provider stream event capture is gated by `LH_PROVIDER_EVENTS` and chat id; it records provider data separately from credential-bearing headers.

### 2.20 Plugin agent/worker/question/problem tools

| Surface | Exact behavior |
|---|---|
| Plugin agents | Native Pi `Agent`, managed sessions, persisted native history, explicit send, cancellation, one result per turn, no replay of tools after restart. Incomplete tool batches cannot resume; explicit input establishes a new context boundary. |
| Plugin workers | Persisted standalone tasks with queue, running, succeeded, failed, cancelled, interrupted states. Explicit prompt/model/purpose/input/maxTurns/timeout; result schema submit; timeout; no replay after restart. |
| Plugin question tools | Heterogeneous bounded question definitions; `beforeToolCall` validates exact occurrence; execute requires exact call identity and active plugin. Native question pose ends turn. |
| Plugin problem tools | Bounded practice problem contract. Target names normalize, unknown targets reject, active problem gate is shared with native practice; successful problem pose stops mixed batches. |
| Plugin managed inference | Interactive plugin conversations use Pi; direct inference is independent of the core worker pool and remains in host/plugin process. |

Plugin schemas, lifecycle, occurrence ledgers, and host-bounded validation are app logic; native Pi `AgentTool`/`Agent`/stream types remain Pi at the sidecar boundary.

## 3. Rust design

### 3.1 Recommended process split

| Rust or Node sidecar | Responsibility |
|---|---|
| Rust backend, primary owner | File jobs/chat stores, settings, process admission configuration/UI, turn/job orchestration, graph contracts, sensitive-policy coordination, usage records, delivery/recovery state. |
| Node Pi sidecar, core owner | Pi package/runtime imports, provider catalog, Pi `Agent`, `AgentTool`, streams, TypeBox/tool validation, provider auth adapters, Claude MCP bridge, native Claude/ChatGPT/subscription streaming, image and Pi image-content conversion. |
| Rust or sidecar shared core | Prompt assets/segments, schemas, plan/Mermaid parse, question/practice/probe contracts, argument-heal, graph tool projection, tool-content display coercion. These should have a Rust implementation and a narrow JSON/TypeScript DTO seam to Pi tools. |
| Rust UI/GPUI | Sessions, tool cards, question docks, plan/graphs, job progress, image snapshots, plugin surfaces. It consumes projected native results, not raw Pi events. |

Pi should not be reimplemented in Rust. The Node sidecar should expose a small process API for creating agents, supplying provider/model context and tools, streaming native events, cancellation, and usage.

### 3.2 Key Rust types

```rust
enum AgentKind { Prober, Teacher, Practice }
enum JobKind { Research, Demo, Visual, Pdf }
enum ToolToggle { Research, Demo, Visual, Pdf }

struct ModelSpec { provider: String, id: String, thinking_level: Option<String> }
struct EffectivePromptSegment { path: String, source: String, override: Option<String>, enabled: bool }

struct ToolResult<T> {
    content: Vec<ToolContent>, // text/image
    details: T,
    is_error: bool,
}

trait AgentSidecar {
    fn create_agent(&self, request: CreateAgentRequest) -> Result<AgentHandle, AgentError>;
    fn prompt(&self, handle: AgentHandle, message: NativeMessage) -> AgentStream;
    fn cancel(&self, handle: AgentHandle) -> Result<(), AgentError>;
}

trait ToolExecutor {
    fn execute(&self, call: ToolCall, context: ToolContext) -> Result<ToolResult, ToolError>;
}
```

Exact Pi event/message schemas remain owned by the sidecar package and should be versioned, never translated through lossy ad hoc JSON.

### 3.3 Crate/module sketch

- `lh-agent-core`: prompt composition, tool contracts, argument-heal, question/probe/practice/plan validation, no Node I/O.
- `lh-agent-jobs`: job records, worker runner coordination, delivery obligations, admission policy.
- `lh-agent-tools`: filesystem/path policy, bounded image/PDF/web tools; may live in sidecar or delegate to Rust for pure/IO work.
- `lh-providers`: custom/subscription/Claude config; provider stream implementations remain in Node unless a separately verified Rust protocol adapter replaces Pi (it should not).
- `lh-pi-sidecar`: process transport, Pi `Agent` construction, Pi catalog, stream capture.
- `lh-storage`: unchanged JSON/JSONL/chats/jobs/graph/settings on-disk formats.

Crate choices cannot be final from this area alone. Avoid adding a new agent framework: Pi stays the loop and tool registry.

## 4. Risks and hard parts

1. Pi native event/tool-call identity is load-bearing across persistence, answer routing, Claude reuse, and plugin ledgers. A JSON shim that regenerates ids or rerenders tool calls would break parity.
2. Pi tool TypeBox schemas and app semantic refinements must stay one contract. Splitting the heal and TypeBox validation across processes could reintroduce weak-model retry loops.
3. Claude CLI reuse and MCP tool identity require a faithful protocol bridge. It is the highest provider-port risk and should remain on Node/Pi.
4. ChatGPT and subscription leases are stateful, desktop IPC-dependent, and subject to background-consent invalidation. Sidecar lifecycle/restart must preserve these authority revisions.
5. Worker FIFO admission has process-global behavior and subscription admission semantics. A multi-process Rust/Node deployment needs an explicit process boundary; cross-process exactly-once admission is not specified.
6. Local image/PDF processing combines EXIF, worker threads, native decoders, 25/64 MiB bounds, orientation and stored snapshots. Retain Node implementations until Rust decoders can prove byte/result parity.
7. Prompt overrides are live per-turn file reads. Prompt and tool changes in Rust must not cache stale instructions or leak mutable prompt text into running agents.
8. The filesystem guard depends on realpath/case-sensitive spellings and home/credential locations. A sidecar/Rust split must share the exact canonical policy rather than independently approximating it.
9. Plugin tools extend native Pi agents and persist native messages. Plugin host I/O and schemas cross process boundaries and must not be replayed after restart.

## 5. Open questions for the owner

- Should the Node Pi sidecar be an in-package child process or a long-lived desktop/server service, and which process owns credentials and data writes?
- Should Rust call tools directly via IPC, or should all Pi tool executors stay in Node? This draft assumes Rust owns orchestration/store state and Node owns Pi/tool execution, but the final boundary is an architecture decision.
- Is model catalog metadata from pi.dev allowed to remain in Node, or must Rust persist and validate it independently for the Rust UI?
- Can the Claude CLI bridge remain permanently Node-only, or is it acceptable to retain it as a thin native/Pi package even in a Rust app?
- Which image/PDF native modules must be packaged in the sidecar and tested under offline Electron/standalone builds?
- Is process-global worker admission acceptable for the final server topology, or will Rust need an explicit cross-process queue with a stated weaker consistency contract?
- Which plugin backends remain Node-forced because they use existing Pi tools and plugin host code?

## 6. Parity tests

### Existing test starting points

- Agent/phase/tools: `tests/chat-flow.test.ts`, `tests/agent-image-paths.test.ts`, `tests/question-tools.test.ts`, `tests/probe-done.test.ts`, `tests/prober-stop-after-probe-done.test.ts`, `tests/tool-heal.test.ts`, `tests/tool-toggles-bridge.test.ts`, `tests/tool-abort.test.ts`, `tests/tool-parts.test.ts`.
- Filesystem: `tests/fs-tools.test.ts`, `tests/file-tool-limits.test.ts`, `tests/read-tool.test.ts`, `tests/agent-image-paths.test.ts`, `tests/native-input-images.test.ts`.
- Jobs/subagents: `tests/jobs.test.ts`, `tests/job-delivery-recovery.test.ts`, `tests/job-write-integration.test.ts`, `tests/worker-request-admission.test.ts`, `tests/worker-admission-integration.test.ts`, `tests/demos.test.ts`, `tests/researcher-pdf.test.ts`, `tests/pdf-reader.test.ts`, `tests/pdf-native-render.test.ts`, `tests/pdf-figure-annotation.test.ts`.
- Practice/probe/plan: `tests/practice-agents.test.ts`, `tests/practice-flow.test.ts`, `tests/practice-heal.test.ts`, `tests/practice-record.test.ts`, `tests/coding-practice-flow.test.ts`, `tests/probe-done.test.ts`.
- Prompts: `tests/prompt-overrides.test.ts`, `tests/prompt-segment-settings.test.tsx`, `tests/opening-prompt.test.ts`.
- Providers: `tests/model-catalog.test.ts`, `tests/auth-provider-keys.test.ts`, `tests/chatgpt-*.test.ts`, `tests/claude-code-*.test.ts`, `tests/custom-provider-*.test.ts`, `tests/custom-endpoint.test.ts`, `tests/remote-model-catalog.test.ts`.
- Images/PDF: `tests/image-processing.test.ts`, `tests/learner-image*.test.ts`, `tests/pdf-*.test.ts`, `tests/svg-image.test.tsx`, `tests/render-remote-images.test.tsx`.
- Plugins: `tests/plugin-agents.test.ts`, `tests/plugin-workers.test.ts`, `tests/plugin-question-native.test.ts`, `tests/plugin-problem-native.test.ts` *(verify exact filenames)*, `tests/plugin-contributions.test.ts`, `tests/plugin-inference.test.ts`.

### New Rust/sidecar black-box tests

1. Send the same scripted Pi native tool-call payload through the Rust-sidecar boundary and verify identical TypeBox acceptance/healing/refusal details.
2. Exercise prober→probe_done→teacher handoff with open question, duplicate conclusion, mixed batch success/failure, restart loss, and trailing-marker recovery.
3. Verify each role registry and toggle combination; assert Claude `send_to_user` presence only for Claude-family prober/teacher.
4. Verify question stop behavior and sibling answer order across live and reloaded native transcripts.
5. Verify practice gate after a mid-turn conclude/pose pair and plugin/native problem competition.
6. Verify plan parser/DAG edge cases, duplicate edges, cycles, bad slugs, line-specific errors, and plan replace/reload.
7. Verify all filesystem limits, symlinks, case-insensitive sensitive roots, walks, output truncation, abort and timeout.
8. Verify 25 MiB/16 MP/8192-side image rejection; 1600 px/1 MiB normalized snapshots; hash dedupe and original-path removal.
9. Verify visual PDF page check at dispatch/job, 64 MiB limit, crop 16 px minimum, recrop replacing SVG, and fixed 300 DPI/1600 long-side behavior.
10. Run worker FIFO tests for default 8, live increase/decrease, queued cancellation, stream-end permit release, and direct-turn exclusion.
11. Verify prompt override switch/file presence/empty override/removed segment behavior and practice's allowlist.
12. Reconcile Pi catalog DTOs and provider-key env names across updates; verify custom binding and subscription authority changes.
13. Verify Claude CLI MCP tool identity, replay, abort, reuse expiry, instruction controls, and unpriced usage.
14. Black-box test plugin agent restart, worker task restart, plugin question occurrence binding, plugin problem target gate, and exact Pi native message projection.
