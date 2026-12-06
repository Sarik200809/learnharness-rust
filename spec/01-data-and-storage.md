# 01 — Data and storage

## 1. Scope

This section covers **every byte LearnHarness writes to disk** and the read rules that must accept existing user data unchanged. That includes: root/data path resolution, all store ports and adapters, every on-disk file family and its schema/version/guard/corruption/write behavior, settings keys/defaults/validation, auth and subscription credentials, plugin records, debug artifacts, golden fixtures, and a Rust design for lossless round-tripping.

It leaves to other sections: turn/stream lifecycle and the full HTTP route inventory (03), graph derivation/extraction semantics (04), plugin host API and theme authoring (05), and process model / crate topology decisions (07). Where a file is written by a flow owned elsewhere, this section names the writer but does not re-specify the flow.

Read-only reference: `learnharness`. All paths below are relative to that repo unless absolute. Line cites are from that tree as read on 06 Dec 2026.

---

## 2. Current behavior inventory

### 2.1 Path roots (`config.ts`)

| Name | Path | Notes |
|---|---|---|
| `ROOT` | directory containing `config.ts` | App/bundle root (`config.ts:5`). |
| `DATA_ROOT` | `path.resolve(LH_DATA_DIR)` when set, else `ROOT/data` | Resolved at **module load**, absolute. Every mutable record moves under it (`config.ts:20-22`). |
| `PATHS.root` | `ROOT` | `config.ts:25`. |
| `PATHS.teacherPrompt` | `ROOT/src/agent/system-prompt.md` | Read-only, deliberately **bundle-anchored**, not under `LH_DATA_DIR` (`config.ts:27`; pinned by `tests/data-dir-seam.test.ts:30-34`). |
| `PATHS.data` | `DATA_ROOT` | `config.ts:28`. |
| `PATHS.chats` | `DATA_ROOT/chats` | `config.ts:30`. |
| `PATHS.graph` | `DATA_ROOT/graph` | `config.ts:31`. |
| `PATHS.debug` | `DATA_ROOT/debug` | Env-gated diagnostics (`config.ts:34`). |
| `JOBS_DIR` | `DATA_ROOT/jobs` | Defined in `src/store/jobs.ts:22`, **not** in `config.ts`. |
| `pluginDirectory` | `DATA_ROOT/plugins` | `src/server/plugins.ts:27`. |
| core plugin code | `ROOT/core-plugins/<id>/` | `src/server/plugins.ts:30`; IDs from `core-plugins.json`. |
| core plugin data | `DATA_ROOT/core-plugin-data/<id>/` | `src/server/plugins.ts:31`. |
| `plugins-state.json` | `DATA_ROOT/plugins-state.json` | `src/server/plugin-host.ts:201` (`<plugins dir>/..`). |
| `AUTH_FILE` | `path.resolve(LH_AUTH_FILE)` when set, else `ROOT/auth.json` | Outside `data/` by design (`config.ts:157-159`). |

`LH_ALLOWED_HOSTS`, `CHROME_PATH`, `DEEPGRAM_API_KEY`, search keys (`TAVILY`, `BRAVE`, `EXA`, `FIRECRAWL`, `OLLAMA`) and `LH_IGNORE_ENV_KEYS` are runtime switches, not record locations (`docs/development.md:49-59`, `src/server/keys.ts:28-39`).

### 2.2 Atomic write and write idioms (`src/store/atomic-write.ts`)

- `writeFileAtomicSync(file, text, {mode, allowInPlaceFallback})`: temp file `<file>.tmp-<uuid>` opened `wx` (mode default `0666 & ~umask`, or explicit), UTF-8 write, `fsync`, close, `renameSync` over the target (`atomic-write.ts:41-67`).
- No locking; last writer wins. Folder is **not** fsynced → process-interruption safe, not power-loss durable (`atomic-write.ts:14-17`).
- Windows sharing violations retried ~100 ms with exponential 5→40 ms `Atomics.wait` (`atomic-write.ts:36, 87-104`). Only callers with `allowInPlaceFallback` may then save in place through an existing handle, never through a symlink; others throw with old file untouched (`atomic-write.ts:18-24, 98-99`). Rename replaces the **named path**, including a symlink, not its referent (`atomic-write.ts:25`).
- Crashes leave `<file>.tmp-<uuid>`; store listings read only names ending in `.json`/`.md` and skip temps (`atomic-write.ts:26-27`). `removeLeftoverTemps(file)` deletes `<basename>.tmp-*` in the parent after a delete (`atomic-write.ts:69-83`).
- All adapters use **synchronous fs**; every read-modify-write section contains no `await` (`docs/architecture.md:164`). `src/core/immutable-data.ts` is a validation cache for host-owned immutable inputs, not disk I/O (`immutable-data.ts:1-73`).

### 2.3 File family matrix

| Family | Path | Schema | Version stamp / guard | Corruption handling | Write method | Writer |
|---|---|---|---|---|---|---|
| Chat | `chats/<id>.json` | `ChatRecord` (§2.4) | `version` field; current **2** (`contracts/chat.ts:57`); absent = v1; `> 2` refused | Any parse failure → `getChat` returns `null`; per-record isolation in `listChats` | Atomic temp+rename, `allowInPlaceFallback: true`, tab indent | `src/store/chats.ts` |
| Job | `jobs/<id>.json` | `JobRecord` (§2.5) | None | Parse failure → `getJob` returns `null`; listed files with bad JSON dropped | Atomic; plugin/linked jobs strict (0600, no fallback, dir fsync on Unix) | `src/store/jobs.ts:33-43` |
| Node ledger | `graph/nodes.jsonl` | `GraphNode` | `graph/format.json` sidecar v1; absent v1; newer → throw | Invalid JSON line skipped; shape-invalid line skipped | Append compact `JSON.stringify(record) + "\\n"`; full rewrite compact JSONL with trailing newline iff nonempty | `src/store/graph.ts:54-58, 98-107, 228-231` |
| Chain ledger | `graph/chains.jsonl` | `GraphChain` | same sidecar | same | Same compact JSONL policy | `src/store/graph.ts:113-122, 228-231` |
| Session ledger | `graph/sessions.jsonl` | `SessionCheckpoint` | same sidecar | same | Same compact JSONL policy | `src/store/graph.ts:124-125, 228-231` |
| Coverage ledger | `graph/coverage.jsonl` | `CoverageEntry` | same sidecar | same | Same compact JSONL policy | `src/store/graph.ts:127-128, 228-231` |
| Notes sources | `graph/sources.json` | `{id: NotesSource}` map | same sidecar | Corrupt/non-object → `{}` on read; writes use strict read (only ENOENT = `{}`) | Atomic, `allowInPlaceFallback: true` | `src/store/graph.ts:169-197, 271-296` |
| Source organization | `graph/source-organization.json` | `SourceOrganization` (§2.6) | same sidecar + `version: 1` field | ENOENT → empty; invalid data **throws** (parse rejects newer) | Atomic (no fallback), trailing newline, leftover-temp cleanup | `src/store/source-organization.ts` |
| Positions | `graph/positions.json` | `{positions: Record<id,{x,y}>, updatedAt}` | **Unstamped / rebuildable** (`config.ts:98-99`) | Corrupt/missing → `{}` | Atomic full replace | `src/store/graph.ts:236-267` |
| Render settings | `graph/render-settings.json` | `GraphRenderSettings` (§2.7) | same sidecar | Corrupt → `null` → defaults | Atomic, `allowInPlaceFallback: true` | `src/store/render-settings.ts` |
| Graph format sidecar | `graph/format.json` | `{version: 1}` | It **is** the stamp; corrupt/absent = v1; newer → read-side throw | Corrupt → treated unstamped | Atomic, `allowInPlaceFallback: true`, trailing newline | `src/store/graph-format.ts:27-61` |
| Settings | `settings.json` | `UserSettings` delta (§2.8) | `version` field; current **1**; absent/older pass through, newer not refused | Corrupt → `null` (first boot); malformed `fileAccess` → blocked policy | Atomic, `allowInPlaceFallback: true` | `src/store/settings.ts` |
| Prompt overrides | `prompts/<segmentPath>` (`.md`) | Raw text | None | Unreadable → `null` / no-op | Atomic, `allowInPlaceFallback: true`; delete cleans temps | `src/store/prompt-overrides.ts` |
| Themes | `themes/<id>.json` | `ThemeFile` (§2.9) | None; `isThemeId` slug | Any invalid/unreadable file skipped on list/read | Atomic, trailing newline; delete `force: true` + temps | `src/store/themes.ts` |
| Auth keys | `auth.json` (at `AUTH_FILE`) | flat `{VAR: string}` (§2.10) | None | Reads: absent/corrupt → `{}`; **writes**: strict, only ENOENT = `{}`, corrupt throws | Atomic, **mode 0600**, no fallback | `src/store/auth.ts` |
| Subscription creds | `<dir(auth.json)>/{chatgpt,github-copilot,xai}-credentials.json` | §2.10 | `version: 1` field, strict | Corrupt → throws; ENOENT → default | Atomic temp+rename+fsync file (+dir fsync on Unix), 0600 | `electron/chatgpt.cjs`, `electron/subscription-store.cjs`, `src/server/web-subscriptions.ts` |
| Plugin agent records | `core-plugin-data/<id>/agents/<id>.json` or `plugins/<id>/data/agents/<id>.json` | `PluginAgentRecord` v1 (§2.11) | `version: 1` strict | Missing → `null`; corrupt → throws (never silently skipped) | Atomic temp `.<id>.<uuid>.tmp`, 0600, fsync, rename; no fallback | `src/store/plugin-agent-records.ts` |
| Plugin task records | `.../tasks/<id>.json` | `PluginTaskRecord` v1 (§2.11) | `version: 1` strict | Missing → `null`; corrupt → throws | Same + dir fsync; no fallback | `src/store/plugin-task-records.ts` |
| Plugin install state | `plugins-state.json` | `{version:1, enabled, communityEnabled, catalog}` | `version: 1` strict | Absent → default; symlink/unsafe → throw | Validated strict read; writes via plugin host | `src/server/plugin-host.ts:103-136, 201` |
| Debug traces | `debug/provider-events/<chatId>.jsonl`, `debug/background-captures/<role>-<runId>.json` | Raw provider events / request+response captures | None | n/a | Append / atomic; POSIX owner-only | `src/agent/provider-events.ts:18,39`, `src/agent/background-capture.ts:41` |

### 2.4 Chat record (`src/core/contracts/chat.ts:21-54`)

`ChatRecord` fields (all JSON keys, camelCase):

| Field | Type | Required | Notes |
|---|---|---|---|
| `id` | string | yes | `chat_<base36 ms>_<8 uuid hex>` (`store/chats.ts:40`); filename guard `^[A-Za-z0-9_-]+$` (`:24`). |
| `title` | string | yes | Empty/whitespace → `"Untitled session"` on create/rename (`:41`, `:200`). |
| `createdAt`, `updatedAt` | ISO string | yes | `updatedAt` **only** bumped by `saveMessages` (`:138`). `renameChat`, `saveSettings`, `saveTree`, `saveImageSnapshot`, `updateSideChats` deliberately do not bump it (`:187, 226-227, 149, 236-244`). |
| `messages` | `LhMessage[]` | yes | Native Pi messages + app `id`; the record **is** agent state (`:137`). See §2.4.1. |
| `imageSnapshots` | `Record<string, ImageSnapshot>` | no | Keyed by SHA-256; `ImageSnapshot = {mimeType: "image/png"|"image/jpeg", data: string(base64), width, height}` (`chat.ts:328-333`). `saveImageSnapshot` verifies `^[a-f0-9]{64}$` and base64 SHA matches (`chats.ts:143-153`). |
| `kind` | `"teach"|"practice"` | no | Absent = teach; practice written only for practice sessions (`:47`). |
| `tree` | `PlanTree` | no | `{nodes: PlanNode[], edges: PlanEdge[], version: number}`; `PlanNode = {id, title, summary?}`; `PlanEdge = {from, to}` (`contracts/plan.ts:13-34`). No progress fields (removed design, `:36-40`). |
| `turns` | `TurnUsage[]` | no | Append-only, idempotent per `id` (`chats.ts:160-167`). `TurnUsage = {id, messageId, at, model, steps: CallUsage[]}` (`chat.ts:185-198`). |
| `extractions` | `ExtractionRunUsage[]` | no | Append-only, idempotent per `startedAt` (`:172-179`). `ExtractionRunUsage = {startedAt:number, at, durationMs, stats?:EmissionStats, stages:{extractor,auditor}}` (`chat.ts:89-102`). |
| `settings` | `ChatSettings` | no | `{model?:{provider,id}, thinkingLevel?}`; replace-whole (`chat.ts:64-70`, `chats.ts:183-190`). |
| `sideChats` | `SideChatThread[]` | no | Deleted when empty (`:240-241`). `SideChatThread = {id, anchor:{messageId,partId,blockIndex,blockText}, open, createdAt, messages: SideChatMessage[], contextSnapshot?}` (`chat.ts:111-162`). |
| `version` | number | no | Stamp; current 2 (§2.4.2). |

`CallUsage` (`chat.ts:166-179`): `inputTokens`, `outputTokens`, `cacheReadTokens`, `cacheWriteTokens`, `reasoningTokens` are `number | undefined` (unreported ≠ 0); optional `cacheWrite1hTokens`. `EmissionStats = {nodes:number, chains?:number, droppedChains?:number}` (`contracts/graph.ts:54-63`).

`SideChatMessage` (`chat.ts:125-148`): `id`, `role:"user"|"assistant"`, `text`, `quotes?:string[]`, `quoteCitations?:string[]`, `at`, `model?`, `requestId?`, `stopped?`, `pending?`, `error?`.

Serialization: `JSON.stringify({...record, version: CURRENT_CHAT_VERSION}, null, "\t")` — **tab indent**, stamp injected at the single write choke point (`chats.ts:55-61`). No trailing newline.

#### 2.4.1 Native message shapes (`src/core/native-messages.ts:55-113`)

`LhMessage = (UserMessage | AssistantMessage | ToolResultMessage | LhMarkerMessage) & {id: string, cliContextWindow?, lhQuestions?, lhQuestionOccurrence?}`. These are Pi's own message shapes; the app adds only `id` (Pi gives every *entry* an id, never the message) (`native-messages.ts:9-14`). `id` is minted `msg_<base36 ms>_<8 uuid hex>` (`:202-204`). Provider/model/usage/stopReason/thinking signatures are stamped by Pi and must survive verbatim.

Content blocks seen in fixtures include `{type:"text",text}`, `{type:"thinking",thinking}`, `{type:"toolCall",name,arguments,id}`, `{type:"image",...}`; assistant messages carry `provider`, `model`, `stopReason`, `usage`, `timestamp`; user messages may carry string or block-array `content` (`tests/fixtures/golden-data/chats/chat_mv27rrra_feff23b6.json`, read). *(verify: full pi-ai `Message` union — `node_modules` is not installed; derive from `@earendil-works/pi-ai` 1.7.0 at port time.)*

`LhMarkerMessage` (`native-messages.ts:71-95`): `{id, role:"custom", customType, content:string, display:boolean, details:unknown, timestamp:number}`. `customType` enum: `graph-context`, `probe-handoff`, `subagent-steer`, `subagent-abort`, `plan-block`, `practice-thinking`, `plugin-problem-submission`, `practice-next`, `problem-dismissed`, `compaction`, `side-question`, `side-question-told` (`:75-87`). Model-facing text rides `content`, UI payload `details`; `toLlmMessages` strips `id` and metadata.

#### 2.4.2 Chat version guard

- Writes stamp `version: 2` (`contracts/chat.ts:57`; `store/chats.ts:59-61`).
- Reads: absent → v1 (valid); numeric `> 2` → log + return `null`, never rewrite (`chats.ts:63-79`). `listChats` skips such files (`:87-88`).
- Pinned by `tests/schema-stamps.test.ts:35-69` and `tests/chat-birth-stamp.test.ts`.
- `chats-changed` emitted **only** on `createChat`, `renameChat`, `deleteChat`; content writers are deliberately silent (SILENCE LAW, `chats.ts:28-36`).

### 2.5 Job record (`src/core/contracts/jobs.ts:32-85`)

`JobRecord`: `id` (`job_<base36>_<8hex>`, filename guard), `kind` (`research|demo|visual|pdf|plugin`), `chatId`, `toolCallId`, `input?:unknown`, `delivery?:{kind:"result"|"abort"|"failure", status:"pending"|"delivered"}`, `status` (`running|done|error`), `activity` (default `"starting"`), `createdAt`, `updatedAt`, `result?:unknown`, `error?:string`, `usage?:JobUsage`, `plugin?:PluginJobMetadata`. Legacy terminal records without `delivery` must never be replayed (`jobs.ts:42-45, 190-194`).

`PluginJobMetadata` (`jobs.ts:22-30`): `pluginId, toolName, workerId, requestId, taskId?, input?, label?` — never filesystem paths. `JobUsage` (`jobs.ts:66-85`): `model`, `inputTokens/outputTokens/cacheReadTokens/cacheWriteTokens/reasoningTokens` (`number|undefined`), optional `cacheWrite1hTokens`, `calls?:CallUsage[]`, `steps:number`, `lastStep?:CallUsage`.

`updateJob` merges a partial patch; identity fields immutable; explicit `patch.updatedAt` honored, else now (`store/jobs.ts:77-90`). `jobs-changed` emitted on every successful write (`:85-88`). Tab-indent JSON, no stamp. Plugin-kind or plugin-linked jobs: strict atomic **0600**, no in-place fallback, directory fsync on non-Windows (`:33-43`).

### 2.6 Graph maps

`SourceOrganization` (`src/core/source-organization.ts:5-22`): `{version: 1, folders: SourceFolder[], placements: Record<string, SourcePlacement>}`; `SourceFolder = {id, name, parentId:string|null, createdAt, importPath?}`; `SourcePlacement = {folderId:string|null, name?}`. `parseSourceOrganization` validates version, unique non-empty folder IDs/names, non-cyclic parents, placement folder IDs exist and names non-empty; on any failure **throws** (`:70-90`). Writes are operation-based (`create-folder`, `rename-folder`, `rename-source`, `move`, `delete-folder`; `:41-46, 92-135`), not whole-state client writes.

`NotesSource` (`contracts/graph.ts:80-92`): `{id, filePath, importedAt, contentFp? (legacy, ignored), extractions?:ExtractionRunUsage[]}`; map keyed by `src_…` id (`store/graph.ts:317-318`). Upsert preserves prior `extractions`; append idempotent per `startedAt`.

`positions.json`: `{positions: Record<nodeId, {x:number,y:number}>, updatedAt:ISO}`; both coordinates must be finite (`graph.ts:241-267`). Rebuildable, unstamped, read-only for everything except the incremental settle (`ports.ts:142-147`).

### 2.7 Render settings (`src/core/render-settings.ts`)

`GraphRenderSettings` (`:43-69`), all required after sanitize:
`sizeUnits:"world"`, `nodeSize`, `edgeWidth`, `arrowLength`, `labelZoom`, `labelSize`, `clusterLabels:boolean`, `clusterLabelSize`, `regions:RegionTuning`, `physics:PhysicsTuning`.

`RegionTuning` (`:130-155`): `dilation`, `blur`, `bitmap` (one of `128,192,256,384,512`), `edgeAlpha`, `enabled`. Defaults `{dilation:20, blur:40, bitmap:256, edgeAlpha:0.2, enabled:true}` (`:157-165`).

`PhysicsTuning` (`:195-216`): `chargeStrength`, `linkStrength`, `linkDistance`, `gravity`, `clusterPull`, `velocityDecay`, `depthMode` (`off|vertical|radial`), `depthStrength`, `depthSpacing`, `depthBaseRadius`. Defaults (`:218-232`): `-240, 1, 40, 0.12, 0.15, 0.4, "off", 0.8, 60, 220`.

`sanitizeRenderSettings` (`:79-113`): missing keys → defaults; non-physics knobs snap to 11-stop ladders (`:288-301, 313-318`); physics clamps to ranges (`:320-328`); a legacy file without `sizeUnits:"world"` resets `nodeSize/arrowLength/labelSize/regions.dilation` to defaults (semantics changed). Whole file is read-modify-write, tab indent.

### 2.8 Settings (`src/core/settings.ts`, `settings-resolution.ts`, `src/server/settings-body.ts`)

`UserSettings` delta record (`:538-553`): `version` (required after sanitize), optional `general`, `dictation`, `claudeCode`, `agent`, `models`, `customProvider`, `appearance`, `graph`, `compaction`, plus `[key:string]:unknown` (**unknown top-level keys preserved verbatim**, except dead key `chat` stripped; `:971-979`). `CURRENT_SETTINGS_VERSION = 1` (`:45`); version sanitize: integer ≥ 1 else set to 1 (`:934`); **no newer-version refusal** — unknown newer values pass through (store/settings.ts:106-108).

Factory defaults (`FACTORY_SETTINGS`, `settings.ts:588-611`), resolved by "explicit wins; absent → factory" except models (BYOK, no factory pins; empty chain → `null`/`undefined` and 503 `models_not_configured`):

| Section | Key | Default | Read sanitize / write parser |
|---|---|---|---|
| `general` | `autoUpdate` | `true` | bool; write must be bool (`settings-body.ts:88-99`) |
| `dictation` | `language` | `"en"` | `isDictationLanguage`; write rejects unsupported (`settings-body.ts:479-485`) |
| `claudeCode` | `enabled` | off (absent/invalid) | bool; empty section = off (`settings-body.ts:101-108`) |
| `agent` | `workerRequestConcurrency` | `8` | positive **safe integer** only; invalid drops on read, write 400 (`:783-785`, `settings-body.ts:159-164`) |
| `agent` | `models` | `{}` (per-background-role overrides) | roles: `researcher,demoBuilder,visualMaker,extractor,auditor,sideQuestion` (`settings.ts:50-61`); each `{model?:{provider,id}, thinkingLevel?}` |
| `agent` | `tools` | `{}` (absent = enabled) | boolean map; **write** rejects keys outside `WRITABLE_TOOL_KEYS` (`:180-196`) |
| `agent` | `prompts` | `{}` (absent = override off) | boolean map keyed by segment path |
| `agent` | `search` | `{}` | `{engine?:SearchEngineId}`; write rejects unknown engine (`:200-209`) |
| `agent` | `graphTools` | `{}` (absent = ON) | `{enabled?:boolean}`; effective gate = `graph.enabled && (graphTools.enabled ?? true)` (`settings-resolution.ts:296-301`) |
| `agent` | `fileAccess` | absent = OFF | `{restricted:boolean, folders:string[]}`; malformed → **blocked** `{restricted:true, folders:[]}`, never unrestricted (`settings.ts:815-821`); folders absolute or `~/`; strict parser `file-access.ts:20-41` |
| `models` | `strong/cheap/vision` | empty (unset) | slot = `{model?:{provider,id}, thinkingLevel?, cacheRetention?}`; `cacheRetention ∈ none|short|long`; a slot without `model` is inert on read, **rejected on write** (`settings-body.ts:413-442`) |
| `customProvider` | `credentialBindingId?, authMode?, baseUrl?, models?, overrides?, manualModels?` | No factory section; absent/invalid means not configured | `baseUrl` normalized http(s); 32-hex binding; discovered models + user pins; tri-state `reasoning` (`settings.ts:266-285, 737-769`) |
| `appearance` | `theme` | `"default"` | slug `isThemeId`; existence checked by route |
| `appearance` | `background` | `null` | `#hex` or null (`:625-636`) |
| `appearance` | `colors` | `{}` | 9 override keys (`themes.ts:46-56`), `#hex` or null |
| `appearance` | `fontFamily` | `null` (Source Sans 3) | non-empty string or null |
| `appearance` | `proseFontSize` | `16` | clamp read 12–24; write integer 12–24 |
| `appearance` | `codeLigatures` | `false` | bool |
| `appearance` | `sessionNameSerif` | `true` | bool |
| `appearance` | `compactSessionList` | `false` | bool |
| `appearance` | `transcriptMaxWidth` | `null` (Full) | even integer 46–120 rem (`settings.ts:455-468`) |
| `appearance` | `adaptiveQuestions` | `true` | bool |
| `appearance` | `mdRendering` | `{headingWeight:900, boldColor:null, italicColor:null}` | heading weight clamp 100–900 |
| `appearance` | `expandByDefault` | `userThinking:true, why:false, agentThinking:false` (`settings.ts:405-412`) | per-kind bool map |
| `graph` | `enabled` | `true` | bool; master data switch |
| `graph` | `rendering` | `true` | bool; display-only switch |
| `graph` | `extractionChunkTokens` | `4096` | positive finite, floor **500** (read clamps; write rejects below; `:616, 881-905`, `settings-body.ts:389-404`) |
| `compaction` | `thresholdTokens` | `150_000` | floor **32_000** (read clamps; write rejects below; `:911-922`, `settings-body.ts:462-474`) |
| `compaction` | `includeReasoning` | `false` | bool |

Thinking levels enum: `off, minimal, low, medium, high, xhigh, max` (`settings.ts:648-656`). Default order for unset levels: `medium, low, high, minimal, xhigh, max` (`:97-104`). Role→slot: prober/teacher/sideQuestion → strong; researcher/demoBuilder/extractor/auditor → cheap; visualMaker/pdfReader → vision (`:329-339`).

PUT semantics: `PUT /api/settings/[section]` is **replace-whole per section**; unknown body keys dropped; sections `general, chat, agent, appearance, graph, compaction, models, dictation, claudeCode` (`settings-body.ts:526-538`). The `chat` route parser is a compatibility name; persisted legacy top-level `chat` is deliberately stripped by disk sanitization. `customProvider` connects via `POST /api/custom-provider`, not a section. Disk keys are sanitized on every read and again on write (`store/settings.ts:84-125`). `readFileAccessSettings` uses a strict view that distinguishes absent prefs from corruption (`:31-82`).

Settings details that must remain distinct:
- Defaults are **resolution-time values**, not a fully materialized disk object. Absent `models.strong/cheap/vision` means unconfigured (there are no model defaults); chat admission requires all three slots to carry a model. `agent.models/tools/prompts/search/graphTools` default to `{}`; tool keys default enabled, prompt overrides default off, graph tools default enabled, and search has no engine fallback (`settings.ts:97-104, 354-389`; `settings-resolution.ts:296-301`).
- `agent.models` accepts only the six background roles; a valid role override has a `{model:{provider,id}}` and/or a valid `thinkingLevel`. Model slots accept `strong/cheap/vision`, with `cacheRetention` only `none|short|long`. Read sanitization drops invalid pieces; PUT rejects invalid role/slot shapes and a present slot without `model` (`settings.ts:50-61, 658-700`; `settings-body.ts:109-158, 413-442`).
- `customProvider` is non-secret endpoint metadata. Sanitization accepts only 32 lowercase hex `credentialBindingId`, `authMode` `keyless|apiKey`, normalized absolute HTTP(S) `baseUrl` without credentials/query/fragment, nonempty trimmed model IDs (deduplicated; last duplicate wins), `image/reasoning` only when true, and positive integer context/max-token values. Overrides trim model IDs, keep positive integer context/maxTokens (floor 1) and boolean reasoning; manual IDs are trimmed/deduplicated. Factory fallback budgets are context 8192 and output 4096, not persisted settings defaults. `CUSTOM_OPENAI_API_KEY` remains in auth storage, not settings (`settings.ts:219-285, 703-769`; `custom-provider-auth.ts`).
- Appearance read sanitization rounds/clamps finite `proseFontSize` to 12–24; valid transcript width is an even integer 46–120 rem (invalid means Full). Markdown heading weight rounds/clamps 100–900; invalid colors become null. PUT is stricter: font size integer 12–24, transcript width on the 2-rem ladder, heading weight integer 100–900, and only known disclosure/color keys (`settings.ts:392-468, 825-876`; `settings-body.ts:257-363`).
- Graph and compaction disk reads accept finite positive numeric values, floor fractions, and clamp to their floors 500 and 32,000; invalid/nonpositive values drop to factory fallback. PUT rejects values below floor after flooring. `graph.enabled` and `graph.rendering` are booleans; dead embedding/clustering/labeling fields are discarded (`settings.ts:881-928`; `settings-body.ts:366-405, 444-475`).
- `appearance.theme` is a syntactically valid theme slug on disk; missing or nonexistent active theme resolves to `default`. `claudeCode.enabled` is opt-in and absent/invalid is off. `dictation.language` must be in the supported language list; invalid on disk becomes an empty section and PUT rejects it (`settings.ts:837-880`; `settings-body.ts:101-108, 479-485`).

### 2.9 Themes (`src/core/themes.ts`)

12 color keys in order: `background, accent, surface, bold, border, italic, text, code, textMuted, error, success, warning` (`:23-36`), each `#rgb`/`#rrggbb`. `ThemeFile = {name:string, mode:"dark"|"light", colors:ThemeColors}` (`:63-68`). ID = slug derived from name: NFD, strip diacritics, lowercase, non-alnum→`-`, truncate 64, trim dashes (`:112-126`); builtin IDs reserved (`isBuiltinThemeId`, `:211-214`). 11 builtins including `default` (`:144-206`). Settings `appearance.theme` names the active theme; absent/unknown → `default` (`:216-221`). Import validates strictly, unknown keys dropped (`:86-110`).

### 2.10 Auth and credentials

**auth.json** (`src/store/auth.ts`): flat `{VAR: value}` JSON map, tab indent + trailing **newline**, mode **0600** (`:93-100`). Values opaque strings; ordinary read filters non-strings (`:73-87`) and treats absent/corrupt as `{}`; **writes use strict read** — only ENOENT (with usable parent dir) = `{}`, unreadable/corrupt/non-object throws `AuthStorageError` (`:29-71, 106-118`). Unknown vars preserved verbatim. Two reserved keys cannot be set through the ordinary API: `__learnharness_custom_provider_binding` (`custom-provider-auth.ts:4`, stores JSON-stringified `CustomAuthBinding {version:1, id:32-hex, baseUrl?, authMode:"apiKey"|"keyless"|"disabled", fileKeyBaseUrl?}`) and `CUSTOM_OPENAI_API_KEY` (`auth-keys.ts:154-158`). They are written atomically together by `writeCustomAuth` (`store/auth.ts:137-145`).

Provider key catalog (`auth-keys.ts:108-145`) — 35 rows, e.g. `ANTHROPIC_API_KEY`, `OPENAI_API_KEY`, `OPENROUTER_API_KEY`, `GEMINI_API_KEY`, `XAI_API_KEY`; curated service keys `DEEPGRAM`,`TAVILY`,`BRAVE`,`EXA`,`FIRECRAWL`,`OLLAMA` (`:32-69`). Shape validation on write: curated prefixes/floors (`tvly-`≥20, `fc-`≥20, Brave/Deepgram ≥20, Exa/Ollama ≥12) and provider keys generic ≥12 no whitespace (`:186-222`). Values trimmed; masked status never returns plaintext (`:224-249`).

Env precedence (`src/server/keys.ts`): real process env (incl. `.env.local` in dev) **wins**; at boot every file var absent in env is fill-gapped into `process.env` and tracked in a `globalThis` provenance record `Symbol.for("lh.authBoot")` (`auth-env.ts:1-28`, `keys.ts:87-126`). `initAuthEnv()` is idempotent; saves/deletes update file + env together (`:209-244`). `LH_IGNORE_ENV_KEYS=1` deletes all managed env vars so only `auth.json` counts (`:28-39, 105-112`). `externalCliEnv()` strips fill-gapped vars and `LH_DESKTOP_API_SECRET`/`LH_DESKTOP_SERVER` before spawning external CLIs (`auth-env.ts:16-27`).

**Subscription connection files** (web/dev, beside `AUTH_FILE`, **not** under `data/`; `docs/development.md:69`, `src/server/web-subscriptions.ts:7,56`):
- `chatgpt-credentials.json`: `{version:1, hostId:"urn:uuid:…", activeId:string|null, registrations:[{id, clientId, issuer, subject, email?, background?, reconnectRequired?, tokens?:{idToken, scopes:string[], expiresAt, accessToken?, refreshToken?}}], allowBackgroundUse?:boolean}`; validated strictly (`electron/chatgpt.cjs:38-55`).
- `github-copilot-credentials.json`, `xai-credentials.json`: `{version:1, allowBackgroundUse:boolean, connectionId?:UUIDv4, credential?:{type:"oauth", access, refresh, expires:number, availableModelIds?:string[], enterpriseUrl?}}`; `connectionId` and `credential` must be both present or both absent (`electron/subscription-store.cjs:6-33`).
- Files written atomically (temp `<file>.<uuid>.tmp`, 0600, file fsync, rename, directory fsync on Unix); corrupt data throws and is never overwritten; ENOENT defaults to `{version:1, allowBackgroundUse:true}` (`:34-63`). Refresh serialization is process-local — one server per credential directory.
- Packaged desktop: all three credential files live directly under `app.getPath("userData")` (`chatgpt-credentials.json`, `github-copilot-credentials.json`, `xai-credentials.json`); credentials stay in Electron main, and the server receives them over a private IPC transport guarded by `LH_DESKTOP_SERVER`/`LH_DESKTOP_API_SECRET`; no fallback to web files (`electron/main.cjs:721-729`, `docs/development.md:59,67`, `tests/chatgpt-file-store.test.ts:123`, `tests/subscription-stream.test.ts`, `tests/web-subscriptions.test.ts`). The no-Electron port must choose a new credential owner/transport while preserving the file schemas.

### 2.11 Plugin records

- `PluginAgentRecord` (`src/core/plugin-agents.ts`): `version:1`, `id` (`^[A-Za-z0-9_-]{1,128}$`), `definitionId`, `messages[]` (roles user|assistant|toolResult|system), `pending[]` (toolCallId,toolName), `acceptedInputs:string[]`, `createdAt`, `updatedAt`, `status ∈ idle|running|waiting|error|interrupted`. One JSON file per plugin-local session, normally `<plugin data>/agents/<id>.json` (`store/plugin-agent-records.ts:10-23,25-30`). Atomic 0600 temp+fsync+rename; validation before and after serialization (`:57-76`).
- `PluginTaskRecord` (`src/core/plugin-workers.ts`): `version:1`, strict validator in `store/plugin-task-records.ts:14-47` — `id`, `definitionId`, `requestId`, `createdAt`, `updatedAt` (parseable ISO), `prompt`, `input` (required key), `maxTurns?`, `turns` (≥0 safe int), `purpose:"user"|"background"`, `model{provider,id,thinkingLevel?}`, `timeoutMs?`, `activity?`, `status ∈ queued|running|succeeded|failed|cancelled|interrupted`, terminal `result`/`completedAt`/`error{code,message}` consistency, `messages[]` with per-role shapes, optional `usage`. Stored at `<plugin data>/tasks/<id>.json` (`:119-132`). Atomic 0600 temp+fsync+rename + dir fsync; JSON-safety precheck (no NaN/cycles/non-plain objects) (`:86-115`).
- Directory safety: `safePluginDataDirectory` resolves root, rejects symlinks and path escape (`store/plugin-data-paths.ts:9-29`). Core IDs reserved; conflicting community copies skipped with a diagnostic (`docs/architecture.md:186-190`).
- Boot recovery: queued/running task records → `interrupted` with `completedAt=now` and `error.code="interrupted"`, message "Task interrupted by server restart; no work was replayed" (`plugin-task-records.ts:154-184`).
- `plugins-state.json`: `{version:1, enabled:Record<pluginId,boolean>, communityEnabled:boolean, catalog:Record<string,CatalogInstall>}`; strict type check, default when absent (`plugin-host.ts:103-136`).

### 2.12 Version / guard summary

| Family | Stamp | Absent | Newer |
|---|---|---|---|
| Chat | inline `version`, writes 2 | v1, valid | `getChat` → `null`, never rewritten |
| Graph family (4 JSONL + sources + source-organization + render-settings) | `graph/format.json {version:1}` | v1, valid; reads never create it | `assertGraphFormat()` **throws** on every graph-family read |
| Positions | none | valid | n/a (rebuildable) |
| Settings | inline `version`, currently 1 | sanitize sets 1 | passes through untouched (sanitizer preserves unknowns) |
| Plugin agent/task records, source-organization, subscription files, plugins-state | inline `version:1` | usually invalid/default | strict validators throw/reject |

One-way mutation at adapter load: `src/store/graph.ts:298-315` **deletes** legacy `graph/edges.jsonl` and `graph/events.jsonl` when present. Importing the graph store is therefore not a purely read-only inspection. Golden fixtures deliberately contain **no** `format.json` and **no** chat `version` (unstamped legacy) (`tests/fixtures/golden-data/README.md:40-46`, `tests/schema-stamps.test.ts:110-117`).

### 2.13 Single-writer rule

Adapters are wired once in `src/server/stores.ts:19-26`; singletons are anchored on `globalThis` so separately compiled Next route modules share them (`docs/architecture.md:190`, `core/events.ts:74-84`). Same-event-loop serialization is **not** cross-process locking or crash atomicity; use **one server owner per data/auth profile** (`docs/architecture.md:164`). Notifications (`SERVER_EVENT_TYPES`: turn-started, turn-settled, jobs-changed, activity-changed, chats-changed, sources-changed, subscriptions-changed, record-changed, compaction-changed, side-chats-changed, plugins-changed, plugin-message; `core/events.ts:51-64`) are process-local, ephemeral, no durable replay; consumers refetch after notification ("notify-then-fetch"). Writes announce after the write lands; a terminal notification means work settled, not that a disk write succeeded (`docs/architecture.md:168`).

### 2.14 Golden fixtures (`tests/fixtures/golden-data/`)

Real user data, verbatim, never hand-edited; an intentional format change updates fixtures in the same commit (`README.md:1-14`). `tests/golden-fixtures.test.ts` copies the dir to a temp dir, sets `LH_DATA_DIR` **before** dynamic imports, and reads everything via production stores. It asserts:

- both chat records parse, folds run (phase, dangling question, active problem), and `toLlmMessages` yields legal provider messages with every tool call answered (`golden-fixtures.test.ts:68-112`);
- marker coverage: every custom marker kind must appear — `graph-context`, `probe-handoff`, `subagent-steer`, `subagent-abort`, `plan-block`, `practice-thinking`, `practice-next`, `problem-dismissed`, `compaction` (`:114-135`);
- core teach tools (`quiz, ask_user_question, plan_init, probe_done, recall, explain, research, demo, visual, pdf`) and practice tools (`problem, conclude`) appear in real records (`:137-160`);
- graph: ≥250 nodes, ≥150 chains, ≥5 checkpoints, ≥90 coverage, ≥1 source; `getGraph` + `deriveView` build end-to-end, ≥90 `impLinks` (`:162-184`);
- render settings and ≥300 positions parse (`:186-195`);
- five jobs cover kinds research/demo/visual/pdf and statuses done/error (`:197-213`);
- settings stamp version 1 with model slots (`:215-220`);
- **reads are byte-identical** — the temp data dir is unchanged after everything (`:222-231`).

Fixture files: `chats/chat_mv27rrra_feff23b6.json` (teach master, 382 KB, 95 messages, 25 turns, plan tree, per-chat model override), `chats/chat_mv293wv5_10656952.json` (practice lifecycle), `graph/{nodes,chains,sessions,coverage}.jsonl`, `graph/{sources,positions,render-settings}.json`, 5 `jobs/*.json`, `settings.json`. The teach chat has no `version`, no `kind`. Settings fixture: version 1, `agent.tools.explain=false`, three model slots, `compaction.thresholdTokens=50000` (read). Graph `sessions.jsonl` lines carry `chatId:"src_…"` for imported notes. *(verify: exact counts beyond those asserted in the test.)*

---

## 3. Rust design

### 3.1 Crates / modules

| Crate | Responsibility |
|---|---|
| `lh-paths` | Resolve `ROOT`, `DATA_ROOT`, `AUTH_FILE`, all path constants once at startup. Mirrors `config.ts`. Env read once, before any store construction. |
| `lh-contracts` | Serde types for every schema above, with defaults, enums, and `#[serde(flatten)]` escape hatches. No I/O. |
| `lh-store-api` | Port traits (one per entity: `ChatStore`, `GraphStore`, `JobStore`, `SettingsStore`, `ThemeStore`, `PromptOverrideStore`, `AuthStore`, `SourceOrgStore`, plugin record stores). Mirrors `core/ports.ts` semantics, including which methods are silent vs notifying. |
| `lh-store-fs` | Synchronous filesystem adapters. Owns atomic write, version guards, corruption policy, event emission. One impl per file family. |
| `lh-settings` | `UserSettings`, `FACTORY_SETTINGS`, sanitizer, `resolveSettings`, strict section parsers (the `settings-body.ts` behavior). |
| `lh-auth` | Auth JSON map, env fill-gap/provenance, key shape validation, custom binding, subscription credential readers. |
| `lh-events` | Process-local notify bus (`tokio::sync::broadcast` or a simple `Mutex<Vec<Weak<…>>>`), mirrors `SERVER_EVENT_TYPES`. |

Crate choices (one-line reasons):
- **serde + serde_json**: only Rust serde can express `Option`/`default`/flatten needed for lossless delta records. Use `preserve_order` feature (or `indexmap`) so unknown key order survives rewrites. *(verify: `serde_json` `preserve_order` uses `indexmap`; current version per Cargo.lock at implementation time.)*
- **std::fs** for store I/O: TS uses sync fs deliberately to make read-modify-write sections atomic without locks. Keep sync I/O behind an async facade via `tokio::task::spawn_blocking` if the backend is async; do **not** interleave `await` inside a RMW.
- **thiserror** for typed store errors (corrupt file, future stamp, unsafe path) — maps cleanly to HTTP 400/404/503/409 semantics elsewhere.
- **sha2** for image snapshot identity and extraction fingerprints. *(verify: extraction coverage fp is sha256 of view lines, `contracts/graph.ts:150`.)*
- No database crate. Ports explicitly allow a future SQLite drop-in (`ports.ts:6-8`); keep that boundary intact.

### 3.2 Key types (sketch)

```rust
// lh-contracts
#[derive(Serialize, Deserialize, Clone, Default)]
#[serde(default)]                       // absent fields = Default; unknown fields captured below
pub struct ChatRecord {
    pub id: String,
    pub title: String,
    pub created_at: String,             // #[serde(rename = "createdAt")]
    pub updated_at: String,
    pub messages: Vec<LhMessage>,
    pub image_snapshots: Option<BTreeMap<String, ImageSnapshot>>,
    pub kind: Option<ChatKind>,         // absent = teach
    pub tree: Option<PlanTree>,
    pub turns: Option<Vec<TurnUsage>>,
    pub extractions: Option<Vec<ExtractionRunUsage>>,
    pub settings: Option<ChatSettings>,
    pub side_chats: Option<Vec<SideChatThread>>,
    pub version: Option<u32>,           // None = v1; writes stamp 2
    #[serde(flatten)]
    pub extra: serde_json::Map<String, serde_json::Value>,
}
```

`LhMessage` should preserve the parsed JSON object (or use variants with flattened unknown fields) so provider-specific fields (thinking signatures, usage detail, annotation maps) survive. `content` blocks stay as `serde_json::Value` or a tagged enum with a catch-all. `details`, `input`, `result`, `usage.calls[]` remain JSON values — same treatment TS gives `unknown`. These types preserve semantic JSON, not byte identity; byte identity applies to read-only fixture operations. `BTreeMap` is unsuitable where serialized property order must match source order; use an insertion-ordered representation plus JS integer-key ordering where byte matching is required.

```rust
pub enum ChatVersionGuard { AbsentIsV1, Future(u32) } // Future => Ok(None) from get_chat, never rewrite

pub trait ChatStore: Send + Sync {
    fn get_chat(&self, id: &str) -> Result<Option<ChatRecord>, StoreError>;
    fn save_messages(&self, id: &str, msgs: &[LhMessage]) -> Result<(), StoreError>;
    // ... mirror ports.ts exactly, including which methods emit events
}
```

Graph JSONL: deserialize each line with a validator that checks required fields and accepts extras (`deny_unknown_fields` must **not** be used — TS guards accept extra keys). Preserve extras in the returned value (`serde_json::Value` object or flattened extras), because a rewrite can re-emit loaded records; append/rewrite encoding is compact one-object-per-line. `format.json` guard lives in one `graph_format` module called by every graph-family read (`assert`) and write (`ensure`).

### 3.3 Lossless round-trip rules

1. **Serialization**: match each writer, not a generic JSON policy. Tab-indent JSON (`JSON.stringify(value, null, "\\t")`) is used by chat, jobs, settings, sources, positions, render-settings, auth, source-organization, themes, and plugin records. Compact JSON is used for graph JSONL, plugin install-state and subscription credential files. Trailing newline: yes for auth, graph `format.json`, source-organization, themes, plugin agent records, subscription credential files, JSONL lines, and debug JSONL/captures; no for chat, jobs, settings, sources, positions, render-settings, plugin task records, and plugin install state. Plugin task records are compactly indented with tabs but have no final LF (`plugin-task-records.ts:98`). Background captures instead use two-space indentation and final LF (`background-capture.ts:83`). Key order follows JavaScript property enumeration: integer-index-like keys first in ascending numeric order, then other string keys in insertion order. `preserve_order` covers only the latter; it does not by itself reproduce JS enumeration. Also match JSON.stringify number/string behavior (notably `-0 → 0`, non-finite numbers → `null`, omission of undefined object properties, and JS exponent formatting). A read-only parse must never rewrite the file; exact write bytes require family-specific golden-byte tests. `serde_json` default formatting is not a byte-parity guarantee.
2. **Unknown fields**: preserve on settings (top-level), auth, chat records, graph node/chain lines; drop on section PUT bodies and theme imports (TS drops unknown body keys). Match exactly.
3. **Optional vs missing**: `Option<T>` + `#[serde(default)]`; `skip_serializing_if = "Option::is_none"` to avoid writing `null` for absent TS fields. `number | undefined` usage fields must serialize as **omitted**, not `0`.
4. **Version**: stamp-on-write at one choke point per family (chat `write_chat`, graph `ensure_graph_format`). Read guards never write. Golden fixtures must read without creating `format.json`.
5. **Corruption policy per family** must be reimplemented literally (§2.3): chat = skip file; graph JSONL = skip line; graph maps = `{}` or throw depending on family; settings = null → defaults; auth = strict on writes only; plugin records = throw.
6. **Single-writer**: TS has synchronous operations and no locks: same event-loop calls do not interleave within an operation, but concurrent processes/writers can race and last rename wins. A Rust implementation needs its own synchronization if it allows concurrent threads; that is a port implementation safeguard, not a behavior currently guaranteed by the TS adapter. Do not hold locks across `await`.

#### Rust serde checklist

| Family | Serde/read rule | Write encoding rule |
|---|---|---|
| Chats, jobs, settings, sources, positions, render settings, auth, source organization, themes, plugin records | Use `serde_json::Value` or typed structs with `#[serde(default)]` only where absence has a known default; capture unknown fields only where TS retains them. Preserve insertion order for arbitrary objects. Keep `Option<T>` distinct from explicit JSON null. | Tabs, not serde_json's default two spaces. Match each trailing-newline rule above. For output bytes, implement/test JavaScript property enumeration (integer keys first), JS number formatting, and JS `undefined` omission; serde attributes alone do not provide JSON.stringify semantics. |
| Graph JSONL | Parse each nonblank line independently; corrupt JSON and shape-invalid rows are skipped. Validate required fields, accept unknown keys, and retain extras because rewrite may write those records back. | Compact JSON.stringify-equivalent object plus `\\n` per appended row. Full rewrite uses compact rows joined by LF and has a final LF only when nonempty. |
| Pi messages and arbitrary unknown payloads | Keep an extensible JSON value/object representation; typed known fields must not discard unknown keys. Do not convert all numbers to `i64`: JS `number` is IEEE-754 binary64, and large integers may already be rounded by JS before persistence. | Preserve number meaning, null, arrays, and nested objects. JS omits object properties whose value is `undefined` but emits explicit `null`; use `skip_serializing_if` for absent optionals. JSON.stringify emits non-finite JS numbers as null and normalizes negative zero to zero. Test representative exponent thresholds and escaping against fixtures because serde_json's formatter is not guaranteed byte-identical. |
| Versioned records | Read guards are family-specific: chat absent means v1 and future version returns null; graph absent/corrupt sidecar means v1 but future integer throws; settings sanitizes bad version to 1 and passes newer versions; strict inline-v1 records reject invalid stamps. | Inject stamps only at the same write choke points as TS. Reads never stamp or migrate data except documented graph legacy-file purge. |

Notes: `serde_json`'s `preserve_order` feature uses an insertion-ordered map implementation, but that is not enough for JS's integer-index property order. JSON number parsing/printing is the highest risk for byte comparison: Rust integers/floats and serde_json's shortest-roundtrip output need not match JavaScript's binary64 parse and `JSON.stringify` notation at every boundary. Avoid `i64/u64` for untrusted JS `number` fields unless the TS validator explicitly requires safe integers; use f64 semantics for general JSON numbers and enforce safe-integer ranges where TS does.

### 3.4 Async-or-sync decision note

The TS original is **synchronous fs** with no awaits inside RMW — that is the concurrency contract. For the Rust port:
- If the backend is async (likely, for Pi streaming), **either** keep store methods synchronous and call them directly in non-async sections, **or** expose async wrappers that run sync code on one `spawn_blocking` lane per entity. Never `await` between read and write of the same record.
- If the backend is sync/threaded, keep sync store calls and rely on the single `AppState` lock.
- The Pi boundary is async regardless (§02/07). The store must not depend on Pi's runtime; it only stores bytes Pi produced.
This is an architecture-level choice; the hard constraint is "no logical interleaving inside a read-modify-write", not "async vs sync".

### 3.5 Interaction with Pi / UI / storage

- Store receives already-built `LhMessage` values from the agent layer; it does not reinterpret them. `toLlmMessages`/`projectView` are derived views owned elsewhere (§02/03).
- Storage notifications go to the event bus only at the points TS emits (§2.13); the UI refetches canonical records. Do not emit on silent writers.
- Auth: the store reflects file keys into the environment at boot (`lh-auth`), since Pi resolves provider keys from env natively. Preserve `LH_IGNORE_ENV_KEYS` and `externalCliEnv` behavior for Claude Code.
- Paths are resolved once at startup; the desktop host supplies `LH_DATA_DIR`/`LH_AUTH_FILE` equivalents.

---

## 4. Risks and hard parts

1. **Serialization parity.** Tab indentation, compact JSON, key order, number formatting, and per-file trailing-newline rules differ across families. A custom formatter and an explicit JavaScript-compatible value serializer may be needed for bytes written back; `preserve_order` alone is insufficient. The golden fixture law requires reads to be non-mutating, while write-byte parity should be tested with fixed expected output.
2. **Pi message fidelity.** `LhMessage` embeds provider-specific shapes (thinking signatures, tool-call blocks, usage fields, CLI context windows, occurrence annotations). With `node_modules` absent, the exact `@earendil-works/pi-ai` 1.7.0 union must be re-derived at port time. A lossy enum would silently corrupt replay. *(verify)*
3. **Lazy versioning asymmetry.** Chats stamp on write but accept unstamped reads; graph stamps on write and refuses newer on read; settings accepts newer. Getting any one wrong either rewrites data the build doesn't understand or rejects valid legacy data.
4. **Corruption policy divergence.** Seven families have seven different "corrupt file" behaviors. A single generic error handler will regress at least some of them.
5. **The graph adapter mutates on load.** Legacy `edges.jsonl`/`events.jsonl` are purged at import. A "read-only" Rust inspection tool must decide whether to reproduce this destructive behavior.
6. **Secrets and modes.** 0600 on auth/subscription/plugin records, strict readers that refuse to overwrite corrupt files, env precedence with provenance, and no plaintext masking leaks. A partial implementation can destroy a hand-edited key file.
7. **Cross-process assumptions.** Filesystem atomicity is rename-only; no directory fsync for most families, no locks. Single-writer is an operational contract, not enforced. A Rust port with multiple threads/processes must not assume otherwise.
8. **Number representation.** JS numbers are IEEE-754 binary64; serde's integer/float distinctions and formatter can produce different bytes. Preserve numeric meaning (e.g. `-452.69105982104526`), JS `-0`/non-finite behavior where values can be written, and the safe-integer checks explicitly made by TS. Do not assume `usize` or `i64` is equivalent for general JSON numbers.
9. **Subscription credential split.** Web stores files beside `auth.json`; packaged desktop keeps credentials in Electron main behind a private IPC with `LH_DESKTOP_*` guards. With Electron removed, a new credential owner and transport must be designed (§07), but file formats must stay readable.
10. **Settings forward-compat.** Unknown top-level keys preserved except `chat`; dead graph rungs and `mode`/`lightBackground` are dropped. Reproducing this exact strip/preserve list matters for old records.

---

## 5. Open questions for the owner

1. Backend stack is undecided (§07); this draft assumes sync-store-with-async-facade is viable. Confirm the final choice before implementing `lh-store-fs`.
2. Should the Rust port keep the graph sidecar `format.json` and the one-way legacy-ledger purge, or drop the purge? (Dropping is a behavior change but makes reads truly read-only.)
3. Unknown-field preservation: full (settings/auth/chat/graph lines) vs strict drop? Current TS is mixed; confirm the parity target for each family.
4. How should the no-Electron end state own subscription credentials and provide the private transport? Existing Electron credential location and web file formats are now verified; only the replacement owner/transport is undecided.
5. Do debug artifacts (`provider-events`, `background-captures`) need parity, or can they be dropped? They are env-gated and have no automatic expiry.
6. Is SQLite a near-term goal or only a future drop-in behind the ports? (Ports mention it; no current code.)
7. Should `plugins-state.json` and community catalog files be ported now or deferred with plugins/themes (priority 4)?
8. Prompt-segment discovery lives in the agent layer and imports source `.md` files from the bundle; with a Rust build, how are bundled prompt assets located? (Bundle-anchored like `teacherPrompt`.)

---

## 6. Parity tests

### Existing tests that cover this area

| Test | What it pins |
|---|---|
| `tests/golden-fixtures.test.ts` | Real-data reads through production paths, marker/tool coverage, graph derivation, byte-identical reads (§2.14). |
| `tests/schema-stamps.test.ts` | Lazy chat v2, graph format sidecar, newer-refusal, fixtures unstamped. |
| `tests/data-dir-seam.test.ts` | `LH_DATA_DIR` relocation vs default `data/`, prompts stay root-anchored. |
| `tests/chat-birth-stamp.test.ts`, `tests/chat-store-events.test.ts`, `tests/chat-kind.test.ts`, `tests/chat-flow.test.ts` | Chat create/stamp, event silence law, kind default, save/turn flow. |
| `tests/atomic-write.test.ts`, `tests/store-writes-atomic.test.ts`, `tests/store-delete-leftovers.test.ts` | Temp+rename, held-file fallback, leftover temp cleanup. |
| `tests/jobs.test.ts`, `tests/job-write-integration.test.ts`, `tests/job-delivery-recovery.test.ts` | Job record shape, strict plugin writes, delivery recovery. |
| `tests/graph.test.ts`, `tests/graph-rename-labels.test.ts` | Graph store ledgers, shape guards, derivation. |
| `tests/render-settings.test.ts`, `tests/render-settings.test.tsx` | Render settings sanitizer/defaults. |
| `tests/settings*.test.ts` (`settings`, `settings-body`, `settings-resolution`, `settings-pure`, `settings-store`, `settings-admission`, `models-settings-repair`, `disclosure-store`, `file-access-settings`) | Full settings schema, strict PUT parsers, resolution, sanitizer, file-access policy. |
| `tests/auth-store.test.ts`, `tests/auth-keys.test.ts`, `tests/auth-provider-keys.test.ts`, `tests/server-keys.test.ts`, `tests/fresh-env-keys.test.ts`, `tests/zero-keys.test.tsx`, `tests/api-key-hook.test.ts` | Auth JSON modes/strictness, key catalog, env precedence, fresh-user switch. |
| `tests/chatgpt-file-store.test.ts`, `tests/subscription-auth.test.ts`, `tests/web-subscriptions.test.ts`, `tests/web-subscription-payload.test.ts` | Subscription credential schemas, 0600, rotation, payload exclusion. |
| `tests/themes.test.ts`, `tests/themes-api.test.tsx` | Theme schema/slug validation and API. |
| `tests/prompt-overrides.test.ts`, `tests/prompt-segment-settings.test.tsx` | Override path grammar, file CRUD, switches. |
| `tests/plugin-agents.test.ts`, `tests/plugin-task-records.test.ts`, `tests/plugin-*.test.ts` | Plugin record validation, atomic writes, recovery. |
| `tests/learner-image-snapshots.test.ts` | Snapshot SHA identity and dedupe. |

### New black-box tests for the Rust port

- **Fixture corpus round-trip**: copy `tests/fixtures/golden-data/` into a temp dir, set the data/auth env seams, and assert every record parses exactly as the TS suite does — including ≥250 nodes, ≥150 chains, ≥300 positions, all 9 marker kinds, both terminal job statuses.
- **Byte-identity**: after all reads, compare every file byte-for-byte to the source fixture (the golden test's read-only law).
- **Version matrix**: unstamped chat reads; stamped v2 reads; v99 refused and unmodified; graph with no `format.json` reads without writing it; `format.json` v99 throws on all graph-family reads; render-settings write creates the sidecar.
- **Corruption matrix**: truncated chat JSON → `null`; one corrupt JSONL line → skipped, valid lines kept; corrupt `sources.json` → `{}`; corrupt settings → defaults; corrupt auth file → `{}` on read but write refuses; corrupt plugin record → hard error.
- **Atomic-write harness**: kill/restart simulation leaving `<file>.tmp-*`; assert listings ignore temps, `removeLeftoverTemps` cleans them, and a pre-existing valid file is never torn.
- **Serialization fingerprint**: write a known record with unusual key order/unknown keys/floats and assert exact bytes (tabs, trailing-newline policy, `undefined` fields omitted, not `null`).
- **Single-writer concurrency**: two threads hammering `appendTurnUsage`/`saveMessages` on one chat; assert no lost entries (idempotency by turn id).
- **Auth**: mode 0600 on every secret file; corrupt auth file not overwritten; env-wins shadow status; `LH_IGNORE_ENV_KEYS=1` hides env keys; external CLI env excludes injected keys.
- **Paths**: `LH_DATA_DIR`/`LH_AUTH_FILE` relocation; read-only prompt assets stay at root; subscription files follow the auth directory, not the data directory.
- **Plugin safety**: symlink escape rejected; corrupt task record not silently skipped; boot recovery flips `queued/running` → `interrupted`.

## Review log (gpt-6-luna)

- Correction — graph ledger write encoding: “one line” → compact JSON.stringify rows with LF, including full rewrites' final-LF-only-when-nonempty rule (`learnharness/src/store/graph.ts:54-58, 228-231`).
- Correction — settings custom-provider default: “baseUrl empty, others empty” → no factory section; absent/invalid means unconfigured (`learnharness/src/core/settings.ts:560-611, 737-769`).
- Correction — serialization table: replaced blanket newline/indent assumptions with per-family encoding; plugin task records have tab indentation and no final LF, subscription files are compact with LF, plugin install state is compact without LF, and background captures use two spaces plus LF (`learnharness/src/store/plugin-task-records.ts:98-107`, `electron/subscription-store.cjs:52`, `src/server/plugin-host.ts:142`, `src/agent/background-capture.ts:83`).
- Correction — serde order and byte fidelity: `preserve_order` alone cannot reproduce JS integer-index key ordering, numeric behavior, or undefined omission; rewrites need explicit JSON.stringify parity tests. Chat/message unknown data is semantic JSON preservation, not byte-identical reserialization (`src/store/chats.ts:55-61`; checklist sources listed above).
- Correction — concurrency statement: TS does not provide locks; writers race and last rename wins. Rust synchronization is a port safeguard, not a behavior guarantee (`src/store/atomic-write.ts:14-17`).
- Correction — desktop subscription paths: all three credential files are directly under Electron `userData`; removed the unresolved location marker (`electron/main.cjs:721-729`, `tests/chatgpt-file-store.test.ts:123`).
- Addition — expanded settings default/validation notes for model slots and role overrides, custom provider data, appearance, graph/compaction floors, theme, dictation, and Claude Code (`src/core/settings.ts:43-115, 219-285, 354-553, 588-611, 658-928`; `src/server/settings-body.ts:88-538`).
- Addition — compact Rust serde checklist covers family-specific unknown-field retention, absent versus null, number semantics, pretty/compact output, newline, and version rules (`src/store/*`, `src/core/settings.ts:930-979`).
- Resolved *(verify)* — desktop credential file location; verified from Electron bootstrap and its test (`electron/main.cjs:721-729`, `tests/chatgpt-file-store.test.ts:123`).
- Still *(verify)* — exact full Pi `Message` union cannot be checked because `node_modules` is absent; `native-messages.ts` confirms the app's use of `@earendil-works/pi-ai` types, but not the package's complete 1.7.0 declarations (`src/core/native-messages.ts:103-113`).
