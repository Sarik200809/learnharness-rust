# 05. Plugins and themes

Draft by the section 05 drafter. Source is the TypeScript reference repo (read-only). Every
item below was read in code or in the repo's own contract docs unless marked *(verify)*.
Line counts are from `wc -l` on the listed files, not from the docs.

## 1. Scope

**In scope**

- The trusted local plugin host, API v1: discovery, manifests, enable/disable, lifecycle,
  storage, HTTP routes, and every context API a plugin can call (frontend and backend).
- The four Core plugins that ship with the app: Flashcards, Coding Questions, Drawing Pad,
  Rich Code Blocks.
- The Community catalog and install path, only as far as they affect the port.
- Themes: presets, the theme file format, every color token, overrides, storage, routes.

**Out of scope (owned elsewhere)**

- Agent core, Pi, tool loop, providers: 02-agent-and-tools.md. This section only says where
  plugins touch Pi.
- Turn lifecycle, streams, jobs, side chats, full HTTP inventory: 03.
- Learning files (graph, chats, settings record) and their formats: 01. Plugins read these
  through `ctx.learning` (read-only). Their on-disk rules are in 01.
- Knowledge-graph extraction and the graph view: 04.
- The host UI widgets (pickers, composer, tree, dialogs, surfaces, Markdown renderer)
  as screens: 06. This section lists them only as plugin-facing API.
- Test inventory and parity strategy: 08. This section lists plugin and theme tests only.

**Owner decisions already fixed for this section**

- Four Core plugins must ship in the Rust app. Dropping any of them is a regression.
- Community plugins and community themes can come later. Say what that costs (section 3).

---

## 2. Current behavior inventory

### 2.1 Packages, locations and lifecycle

| Thing | Rule | Source |
|---|---|---|
| Plugin ID | `^[a-z0-9]+(-[a-z0-9]+)*$`. Must equal the folder name. | `src/core/plugins.ts` `PLUGIN_ID_PATTERN`; `parsePluginManifest` (line ~381) |
| Manifest | `apiVersion: 1` (exactly), `id`, `name`, `version` (`x.y.z`), `minAppVersion` (`x.y.z`, must be <= app version). Optional `description`, `author`, `main` (`.js`), `backend` (`.cjs`), `styles` (`.css`). Entries are root-level file names only. | same |
| Required entry | At least one of `main` or `backend`. `styles` needs `main`. | same |
| Core code | App `core-plugins/<id>/` (flat built files, read-only). Loaded directly, no copy. | `src/server/plugins.ts` (`core.directory`); `docs/plugin-architecture.md` |
| Core data | `<learning data>/core-plugin-data/<id>/` | `src/server/plugins.ts` (`core.dataDirectory`) |
| Community code | `<learning data>/plugins/<id>/dist/` (manifest, `main.js`, `backend.cjs`, `styles.css`, `assets/`) | `plugin-host.ts` `snapshot()` line ~167 |
| Community data | `<learning data>/plugins/<id>/data/`. Never served, never distributed. | `src/store/plugin-data-paths.ts` |
| Reserved data names | `data/agents/`, `data/tasks/`, `data/usage.jsonl` belong to the host. | `docs/plugin-authoring.md` |
| Enable state | `<learning data>/plugins-state.json`, `{ version: 1, enabled: {id: bool}, communityEnabled: bool, catalog: {id: {repository, revision, tree}} }`. Unknown/unsafe file = refuse. | `plugin-host.ts` `readState` (line ~112) |
| Default state | New Core and Community plugins start **disabled**. Existing explicit choices survive updates. | `docs/plugin-architecture.md` |
| Community gate | Community code runs only if `communityEnabled` is true ("Restricted mode" off). Turning it on or off notifies every window. | `plugin-host.ts` `live()`; `plugin-transport.ts` |
| Core ID reservation | The four Core IDs are reserved even if the package is missing or broken. A Community folder with the same ID is skipped and reported; no file is changed. | `docs/plugin-architecture.md` |
| Discovery | `POST /api/plugins` with `{action:"refresh"}` rescans. Refresh finds new folders, not new JS. | `plugin-transport.ts` |
| Restart rule | Changed code of an already loaded plugin needs a restart. A changed build cannot be enabled until restart (`restartRequired`). | `plugin-host.ts` (`restart`, `restartRequired`) |
| Activation scope | Backend: once per enabled plugin per server process. Frontend: once per enabled plugin per window. | `docs/plugin-authoring.md`, `plugin-architecture.md` |
| Teardown | Returned cleanup and `ctx.cleanup(fn)` run on disable. Frontend `signal` aborts on disable and window end. Late-registered cleanup still runs. Async cleanup is awaited before re-enable. | `docs/plugin-authoring.md`; `plugin-host.ts` `retirement` |
| Module cache | Node `require` and browser module cache last until restart. Top-level side effects are not lifecycle-owned. | `scripts/plugin-loader.cjs`; `docs/plugin-architecture.md` |
| Failure | Activation throw/reject marks the plugin `error` with a message. Other plugins are unaffected. | `plugin-host.ts` |
| Asset safety | Symlinks, non-files and `dist/data` are refused. Build cleanup removes only `dist/`. | `plugin-host.ts` `snapshot()`; `docs/plugin-authoring.md` |
| Trust model | Trusted local code. **Not** a sandbox, not a per-plugin process, no forced termination. Electron isolation still applies to the page. | `docs/plugin-architecture.md` |

### 2.2 HTTP routes (plugins and themes)

All routes are Next.js route handlers with `dynamic = "force-dynamic"`. The plugin and plugin
catalog route files also declare `runtime = "nodejs"`; the two theme route files declare only
`dynamic` (Node is the default runtime) (`app/api/themes/route.ts`, `app/api/themes/[id]/route.ts`).
JSON errors are `{error: string}`. Plugin transport responses use `Cache-Control: no-store`;
asset responses also set `X-Content-Type-Options: nosniff` (`src/server/plugin-transport.ts`).
Plugin errors: host errors keep their status (400, 404, 409, 413, 500, 503); other exceptions
are 500 with the message "Plugin request failed".

| Method + path | Body / behavior | Source |
|---|---|---|
| `GET /api/plugins` | `{plugins: PluginInfo[], directory, conflicts, communityEnabled?, communityModeError?, catalogUninstallableIds}` | `app/api/plugins/route.ts`; `plugin-transport.ts` |
| `POST /api/plugins` | Body `{action:"refresh"}`. Anything else is 400. Returns the list. | same |
| `PUT /api/plugins` | Body `{enabled: bool}`. Toggles Community mode (Restricted off/on). 503 if unavailable. | same |
| `PUT /api/plugins/[id]` | Body `{enabled: bool}`. Enable/disable one package. 409 if Community is off, or the previous activation is still stopping, or a restart is required. | `app/api/plugins/[id]/route.ts` |
| `POST /api/plugins/[id]/call` | Body `{operation: nonblank string, input?}`. Returns `{result}` (`undefined` becomes `null`). 400 bad body; 404 unknown operation; 409 disabled/unavailable. Operation IDs match `^[a-zA-Z0-9][a-zA-Z0-9._-]*$`. | `app/api/plugins/[id]/call/route.ts`; `plugin-host.ts` (`operationId`) |
| `POST /api/plugins/[id]/documents/markdown` | Multipart, exactly one field named `file`. Returns `{name, markdown, notices}`. GET/HEAD/PUT/PATCH/DELETE return 405; OPTIONS returns 204 with `Allow: OPTIONS, POST`. An unsafe origin gets 403 before any params/body/host work, including on the unsupported methods. | `app/api/plugins/[id]/documents/markdown/route.ts`; `src/server/plugin-documents.ts`; `plugin-transport.ts` (`createPluginDocumentRoute`) |
| `GET /api/plugins/[id]/assets/[...file]` | Serves only the manifest `main` file, the manifest `styles` file, and files under `assets/`. Never `backend`, never `data/`. 409 if not active; 404 otherwise. Content types from a fixed map (js, css, json, svg, png, jpg, gif, webp, woff, woff2, ico, txt; else octet-stream). `X-Content-Type-Options: nosniff`. | `app/api/plugins/[id]/assets/[...file]/route.ts`; `plugin-host.ts` `asset()` |
| `GET /api/plugin-catalog` | Browse list (community catalog). | `app/api/plugin-catalog/route.ts` |
| `GET /api/plugin-catalog/[id]` | Pinned README (128 KiB UTF-8 cap). | `app/api/plugin-catalog/[id]/route.ts` |
| `POST /api/plugin-catalog/[id]` | Install a catalog release. Body `{sha256, action}` where `action` is `"Install"` or `"Update"`; 400 on a bad body, 409 if Restricted mode is on or the release/feed changed. Leaves the plugin disabled; returns `{restartRequired}`. | `app/api/plugin-catalog/[id]/route.ts`; `src/server/community-plugin-catalog.ts` |
| `DELETE /api/plugin-catalog/[id]` | Uninstall a disabled, unchanged catalog build. Body `{revision, repository}`: `revision` is 64-hex SHA-256, `repository` matches `^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$`. Keeps data. 409 if enabled, still retiring, or state changed. | same |
| `GET /api/plugin-catalog/[id]/image` | Lazy README image. Query `path`, `repository`, `commit`, `readmePath` must match the pinned README or 409; 1 MiB cap, 4096 px per axis, 8 M px, at most 12 referenced image paths. | `app/api/plugin-catalog/[id]/image/route.ts`; `docs/plugin-architecture.md` |
| `GET /api/themes` | `{themes: [...BUILTIN_THEMES, ...customs sorted by id]}` | `app/api/themes/route.ts` |
| `POST /api/themes` | Body = theme file. Invalid: 400 naming the first bad field, nothing written. Valid: 201 `{theme}` with a new slug id (collisions get `-2`, `-3`...). | same |
| `DELETE /api/themes/[id]` | Presets: 400. Unknown: 404. Deleting the active custom theme switches the record to `default` and keeps every color override. | `app/api/themes/[id]/route.ts` |

Community catalog feed: `https://learnharness.ai/community-plugins.json`, `schemaVersion: 1`,
at most 256 listings (`src/core/community-catalog.ts`). Install verifies a pinned GitHub ZIP by
SHA-256 and the package identity.

### 2.3 Plugin API v1: frontend context (`PluginFrontendContext`)

Source of truth: `src/core/plugins.ts` (lines ~281-372), `src/core/plugin-ui.ts`,
`src/core/plugin-view-context.ts`. Plugin code receives this object in `activate(ctx)`
and imports types only from the SDK (`learnharness-plugin-api`), never runtime host modules.

| Member | Kind | Behavior (short) |
|---|---|---|
| `manifest` | readonly | The parsed manifest. |
| `signal` | readonly `AbortSignal` | Ends when this window's activation ends. |
| `cleanup(fn)` | registration | Runs on disable. Late registrations still run. |
| `registerView({id, name, mount(container, signal)})` | UI | Body-only view. Host owns title, top bar, placed actions, settings gear. IDs: 1–128 chars, `[A-Za-z0-9._-]`, start with letter or digit. Returns unregister. |
| `registerAction({id, name, icon?, shortcut?, disabled?, run(ctx)})` | UI | Invokable action. `icon` is trusted SVG. `disabled` may be a predicate. Host handles busy/repeat/error. Returns unregister. |
| `placeAction({id, actionId, location, sessions?, views?})` | UI | `location`: `sidebar`, `graph`, or `top-bar`. `top-bar` needs `sessions` (`teaching`, `practice`) and/or `views` (this plugin's view IDs). Returns unregister for this placement. |
| `refreshActions()` | UI | Re-reads dynamic `disabled`. Does not change shortcut metadata. |
| `registerSubmissionInterceptor({id, priority?, hasPendingInput?, intercept})` | Input | Transforms learner input or attaches native images before send. Returns unregister. |
| `refreshSubmissions()` | Input | Re-reads `hasPendingInput`. |
| `registerSettings(mount \| schema)` | UI | One settings registration per activation. Either a lazy mount (returns unregister) or controlled rows (returns a widget handle). The host does not load or save settings. |
| `ui` (15 methods) | UI | See table 2.3a. |
| `registerCodeBlock({language, mount(container, block)})` | Renderer | Fence renderer. Props: `language`, `source`, `meta`, `incomplete`, `signal`. Failure falls back to readable source. |
| `registerToolRenderer({toolName, backgroundPresentation?, mount(container, tool)})` | Renderer | Native tool-result presentation. `backgroundPresentation`: `collapsed` (default), `card`, `plain`. Does not register a tool. |
| `registerQuestionRenderer({id, supportedContractVersions, mountQuestion?, mountAnswerEditor, mountAnswered?})` | Renderer | Owner-scoped slots inside the host question card. Contract versions must match. |
| `registerProblemRenderer({id, supportedContractVersions, mountSubmissionEditor, mountSubmitted?})` | Renderer | Practice problem slots. |
| `call(operation, input?)` | Bridge | JSON call to this plugin's backend `handle` operation. Not arbitrary HTTP. |
| `documents.toMarkdown(file, {signal?})` | Service | Browser `File` to Markdown (PDF or strict UTF-8). No save, no model call. Limits in 2.3c. |
| `onNotification(listener)` | Event | This plugin's live backend `ctx.events.emit` messages. Not durable. |
| `onAppEvent(listener)` | Event | Live app events (not plugin messages). Hints only. |
| `onResync(listener)` | Event | Fired after the window reconnects. Re-read state. |
| `app.pathname()` | Nav | Current pathname (live read). |
| `app.openSession(id)` | Nav | Open a native session. Does not create or run it. |
| `app.openHome()` | Nav | Home page. |
| `app.openView(id)` | Nav | This plugin's views only. |
| `app.openSettings()` | Nav | This plugin's Settings page. |

**Table 2.3a. `ctx.ui` methods (15).** All take a container (or anchor), props, and
`{signal}`, and return a handle with `update(partial)` and idempotent `dispose()`.

| Method | Purpose | Notes |
|---|---|---|
| `mountModelPicker` | Host model catalog picker. | `value: {provider, id}`. Does not change core defaults. |
| `mountThinkingPicker` | Thinking-level picker. | |
| `mountKnowledgePicker` | Native graph source picker (bubble / Chains picker). | Host owns origin, focus, lifetime. |
| `mountComposer` | Text composer with send/stop. | No attachments, no model dispatch. |
| `mountDictation` | Native dictation. Handle adds `toggle`, `finish`, `cancel`. | One recording owner per window. |
| `mountStandardComposer` | Composer + model + thinking + dictation preset. | Finishes dictation before send. |
| `mountButton` | Native-style button. | `variant: "custom"` plus `colors` slots. Invalid updates reject atomically. |
| `mountBadge` | Plain text status badge. | Not a grade. |
| `mountSettingsRows` | Controlled settings fields. | Row types: toggle, text, dropdown, number, slider. |
| `mountWorkerResult` | Terminal worker-result card. | Renders only; does not start tasks. |
| `mountMarkdown` | Host Markdown (math, code, Mermaid, tables). | Built-in fences only; plugin fence renderers do not run. |
| `mountTree` | Controlled hierarchy (rows, selection, disclosure, columns). | Shares presentation with Chains. Plugin owns state. |
| `openMenu` | Anchored menu. | Same owner plus same anchor toggles closed. |
| `openDialog` | Modal with accessible title. | Host owns close, Escape, focus. |
| `openSurface` | Overlay covering the page body (not top bar, not sidebar). | Targetless or explicit native `surfaceTarget`. Dimmed or opaque. |

**Session view context** (`context.view` in a top-bar or keyboard action on a session page):
`sessionId`, `kind` (`teaching`|`practice`), `title`, `messages` (full browser-native history),
`transcript` (host projection), `status` (`ready|submitted|streaming|error`), `reconciliation`,
`busy`, `compacting`, `phase`, `contextTokens`, `queuedSteers`, `composer.text`, and
`input` (host-selected native or custom input, including unsent drafts). It is a frozen,
detached snapshot. Reads never reveal, save, flush dictation, or submit.
Source: `src/core/plugin-view-context.ts`; `docs/plugin-view-context.md`.

**Action contexts.** `top-bar`/`session` gets `sessionId`, `kind`, `surfaceTarget`, `view`.
`top-bar`/`plugin-view` gets `pluginId`, `viewId`. `sidebar` and `graph` get none.
`keyboard` gets those same fields, and also runs on app pages with `{surface: "app", pathname}`
(a flat `pathname` field, not an `app` object). Source: `src/core/plugins.ts`
(`PluginPageActionContext`, `PluginActionContext`).

**Shortcuts.** `shortcut: {scope: "app" | {sessions?, views?}, defaultBinding?}`. A binding is
`^(?:(mod)\+)?(?:(alt)\+)?(?:(shift)\+)?(.+)$`: with no `mod`/`alt`, the key must be F1–F24;
with `mod` or `alt`, it may also be a single lowercase printable ASCII character or one of
`arrowup`, `arrowdown`, `arrowleft`, `arrowright`, `backspace`, `delete`, `home`, `end`,
`pageup`, `pagedown`, `insert`, `space` (examples: `mod+shift+d`, `mod+z`, `f8`). Escape, Tab
and Enter are always refused; `ctrl`/`meta` are not part of the grammar; no sequences or bare
non-function keys. Overrides are stored in **browser `localStorage`**, key `lh:keymap`, under
`plugin:<pluginId>:<actionId>` — not in the learning-data settings record. Overlapping plugin
defaults stay inactive; core bindings win (`status: "conflict"`). Source:
`src/core/plugin-shortcuts.ts` (`isPluginShortcutBinding`, `resolvePluginShortcuts`,
`pluginShortcutId`), `docs/keyboard.md:34`.

### 2.4 Plugin API v1: backend context (`PluginBackendContext`)

Source: `src/core/plugins.ts` (lines ~141-196), `src/core/plugin-agents.ts`,
`src/core/plugin-workers.ts`, `src/core/plugin-questions.ts`, `src/core/plugin-problems.ts`,
`src/server/plugin-learning.ts`, `src/server/plugin-inference.ts`,
`src/server/plugin-background-tools.ts`.

| Member | Kind | Behavior (short) |
|---|---|---|
| `manifest` | readonly | |
| `directory` | readonly | Code dir: app `core-plugins/<id>` or community `plugins/<id>/dist`. |
| `dataDirectory` | readonly | Writable: `core-plugin-data/<id>` or `plugins/<id>/data`. |
| `signal` | readonly | Ends at backend deactivation. Recheck after every `await`. |
| `cleanup(fn)` | registration | Runs on deactivation. |
| `learning` | read-only service | `directory`, `listSessions()`, `getSession(id)` (null if absent, throws on bad ID), `graph()`, `readGraphFile(name)` for `nodes.jsonl`, `chains.jsonl`, `sessions.jsonl`, `coverage.jsonl`, `sources.json`, `positions.json`, `render-settings.json`, `format.json`. Not transactional across files. |
| `inference` | model service | `catalog()` (last-known, no refresh), `stream(req)` and `complete(req)`. `req` = `{model, context, purpose: "user"\|"background", options?, signal?}`. Host owns credentials, consent, quota. Usage appended to `data/usage.jsonl`. |
| `agents` | service | Persistent conversations: `register`, `create`, `list`, `get`, `send`, `answer`, `run`, `abort`, `subscribe`, `dispose`. Definitions are re-registered on activation (handlers are not serialized). Storage `data/agents/`. Input tools (`kind: "input"`) pause for an answer. |
| `workers` | service | Result tasks: `register`, `start`, `list`, `get`, `subscribe`, `wait`, `cancel`, `dispose`. Accepted input is saved first. First valid JSON result wins (falsy too). Storage `data/tasks/`. States: queued, running, succeeded, failed, cancelled, interrupted. |
| `createBackgroundTool(context, def)` | tool factory | Native tool that acknowledges at once, then delivers the worker's result later through the host's job/steer path. `prepare` and `format` must be side-effect-free. |
| `registerInstructions({agents, text})` | contribution | Appends text to the system prompt for `prober`, `teacher`, and/or `practice`. Returns unregister (future turns only). |
| `registerTools({agents, create(context)})` | contribution | Fresh native Pi tools per turn, for matching agents. Tool names: `^[A-Za-z_][A-Za-z0-9_-]{0,63}$`; core names reserved. A factory or name error drops this package's contribution for the turn and warns. |
| `registerQuestionType(def)` | contribution | Teaching question type. See 2.4a. Returns unregister. |
| `registerProblemType(def)` | contribution | Practice problem type. See 2.4a. Returns unregister. |
| `handle(name, fn)` | bridge | Named JSON operation reachable from the frontend `call`. Returns unregister. Not an HTTP route. |
| `events.on(listener)` | event | Supported app events (`turn-settled` follows persistence, not extraction). |
| `events.emit(topic, data?)` | event | Delivers live JSON to this plugin's frontend `onNotification`. Not durable. |

**2.4a. Question and problem type definitions**

| Field | Question (`registerQuestionType`) | Problem (`registerProblemType`) |
|---|---|---|
| `id` | `[A-Za-z0-9_-]{1,128}`. Same ID space as problems: `code` is used by both Core plugins (separate registries). | same |
| `label` | Nonblank | Nonblank |
| `contractVersion` | Positive safe integer | same |
| `incompatibleContractVersions?` | number[] | number[] |
| `showThinking` | Required boolean | n/a |
| Schemas | `questionSchema`, `answerSchema` (TypeBox) | `problemSchema`, `submissionSchema` |
| Native tool(s) | `probe?` and/or `teach?` with `{toolName, description}`. Probe goes to the prober, teach to the teacher. Params `{question, payload}` (probe) or `{type, nodeId, question, payload}` (teach). | `tool: {toolName, description}`, used for practice only |
| Sync refinements | `validateQuestion`, `validateAnswer` (no side effects) | `validateProblem`, `validateSubmission` |
| Processing | `gradeAnswer(ctx) -> JsonValue` or `{error}`. Runs after validation, before save. | `processSubmission(ctx) -> JsonValue` or `{error}`. Runs after validation, before save. Observations only; the model's `conclude` assesses. |

**2.4b. Other backend limits**

| Item | Value | Source |
|---|---|---|
| Worker admission pool | Process-wide FIFO for background model streams. Default concurrency `agent.workerRequestConcurrency` = **8**. Positive safe integers only. Live update. | `docs/plugin-architecture.md`; `src/agent/plugin-workers.ts` |
| Worker `start` | `{requestId, input, prompt, model, purpose, maxTurns?, options?, timeoutMs?}`. `requestId` reuse returns the same task; conflicting reuse throws. `timeoutMs` is wall-clock from acceptance. `maxTurns` (positive, optional) counts correction turns. | `src/core/plugin-workers.ts` |
| Worker result tool | Host-provided `submit_result({result})`, validated against `resultSchema` and `validateResult`, with correction feedback. | same |
| Agent notify | `agents-changed` and worker change notices coalesced into a **100 ms** flush. | `src/agent/plugin-agents.ts`; `src/agent/plugin-workers.ts` |
| Document conversion (frontend) | One global conversion at a time. A second call gets 409 "busy", not a queue. Caps: **25 MiB** file, **26 MiB** multipart body, **1,000** PDF pages, **2 MiB** output Markdown. No OCR. Refuses rather than truncates. | `src/server/plugin-documents.ts` |
| Plugin model calls | Only the host's configured catalog and consent. No API-key fallback. | `docs/plugin-authoring.md` |
| Session-extension images | PNG, JPEG, WebP, GIF only (byte-sniffed). Default bounding box **2000×2000**, **4.5 MiB** processed base64 per image. | `docs/plugin-session-extension-contract.md` §7 |

### 2.5 Plugin API v1: content of the other contracts

These contracts carry exact rules that a port must match. Summaries only; the source docs
are the references.

- **Teaching questions** (`docs/plugin-question-contract.md`): host owns identity, reveal,
  validation, acceptance, saves, and teacher continuation. Saved question contracts pin the
  schema version. Historical records keep their original contract. Grading results are stored,
  not inferred as correctness. Protocol 2 is required for graded questions; an older host can
  cancel an unreadable protocol-2 question.
- **Practice problems** (`docs/plugin-problem-contract.md`): statement, then plugin editor,
  then "Your thinking" dock. Submit runs validate, then optional process, then save, then
  continue. One active-problem gate shared with native poses.
- **Submissions** (`docs/plugin-session-extension-contract.md`): interceptors run in order
  (`priority`), once per attempt, captured before awaits. Drafts survive failure. Clear
  plugin material only on an acknowledged `onAccepted`, never on retry.
- **Surfaces**: `openSurface` covers the page body, including inputs, not top bar or sidebar.
  Covered content stays mounted. Dialogs and Settings stay in front. Focus goes to
  `data-plugin-initial-focus` if present. Escape has one owner (see `docs/dialog-overlay-contract.md`).
- **Tree** (`docs/plugin-tree-contract.md`): guide positions 19 px (no selection) or 37 px
  (with selection), 36 px per depth. Labels 12.5 px, weight 500. Metadata 11 px, weight 400.
  Row keys must be globally unique. Caller owns scroll and width.
- **Native loadouts**: instructions, tools, question and problem types are admitted once per
  turn as one package-atomic snapshot. Sorted by plugin ID. Collisions never overwrite. A bad
  package adds nothing for that turn and gets a visible warning. Captured tool executions are
  revocable.

### 2.6 Core plugins

The four Core IDs are in `core-plugins.json`: `["flashcards", "coding-questions", "drawing-pad",
"rich-code-blocks"]`. `ui-showcase` is a developer example, not a Core plugin.

**Size and runtime split.** Counts are source lines in `plugins/<id>/src/` (excludes tests,
lockfiles, READMEs, license files). Split is counted by hand from `wc -l`.

| Core plugin | Total src lines | Node backend (CJS/TS) | Shared (both sides) | Browser frontend | Test files | Runtime type |
|---|---|---|---|---|---|---|
| Flashcards | 2,283 | 1,162 (`backend.cjs` 570, `scheduler.cjs` 217, `generation-prompts.cjs` 144, `file-generation.cjs` 109, `store.cjs` 87, `statistics.cjs` 35) | 0 | 1,121 (`main.js` 430, `review.js` 253, `library-tree.js` 211, `dashboard.js` 103, `styles.css` 102, `practice-queue.js` 22) | 12 | Both (JS frontend and CJS backend). No runtime npm deps. |
| Coding Questions | 920 | 241 (`runner.ts` 201, `backend.ts` 40) | 131 (`contract.ts` 101, `test-result.ts` 30) | 548 (`editor.ts` 179, `result-view.ts` 67, `main.ts` 64, `styles.css` 111, `disclosure.ts` 53, `diagnostics.ts` 39, `question-view.ts` 24, `solution-view.ts` 11) | 8 | Both. Frontend bundles CodeMirror 6 (`@codemirror/*`, language-data). |
| Drawing Pad | 1,547 | 53 (`backend.ts`) | 95 (`settings.ts` 48, `poses.ts` 47) | 1,399 (`sheet.ts` 330, `main.ts` 251, `strokes.ts` 169, `state.ts` 161, `capture.ts` 129, `fonts.ts` 137, rest) | 16 | Both. Frontend uses `html-to-image` 1.11.13 for export. |
| Rich Code Blocks | 891 | 54 (`backend.ts`) | 69 (`contract.ts`) | 768 (`svg.ts` 192, `render.ts` 129, `tex-source.ts` 99, `tex-runner.ts` 96, `appearance.ts` 61, `main.ts` 64, `tex-diagnostics.ts` 38, `tex-worker.ts` 32, `styles.css` 32, `vendor.d.ts` 25) | 8 | Mostly browser. Backend stores settings and instructions only. |

Total Core source: **5,641** lines (excluding tests).

#### 2.6.1 Flashcards (`plugins/flashcards`)

**What the learner gets.** A sidebar "Flashcards" view (icon in the sidebar) with a
Deck → Proposition → Cue tree. Cards come from three sources:
(1) generation from selected graph propositions, using the cheap model slot (or an override);
(2) generation from an uploaded PDF or UTF-8 text file (converted by the host converter);
(3) hand-written cards ("Create card", "Add cue"). Review uses FSRS-6 with deck-based daily
new-card allowance. Practice mode has no ratings and no schedule change. A dashboard shows
due counts, the next seven study days, and fourteen days of review activity. Manual cards
need no model.

**Plugin API used.**
- Frontend: `registerView`, `registerAction`, `placeAction` (sidebar), `registerSettings`
  (controlled rows), `ui.mountKnowledgePicker`, `mountModelPicker`, `mountThinkingPicker`,
  `mountTree`, `mountMarkdown`, `mountButton`, `mountSettingsRows`, `openMenu`, `openDialog`,
  `openSurface` (review and practice on the page body), `documents.toMarkdown`, `call` (13
  call sites), `onNotification`, `onAppEvent`, `onResync`, `app.openView`, `events`, `cleanup`.
- Backend: `handle` (23 operations: `get-state`, `get-catalog`, `preflight`, `preflight-file`,
  `preflight-file-retry`, `start-generation`, `cancel-generation`, `resume-results`,
  `create-card`, `create-cue`, `save-cue`, `delete-cue`, `create-deck`, `save-deck`,
  `delete-deck`, `delete-content`, `set-memberships`, `reorder`, `save-settings`,
  `next-review`, `reveal-review`, `rate-review`, `open-file-deck`), `workers.register`
  (`generate-cues-v1`, `generate-file-facts-v1`), `workers.start`, `workers.wait`,
  `workers.subscribe`, `workers.get`, `workers.list`, `workers.cancel`, `learning.graph()`,
  `inference.catalog()`, `events.emit` (topics `changed` by default, `batch-changed` for
  generation progress), `dataDirectory`, `cleanup`. Source: `plugins/flashcards/src/backend.cjs`.

**Data and limits (must not regress).**
- Store: `dataDirectory/flashcards.json`, `version: 1`, `revision`, `settings`, `decks`,
  `propositions`, `reviews`, `batches`, and optional `fileSources`. Written atomically
  (`<file>.<uuid>.tmp`, mode 0600, rename). Format checks refuse unknown versions
  (`store.cjs:60`). Source text is saved as `data/sources/<uuid>.md`, outside the snapshot.
- **Saved strings that must survive the port.** Proposition IDs are `graph:<nodeId>` for graph
  cards and `file:<uuid>` / `manual:<uuid>` for uploaded and hand-written cards. `fileSources`
  entries are keyed by UUID and hold `{id, name, fingerprint, deckId, deckName, newLimit}`.
  `batches[].kind` is `graph` or `file`; chunk statuses are `applied`, `failed`, `cancelled`,
  `interrupted`; batch statuses include `running`, `cancelling`, `cancelled`, `completed`,
  `interrupted`, `partial`. Migration-only fields `creationReceipts` and
  `pendingSourceRemovals` are written when old records are upgraded. Source:
  `plugins/flashcards/src/backend.cjs`, `plugins/flashcards/src/store.cjs`.
- Defaults (`store.cjs:50`): `retention` 0.9 (UI 70–99 %), `learningSteps` [1, 10] minutes,
  `relearningSteps` [10], `dayStart` 4 (UI 0–23), `chunkBudget` 4000 (estimated tokens,
  min 1), `fuzz` false, `modelOverride` null. Steps must be increasing whole minutes below 1440.
  `save-settings` also accepts `modelOverride: {provider, id}` (or null) and `thinkingOverride`
  (one of `off`, `minimal`, `low`, `medium`, `high`, `xhigh`, `max`; null deletes the key).
  `fuzz` is a default in the saved file but is **not** accepted by `save-settings`.
- Deck `newLimit` 20 new cards per day (per deck). Due reviews are uncapped. A rating counts in
  every deck containing the cue, but only the admitting deck uses its allowance.
- Token estimate: source chunk = **JS string `.length` (UTF-16 code units)** ÷ 4, rounded up
  (`Math.ceil(`${node.name}\n${node.statement}`.length / 4)`, `backend.cjs:87`). Full request =
  UTF-8 bytes ÷ 3, rounded up, plus a 256-token overhead (`backend.cjs:17`). A Rust port using
  `.chars().count()` would differ for non-BMP text; use UTF-16 length for parity.
- Generation: chunked, durable worker tasks. Retries re-run only failed, cancelled, or
  interrupted chunks. Deletion waits for generation to finish or cancel.
- Duplicate file detection: same filename plus same converted content reopens the existing deck.
- Conversion limits: those of the host converter (25 MiB, 26 MiB body, 1,000 pages, 2 MiB Markdown).

#### 2.6.2 Coding Questions (`plugins/coding-questions`)

**What the learner gets.** Teaching questions (`coding_question` tool, teacher only) and
practice problems (`coding_problem` tool, practice only). Both use type ID `code`. The
learner writes code in a CodeMirror editor with syntax highlighting (any language known to
`@codemirror/language-data`). On submit, the host runs the teacher's tests locally. The
result is shown as "Tests passed", "Tests failed", or "Could not run tests". There is no
score. The model solution is shown only after submission. Practice allows repeated submits.

**Plugin API used.** Backend: `registerInstructions` (teacher and practice), `registerQuestionType`
(with `gradeAnswer`), `registerProblemType` (with `processSubmission`), `dataDirectory`.
Frontend: `registerQuestionRenderer`, `registerProblemRenderer` (with `mountAnswered`,
`mountSubmitted`, header and footer slots), `ui.mountBadge`, `ui.mountMarkdown`.

**Runtime rules (must not regress).**
- Local execution, no sandbox. Runs with the app's PATH and user permissions.
- For each submission, a fresh `data/test-runs/<questionId>/attempt-…/` directory is created,
  the learner code is written to `answer.txt` (UTF-8), and `tests.program` runs with
  `tests.args`. No shell is added implicitly. `tests.code` goes to stdin. The working
  directory is the run directory.
- Timeout **30 s** (`TIMEOUT_MS`), output cap **64 KiB per stream** (`OUTPUT_LIMIT`).
  Process groups are killed on POSIX; `taskkill` on Windows.
- Results: `{status: passed|failed|error, exitCode, stdout, stderr, stdoutTruncated, stderrTruncated, message?}`.
  Exit 0 = passed. Nonzero = failed. Missing program, launch error, timeout, or signal = error
  ("Could not run tests").
- Run directory deleted after each run. Empty question directories can remain.
- Editor line endings normalized to LF. Starter code optional (blank if absent).
- Question `modelSolution` required for new questions. Not executed, not tested.

#### 2.6.3 Drawing Pad (`plugins/drawing-pad`)

**What the learner gets.** A "Draw" top-bar button in teaching and practice sessions opens a
drawing sheet over the page body. The sheet shows the question as a fixed-width reference
(a rasterized copy of the question, its options, or the practice statement; only the
revealed, visible content). The learner draws with Pen, Eraser, Hand (pan), and Undo. Clear
hides ink but keeps the background. Drawings attach to the next learner submission as a
PNG. Practice sends an image only when the visible drawing differs from the last sent one.

**Plugin API used.** Backend: `handle` (4 operations: `get-settings`, `get-session-poses`,
`set-ink-color`, `set-image-scale`), `learning.getSession` (practice poses), `events.emit`
(topic `settings-changed`), `dataDirectory`. Frontend: `registerAction` (4: `draw`, `undo`,
`toggle-pen-eraser`, `hand`),
`placeAction` (top-bar, teaching and practice), `registerSubmissionInterceptor` (priority 0,
`hasPendingInput`), `refreshActions`, `refreshSubmissions`, `app.pathname`, `ui.openSurface`,
`ui.mountMarkdown`, `ui.mountButton`, `registerSettings`, `onNotification`, `onAppEvent`,
`onResync`, `call`.

**Defaults and limits (must not regress).**
- Shortcuts (teaching and practice pages only): Draw `Cmd/Ctrl+Shift+D`; Undo `Cmd/Ctrl+Z`;
  Toggle pen/eraser `Cmd/Ctrl+Shift+E`; Hand `Cmd/Ctrl+Shift+H`. Undo and tool switches need
  a ready, open pad with drawing focus. Native Cmd+H and Cmd+E are not overridden.
- Reference width `calc(42rem - 2px)`, which is 670 CSS px at a 16 px root. Anchored
  bottom-centre with a 24 px gap. Resize keeps that anchor.
- Export: crop to the union of reference and visible ink, plus **24 CSS px** padding
  (`exportBounds`, `geometry.ts`). Raster scale is `min(pixelRatio * imageScale / 100,
  2000 / bounds.width, 2000 / bounds.height)` with a **2000 × 2000 px** cap, preserving aspect
  ratio (`exportRaster`). `pixelRatio` is `min(devicePixelRatio, 2)` unless a frozen sheet
  supplies it (`capture.ts:62`). Untouched or fully erased sheets send no image. Scale of 0 is
  refused (scale must be >0 and <=100).
- Settings file `<core-plugin-data>/drawing-pad/settings.json`:
  `{revision, darkInkColor, lightInkColor, imageScale}`. Defaults: dark ink `#ffffff`, light ink
  `#000000`, image scale **50** (percent). Colors must be `#rrggbb` (case-insensitive, saved
  lowercase). Written atomically with mode 0600. `set-ink-color` accepts exactly one of the two
  color fields.
- Practice: the board and undo history persist across submissions. Only an accepted new
  problem pose resets the board. Failed poses, conclusions, and dismissals do not.
- Teaching: a successful acknowledgment clears only the captured unchanged revision.
- Sheets live only in window memory. Reload, restart, or disable loses unsent work.
- Backend `get-session-poses` is accepted only for session IDs matching `^[A-Za-z0-9_-]+$`.

#### 2.6.4 Rich Code Blocks (`plugins/rich-code-blocks`)

**What the learner gets.** Three opt-in fence families. Each is off by default:

| Setting key | Fence | Output |
|---|---|---|
| `chemicalStructures` | `smiles` | Static SVG of one molecule (SMILES Drawer 2.4.1). |
| `musicalNotation` | `abc` | Static SVG score (abcjs 6.7.2). No audio. |
| `technicalDiagrams` | `tikz` | Static SVG from TeX (isomorphic-tikzjax 0.1.1, TeX in WASM). Supports TikZ, CircuitikZ, tikz-cd, PGFPlots. |

Enabling a family registers its fence renderer and adds its instruction text (one paragraph for
SMILES and ABC, several for TikZ) to prober, teacher, and practice. Instructions apply to future
turns only.

**Plugin API used.** Backend: `registerInstructions` (per enabled family, agents `prober`,
`teacher`, `practice`), `handle` (`get-settings`, `set-family`), `events.emit` (topic
`settings-changed`), `dataDirectory`. Frontend: `registerCodeBlock` (one per enabled family),
`registerSettings` (controlled rows, one per family), `call`, `onNotification`, `onResync`,
`cleanup`.

**Limits (must not regress).**
- Source: SMILES **2 KiB**, ABC **16 KiB**, TikZ **32 KiB** (UTF-8). Generated SVG **2 MiB**.
- TeX: one lazy serial Worker per window. Deadline **10 s** including cold load. The Worker is
  terminated on timeout or cancel. Waiting queue **16** jobs. Diagnostics cap **2 KiB** UTF-8
  (`TEX_ERROR_BYTES = 2048`, `tex-diagnostics.ts`).
- Before compilation, `prepareTexSource` blanks literal `\documentclass` / `\documentstyle`
  declarations (keeping line breaks so TeX line numbers still match) and injects
  `\usepackage{amsmath}` just before `\begin{document}` (`tex-source.ts`). The saved fence source
  is unchanged; only the engine input is prepared. Cache key is `language + "\0" + source`, and
  cache byte accounting includes the key (`render.ts`).
- Cache: volatile LRU of **32** entries and **8 MiB**, including keys. No persistent cache.
- TeX WASM memory about 69 MiB fixed (not a total cap).
- SVG is rebuilt from a whitelist of elements and attributes. Scripts, event attributes, links,
  animation, external URLs, and CSS rules are dropped. Local `use` cycles are refused.
  Output expansion is capped at 2 MiB after `use` expansion.
- Transparent background. Neutral ink follows `--foreground`. Colored elements keep their color.
- TikZ wrapper `12 px` padding. TikZ labels at `1.21em` (about 19.4 px at 16 px). Wide TikZ scrolls
  horizontally.
- Settings file `<core-plugin-data>/rich-code-blocks/settings.json`: `version: 1`,
  `revision`, three booleans, all `false` by default. Malformed or newer files fail explicitly
  and are not rewritten. Old `inkColor` keys are ignored.
- All JS, TeX, and fonts are bundled. No CDN. No arbitrary URLs.

### 2.7 Themes

**2.7a Theme file format** (`src/core/themes.ts` `parseThemeFile`; `docs/themes.md`):

```json
{
  "name": "My Theme",
  "mode": "dark",
  "colors": {
    "background": "#1e1e2e", "surface": "#313244", "border": "#45475a",
    "text": "#cdd6f4", "textMuted": "#a6adc8", "accent": "#cba6f7",
    "bold": "#b4befe", "italic": "#f5c2e7", "code": "#fab387",
    "error": "#f38ba8", "success": "#a6e3a1", "warning": "#f9e2af"
  }
}
```

- `name`: nonblank after trim, must contain at least one letter or digit (for the slug).
- `mode`: exactly `"dark"` or `"light"`.
- `colors`: all 12 keys required. Each `#rgb` or `#rrggbb` (case-insensitive). Unknown keys
  are dropped. The first bad key is named in the error.
- Stored on disk as `<id>.json` (tab-indented) in `<learning data>/themes/`. Stored contents:
  `{name, mode, colors}`. The id is not stored. Invalid files are skipped, never thrown.
- Id: slug of the name (NFD, lowercase, non-alphanumerics to `-`, max 64 chars).
  Collisions get `-2`, `-3`... Preset IDs are reserved.
- Export writes the active theme with overrides applied. Import of that file reproduces the screen.

**2.7b The 12 theme colors (exact keys, grid order):**
`background`, `accent`, `surface`, `bold`, `border`, `italic`, `text`, `code`, `textMuted`,
`error`, `success`, `warning`.

**2.7c Overrides.** The Settings "Colors" block has one field per color. A filled field wins.
Empty means use the theme. Overrides survive theme switches. **Reset all** clears them.
Storage in `appearance`:

| Color | Where the override is stored |
|---|---|
| `background` | `appearance.background` (legacy key) |
| `bold` | `appearance.mdRendering.boldColor` (legacy key) |
| `italic` | `appearance.mdRendering.italicColor` (legacy key) |
| `surface`, `border`, `text`, `textMuted`, `accent`, `code`, `error`, `success`, `warning` | `appearance.colors.<key>` |

Only `#rgb` and `#rrggbb` values are applied. Other values are ignored.

**2.7d CSS tokens.** `themeVars()` (`src/core/themes.ts`) maps the 12 colors to 26 CSS custom
properties set on `<html style>`. `--accent` is derived: `surface` shifted by 14 per channel
(lighter on dark, darker on light), so hovers never use the accent color.

| CSS variable | Source |
|---|---|
| `--background` | `background` |
| `--foreground` | `text` |
| `--card` | `surface` |
| `--card-foreground` | `text` |
| `--popover` | `surface` |
| `--popover-foreground` | `text` |
| `--primary` | `text` |
| `--primary-foreground` | `background` |
| `--secondary` | `surface` |
| `--secondary-foreground` | `text` |
| `--muted` | `surface` |
| `--muted-foreground` | `textMuted` |
| `--accent` | `surface` shifted ±14 (hover surface) |
| `--accent-foreground` | `text` |
| `--destructive` | `error` |
| `--border` | `border` |
| `--input` | `border` |
| `--ring` | `accent` |
| `--lh-accent` | `accent` (theme accent: rings, toggles, selected card) |
| `--lh-line-strong` | `text` |
| `--lh-ink-strong` | `bold` |
| `--lh-ink-italic` | `italic` |
| `--lh-ink-code` | `code` |
| `--lh-error` | `error` |
| `--lh-success` | `success` |
| `--lh-warning` | `warning` |

Also: `html.dark` or `html.light` class (set from the theme's mode), and `color-scheme` from
`app/globals.css`. Other tokens in `app/globals.css` are not theme-controlled: `--radius` (8px),
`--lh-prose-size` (16px), `--lh-prose-leading` (1.5), `--lh-heading-weight` (900), and the
`--pele-*` family, which points at the tokens above. Plugins read the same variables.

**2.7e Presets (11, grid order).** Default is the original dark palette. Its values are
duplicated in `app/globals.css`, and a test pins them equal.

| Name | id | Mode |
|---|---|---|
| Default | `default` | dark |
| Catppuccin Latte | `catppuccin-latte` | light |
| Catppuccin Frappé | `catppuccin-frappe` | dark |
| Catppuccin Macchiato | `catppuccin-macchiato` | dark |
| Catppuccin Mocha | `catppuccin-mocha` | dark |
| Rosé Pine | `rose-pine` | dark |
| Rosé Pine Dawn | `rose-pine-dawn` | light |
| Gruvbox Dark | `gruvbox-dark` | dark |
| Ivory | `ivory` | light |
| Pastel | `pastel` | light |
| NvChad Onedark | `nvchad-onedark` | dark |

The full 12-color values for each preset are in `BUILTIN_THEMES` in `src/core/themes.ts`
(lines 144–206). Do not copy them by hand; the port should generate them from one table.

**2.7f Active theme and first paint.** The record `appearance.theme` names a preset or a
custom id. A missing or deleted file falls back to `default`, and the next appearance save
repairs the record. First paint uses `readThemeBoot()` (`src/server/theme-boot.ts`): the
layout sets the classes and variables before any client code runs. Mermaid follows the
theme's mode. Native window background follows the effective background, and native control
symbols pick a contrasting ink.

**2.7g Theme tests.** See section 6.

### 2.8 Must-not-regress numbers (plugins and themes)

Quick reference. Each row points to its source above.

| Area | Number | Where |
|---|---|---|
| Plugin ID pattern | `^[a-z0-9]+(-[a-z0-9]+)*$` | 2.1 |
| Native tool names | `^[A-Za-z_][A-Za-z0-9_-]{0,63}$` | 2.4 |
| Question/problem type IDs | `[A-Za-z0-9_-]{1,128}` | 2.4a |
| Operation IDs | `^[a-zA-Z0-9][a-zA-Z0-9._-]*$` | 2.2 |
| View/action IDs | 1–128 chars | 2.3 |
| Worker concurrency default | 8 | 2.4b |
| Notify coalescing | 100 ms | 2.4b |
| Document conversion | 25 MiB file, 26 MiB body, 1,000 pages, 2 MiB Markdown, one at a time | 2.4b |
| Image admission | 2000×2000, 4.5 MiB base64, PNG/JPEG/WebP/GIF | 2.4b |
| Catalog feed | 256 listings max, schemaVersion 1 | 2.2 |
| Catalog ZIP | 16 MiB compressed, 48 MiB expanded, 16 MiB per file, 768 entries, 240-char names, 16 path parts | `src/server/community-plugin-zip.ts` |
| Catalog README | 128 KiB (`.md`), 256 KiB snapshot JSON | `docs/plugin-architecture.md` |
| Catalog image | 1 MiB, 4096 px per axis, 8 M px, 12 per README | `docs/plugin-architecture.md` |
| Coding tests | 30 s, 64 KiB per stream | 2.6.2 |
| Drawing export | 2000×2000 cap, 24 px pad, 50 % scale, 670 px reference | 2.6.3 |
| Rich source | 2 / 16 / 32 KiB; SVG 2 MiB; TeX 10 s; queue 16; cache 32 / 8 MiB | 2.6.4 |
| Flashcards | retention 0.9 (70–99), steps [1,10] / [10], day start 4, chunk 4000, 20 new/deck/day | 2.6.1 |
| Theme colors | 12 keys, `#rgb` or `#rrggbb` | 2.7a |
| Theme slug | 64 chars max | 2.7a |
| Theme `--accent` shift | ±14 per channel | 2.7d |

---

## 3. Rust design

### 3.1 What a port must replace

Read the core plugin inventory first. The four plugins mix three kinds of code:

| Kind | Examples | Lines (approx.) | Portable as |
|---|---|---|---|
| Pure logic and storage | Flashcards scheduler (FSRS), store, statistics, chunking; Drawing settings; Rich settings; Coding test runner | ~1,700 | Rust modules directly |
| Browser-only UI | Flashcards UI, Drawing sheet/strokes/capture, Coding editor view, Rich SVG render and sanitizer | ~2,500 | Rewritten in GPUI (or webview, see 3.2) |
| Browser or Node engines | CodeMirror (editor), SMILES Drawer, abcjs, TikZJax (TeX in WASM), `html-to-image` | not counted | Need a Rust or external replacement (see 4) |

About 1,700 lines are portable logic. About 2,500 lines of browser UI need GPUI rewrites,
whichever option is picked. The engine dependencies are the real cost.

### 3.2 Port options

**Option (a): Rewrite the four Core plugins natively in Rust against a new Rust plugin API.**

- Core plugins become Rust crates (for example `crates/plugin-flashcards`, `crates/plugin-coding`,
  `crates/plugin-drawing`, `crates/plugin-rich-blocks`) that implement one internal Rust trait.
- Trait sketch (illustrative, not final):

  ```rust
  pub trait CorePlugin {
      const ID: &'static str;                 // "flashcards", ... (reserved)
      fn manifest(&self) -> &PluginManifest;
      fn activate_backend(&self, ctx: BackendCtx) -> Result<Cleanup, PluginError>;
      fn activate_ui(&self, ctx: UiCtx) -> Result<Cleanup, PluginError>;
  }
  ```

- `BackendCtx` would expose the same registration points as API v1: `learning` (read), `inference`
  (through the Pi bridge), `workers`, `agents`, instructions, tools, question and problem
  types, handles (as typed Rust functions, not JSON), `events`.
- `UiCtx` exposes registrations: views, actions, placements, settings rows, code-block renderers,
  tool renderers, question and problem renderers, submission interceptors, and the host widgets
  (the same widgets that 06 defines for the native UI).
- Storage: keep the same JSON files and formats. Flashcards `flashcards.json` version 1,
  `sources/*.md`, Drawing and Rich `settings.json`, the host's `plugins-state.json`, and the
  `data/tasks/` and `data/agents/` records (host-owned). Existing data must load unchanged.
- JS plugins: none. Community packages stop working unless option (b) or a later WASM design is
  added.

Trade-offs:

| Pro | Con |
|---|---|
| One UI stack (GPUI) for core features. No webview. Matches goal 3. | Four rewrites, about 5.6k lines of TS to Rust. |
| Logic is type-checked and testable in Rust. Fast tests (goal 2). | Requires engine replacements for CodeMirror, SMILES, ABC, and TeX (section 4). |
| Core plugins use the same host widgets as the rest of the app (no bridge). | The API surface is an internal Rust trait, not a public API. Community plugins need a separate design. |
| No JS in the Core path, so no Node sidecar needed for Core features except Pi and TeX (if kept in JS). | Drawing reference rasterization needs a native renderer. Output is visually close, not pixel-identical. |

**Option (b): Keep the JS plugin API. Host plugin frontends in an embedded webview. Run plugin backends in the Node sidecar that already runs Pi.**

- Frontends: each plugin view, settings page, and surface runs in a webview. The concrete path is
  `gpui-webview` 0.12.0, a `wry` wrapper inside `gpui-kit` (REVIEW-BRIEF.md; `07-architecture.md`
  §4 for platform/airspace caveats). The host exposes the 15 `ui` methods and the other context
  members through a JS bridge.
- Backends: `activate(ctx)` runs in the Node sidecar. `ctx.learning`, `ctx.inference`, `ctx.agents`, and `ctx.workers` become RPC calls to Rust (learning data) and to Pi (inference, agents, workers) in the same sidecar.
- The frontend `ui` widgets must exist in the webview. Two ways: (i) rebuild them in JS (a second UI kit, React or other), or (ii) render them in GPUI and proxy events over the bridge. Option (i) keeps a web UI stack alive. Option (ii) makes every widget a bridged native component and is hard to make exact.
- Surfaces, dialogs, and menus must stack across two render systems (GPUI and webview). The interaction rules in `docs/dialog-overlay-contract.md` (one Escape owner, focus restore, inert covered content) must hold across that boundary. This is the hardest part of (b).

Trade-offs:

| Pro | Con |
|---|---|
| Existing Core plugin JS runs with little change. Lowest risk for parity of the four Core UIs. | Keeps a web UI stack (webview plus JS widget kit) for plugin surfaces. This conflicts with goal 3 "no Next.js/React/Electron in the end state". |
| Existing Community plugins (JS packages from the catalog) keep working. | Cross-layer focus, Escape, and stacking rules are hard. Unclear that they can match the contract docs. |
| Node sidecar already exists for Pi. Backends need no rewrite. | Plugin backends need RPC for every learning read. Read semantics (not transactional) must be kept. |
| | Two runtimes to package, test, and debug (webview versions per OS). |

**Option (c): Hybrid.**

- Native Rust for the parts that are logic or simple UI: Flashcards (backend and GPUI UI), Coding
  Questions test runner and editor (GPUI editor, see 4), Drawing Pad logic (strokes, camera,
  settings), Rich Code Blocks SMILES and ABC (if Rust crates exist, *(verify)*).
- Keep one JS engine path for TikZ, the TeX WASM engine (isomorphic-tikzjax). Options: run it in
  the Node sidecar (worker_threads, *(verify)* feasibility), or in a hidden webview used only
  as a renderer that returns SVG. Either way the output is static SVG that Rust rasterizes or
  draws (for example with `resvg`, *(verify)*).
- Community plugins: a separate later design (see 3.3). Core plugins do not depend on the JS
  plugin API.

Trade-offs:

| Pro | Con |
|---|---|
| Keeps the native stack for most features. Small, focused engine bridge only for TeX. | Two integration patterns to maintain (native contributions and the TeX engine bridge). |
| Lets the port start with the easy Core plugins and defer TeX. | The TeX engine needs a decision early because it touches the sidecar layout (see 5). |

**Recommendation:** option (c), now with the stack fixed by the owner — see 3.2.1. Do not keep a
general webview plugin host just for the four Core plugins.

### 3.2.1 Recommended v1 approach (decided stack)

The owner fixed the stack after this draft was written (REVIEW-BRIEF.md): frontend **GPUI +
`gpui-kit`** (`gpui-component`/`gpui-kit` 0.12.0, pinning `gpui-pre =0.3.15`) with
**`gpui-webview` 0.12.0** available; backend an **in-process Rust library (`lh-server`) + thin
optional `axum` adapter**; **Pi in a Node sidecar over NDJSON JSON-RPC on stdio**. Pi owns the
Agent loop and provider streaming; tools, hooks policy, persistence, jobs and the graph are in
Rust (07-architecture.md). So the v1 approach is option (c) with these placements:

| Core-plugin part | v1 home |
|---|---|
| Host: discovery, manifest/state validation, lifecycle, handles, events, routes, storage | Rust (`lh-server`, optional `lh-http`/axum adapter) |
| Flashcards: FSRS scheduler, store, generation/worker orchestration, statistics; sidebar view, tree, review/practice surfaces | Rust + GPUI/`gpui-kit` widgets |
| Coding Questions: question/problem registration, local test runner; editor, result and solution views | Rust runner + GPUI editor (hard bit below) |
| Drawing Pad: settings, pose reads, strokes/camera/state, action placement, submission interceptor | Rust + GPUI canvas |
| Rich Code Blocks: settings, instruction registration, fence detection, sanitizer, cache | Rust + GPUI |
| Drawing reference rasterization | Prefer a GPUI offscreen render; a **hidden `gpui-webview`** running the existing `html-to-image` capture is the fallback when pixel parity matters |
| TikZ/TeX (isomorphic-tikzjax WASM), SMILES (`smiles-drawer`), ABC (`abcjs`) | Hidden renderer `gpui-webview` behind a narrow `source -> SVG` bridge. Keep SVG sanitization and theme ink in Rust (a DOM-free whitelist reimplementation is needed), or sanitize inside the same webview. A separate JS process is an alternative **only if the owner widens the sidecar role** — `sidecar/pi-host/` must stay Pi-only, with zero LearnHarness logic (learnharness-rust AGENTS.md, 07-architecture.md) |
| Community API v1 packages | Deferred to Priority #4; later `wry` host or a native/WASM Plugin API v2 (07-architecture.md) |

Use hidden/docked webview panes, not inline scrolling child views: `gpui-webview` (`wry`) is not
GPUI-scissor clipped and has Windows/Wayland airspace limits (07-architecture.md §4).

**Hard bits (spike each before committing):**
- **Code editor (Coding Questions):** CodeMirror 6 with `@codemirror/language-data`, IME, keymaps,
  lint diagnostics and one-dark highlighting. No equivalent is assumed in `gpui-kit` *(verify)*.
- **TikZ/TeX:** isomorphic-tikzjax 0.1.1, TeX in WASM (~69 MiB linear memory), bundled fonts and
  packages; must keep 10 s, 16 queued jobs, 2 KiB diagnostics, 2 MiB SVG *(verify)* in a Rust host.
- **SMILES:** `smiles-drawer` 2.4.1 is a DOM/SVG JS library; look for a Rust parser + 2D layout,
  or keep the JS renderer in the webview *(verify)*.
- **ABC notation:** `abcjs` 6.7.2 produces the SVG score; no Rust equivalent is assumed *(verify)*.
- **Drawing canvas:** no DOM to rasterize for the reference; GPUI offscreen rendering or a Rust
  rasterizer with text layout must reproduce the learner-visible question, options and math.
- **Shortcut overrides:** `lh:keymap` is browser `localStorage`; the native app needs an equivalent
  store that keeps the same `plugin:<id>:<action>` keys.

### 3.3 What later community plugins would need

| Need | Under (a) | Under (b) | Under (c) |
|---|---|---|---|
| Existing catalog packages (JS frontend, CJS backend) | Break. Need a rewrite or a new package format. | Keep working. Needs the webview host and bridge. | Break, unless the JS path from (b) is added later. |
| Backend code | Sandboxed Rust (WASM via `wasmtime` *(verify)*, component model WIT) or a JS engine (QuickJS / Deno-style *(verify)*). | Node sidecar as today. Trusted code, no sandbox. | Same as (a) or (b). Pick one for community. |
| Frontend UI | A declarative UI schema rendered by GPUI, or WASM components that draw into a limited host API. No DOM. | Webview and JS widget kit (see b). | Same as (a). |
| Safety | Real capability boundaries are possible with WASM. Trusted local code is not required. | Same trust model as today (trusted local code, no sandbox). | Mixed. |
| Versioning | New API version and a new manifest format. The current manifest `apiVersion: 1` is only a JS-plugin contract. | Keep `apiVersion: 1` and the JS contract. | Two version numbers to explain. |
| Catalog and install | Reuse the catalog code (`src/core/community-catalog.ts` and the ZIP rules) with the new package format. | Reuse as is. | Reuse as is for JS packages. |

Point to note: the current plugin system is trusted local code with no sandbox (docs say so
explicitly). A port does not have to keep that model. But WASM is a new trust model, and the
owner should decide whether "community" means trusted or sandboxed. This is an open question
(section 5).

### 3.4 How the plugin system talks to Pi, the UI, and storage

- **Pi.** Backends reach Pi through the host, not directly. `ctx.inference`, `ctx.agents`,
  `ctx.workers`, and `createBackgroundTool` all use the host's Pi-backed services (the Pi
  boundary is in 02 and 07). In the Rust app these calls go to the Pi sidecar over NDJSON
  JSON-RPC; Pi owns the Agent loop and provider streaming, while tools, hooks policy and
  persistence stay in Rust. Under the decided stack (3.2.1), Core Rust code calls that same Pi
  bridge. The old option (b) idea of running plugin backends inside the Pi sidecar is **not**
  the v1 design: `sidecar/pi-host/` must contain no LearnHarness logic.
- **UI.** Under (a) and (c), core UI registrations are Rust values (views, actions, settings
  rows, renderers) registered at activation. The GPUI shell owns placement and chrome, as
  today. Under (b), registrations cross the bridge.
- **Storage.** The plugin host reads `plugins-state.json` and the per-plugin `data/` and
  `core-plugin-data/` folders. These are owned by 01. The port must keep their names and
  formats for user data to load unchanged.

---

## 4. Risks and hard parts

Each item is a real difficulty, not a wish list.

| # | Risk | Why it is hard | Mitigation to consider |
|---|---|---|---|
| R1 | **Code editor parity (Coding Questions).** | The current editor is CodeMirror 6 with `@codemirror/language-data` (many languages), lint diagnostics, IME, keymaps, and one-dark highlighting. No Rust editor crate is assumed here. | Check a GPUI-compatible editor (Zed's editor crates or `gpui-component`) *(verify)*. Or a tree-sitter highlighter with a plain text area *(verify)*. Decide the language list. |
| R2 | **TeX for TikZ.** | No mature pure-Rust TeX engine is assumed. The current engine is `isomorphic-tikzjax` (TeX in WASM, ~69 MiB linear memory) with bundled fonts and packages. Dropping it is a regression. | Keep the WASM engine in a hidden `gpui-webview` returning SVG, or in a separate JS process if the owner widens the sidecar role (3.2.1). Keep all limits (10 s, 16 queued, 2 KiB diagnostics, 2 MiB SVG). |
| R3 | **SMILES and ABC renderers.** | Current renderers are DOM-based JS (SMILES Drawer, abcjs). Output must match the look, not necessarily the pixels. | Check Rust crates for SMILES parsing and 2D layout, and for ABC parsing, *(verify)*. Or keep the JS renderers in the same engine as TeX. |
| R4 | **Drawing reference rasterization.** | The reference image is made by rasterizing the live DOM (question Markdown, math, code) with `html-to-image`. A native app has no DOM. Submitted PNGs must show the same learner-visible content. | Option 1: render the reference natively (GPUI offscreen render, *(verify)*). Option 2: a Rust rasterizer (`tiny-skia` *(verify)*) with text layout. Option 3: send the source text and not an image. Option 3 changes the learner-visible submission, so it is an owner decision (section 5). |
| R5 | **Pixel and layout parity of Markdown and math.** | The reference and the Rich blocks depend on the host Markdown/KaTeX pipeline. | Shared Markdown renderer in 06. KaTeX-equivalent math in Rust (*(verify)*). |
| R6 | **Cross-layer focus and Escape (any webview use).** | The interaction contract requires one Escape owner, focus restore, and inert covered content. Native and webview layers do not share a focus tree; `gpui-webview` child views also cannot be GPUI-scissor clipped (07-architecture.md). | Keep all plugin surfaces/dialogs native. Use hidden or docked renderer webviews only (3.2.1), never inside a scrolling GPUI container. |
| R7 | **Plugin-owned records must load unchanged.** | Flashcards `flashcards.json` (version 1, with revisions, batches, and file-source metadata), `sources/*.md`, `settings.json` (Drawing, Rich), `plugins-state.json`, and host `data/tasks/`, `data/agents/` records. Any change breaks existing users. | Write Rust serde types against golden fixtures copied from real files (anonymized). Add a parity test per format (section 6). |
| R8 | **Persisted names.** | Saved history uses plugin tool names (`coding_question`, `coding_problem`), type ID `code`, worker IDs (`generate-cues-v1`, `generate-file-facts-v1`), action IDs, and shortcut override keys (`plugin:<id>:<action>`). Renames break old data. | Keep these strings verbatim in the Rust port, or write a migration. Record the decision in 01. |
| R9 | **Local code execution (Coding Questions).** | Learner and teacher code run with the app's full permissions. Process-group kill is POSIX only in practice. Windows uses `taskkill`. | Keep the same warning. Rust `std::process` with process groups (`nix` *(verify)*) on Unix and a job object on Windows *(verify)*. |
| R10 | **Flashcards generation through Pi.** | Generation uses durable worker tasks with a validated result and host-owned `submit_result`. The Rust port must keep that protocol and the chunk/retry rules. | Keep the worker protocol in 02 and 03. The Flashcards port only supplies schemas and prompts. |
| R11 | **Theme token drift.** | The Default palette exists in two places (`app/globals.css` and `BUILTIN_THEMES`). Presets are hand-tuned hex values. | One Rust table for presets. Test that every preset produces all 26 variables and that Default equals the old CSS values. |
| R12 | **Community plugins are trusted, not sandboxed.** | Current docs say no sandbox. A new port could be tempted to promise one. | Decide the trust model with the owner before designing community support (section 5). |
| R13 | **Catalog and install under a new stack.** | ZIP rules, SHA-256 pinning, refresh, uninstall, and restart rules are many small invariants (see 2.2, 2.4b). | Port the catalog as a pure-logic crate with the existing fixtures. |
| R14 | **Core plugins are toggleable.** | Current behavior: four Core plugins start disabled and are enabled per plugin. Porting them as always-on built-ins changes the UX. | Owner decision (section 5). |

---

## 5. Open questions for the owner

1. **Port option — resolved by the owner.** Frontend GPUI + `gpui-kit` + `gpui-webview`,
   in-process Rust `lh-server` + optional `axum` adapter, Pi in a Node sidecar over NDJSON
   JSON-RPC (REVIEW-BRIEF.md, 07-architecture.md). This leaves only the engine placements in
   3.2.1 for the owner to confirm; (a)/(b) are no longer the v1 baseline.
2. **Trust model for community plugins.** Trusted local code (today), or sandboxed (WASM
   components)? A sandbox is a new product promise.
3. **Compatibility with the existing community catalog.** Must JS packages from the catalog keep
   working, even if it means keeping a webview and a JS widget kit? If not, which community
   packages are expected to be rewritten?
4. **Core plugins as toggles.** Keep "Core plugins" enable toggles and their settings pages, or
   make the four features built-in with no toggle? Parity says keep toggles. A built-in change
   would be a UX change, so it needs an owner decision.
5. **Drawing Pad reference.** Pick one: (i) native GPUI offscreen render of the reference
   (pixels similar to today), (ii) hidden `gpui-webview` running the existing `html-to-image`
   capture, (iii) Rust rasterizer, or (iv) send source text instead of an image. Option (iv)
   changes what the model receives, so it is a product decision.
6. **Renderer engine placement.** Confirm that TikZ/TeX, SMILES and ABC run in a hidden renderer
   webview (or a separate JS process if the sidecar role widens), and that the Pi sidecar stays
   Pi-only. If Rust substitutes are wanted instead, each needs a spike and a parity check.
7. **Coding Questions language list.** Keep "every language in `@codemirror/language-data`", or
   a fixed list? A fixed list is simpler to port.
8. **Coding Questions execution.** Keep unsandboxed local execution with the same warning? Any
   change here is a product decision.
9. **Plugin-owned data formats.** Keep byte-for-byte compatibility with `flashcards.json` and the
   other files? The drafter assumes yes (owner priority 1: no regressions).
10. **Theme presets.** Keep all 11 presets and their ids exactly? The drafter assumes yes.
11. **Keyboard bindings for Drawing Pad.** Keep the same defaults and the `Cmd/Ctrl` rule
    (`mod`) in the Rust keymap? The drafter assumes yes.
12. **Plugin API v1 in Rust.** Is there any need to expose an API to third parties in the first
    Rust release (see 3.3)? If not, the Rust trait stays internal.
13. **Shortcut override storage.** `lh:keymap` lives in browser `localStorage` today. Where do
    `plugin:<pluginId>:<actionId>` overrides live in the native app, and must they migrate from
    an existing Electron profile?

Items the drafter/reviewer could not verify are marked *(verify)* above. In particular: GPUI
editor and offscreen-render support, Rust crates for SMILES, ABC, and TeX, and exact `gpui-webview`
version/platform support beyond what 07-architecture.md records.

---

## 6. Parity tests

### 6.1 Existing tests that cover plugins and themes

Counted with `ls tests | wc -l` and `grep -li`. File names are real. Test files in the Core
plugin folders are listed separately.

**Host plugin tests (`learnharness/tests/`)** *(467 files total; 95 match `plugin` in the name,
136 mention plugin; 3 match `theme` in the name)*:

| Group | Files (examples) |
|---|---|
| Host lifecycle, contract, transport | `plugin-host.test.ts`, `plugins-contract.test.ts`, `plugin-transport.test.ts`, `plugin-install-local.test.ts`, `plugin-setup.test.ts`, `plugin-types.test.ts`, `plugin-api-reference.test.ts`, `plugin-authoring-bundle.test.ts`, `plugin-integration.test.ts`, `plugin-view.test.ts`, `plugin-view-context.test.ts`, `plugin-view-types.test.ts`, `plugin-view-shell.test.tsx`, `plugin-frontend.test.tsx`, `plugin-ui.test.tsx`, `plugin-view-actions.test.tsx`, `plugin-view-input-readers.test.tsx` |
| Core packages | `core-plugins.test.ts`, `core-plugin-build.test.ts`, `community-plugin-catalog.test.ts` |
| Actions and shortcuts | `plugin-shortcuts.test.ts`, `plugin-shortcut-integration.test.tsx`, `plugin-placements.test.ts`, `plugin-menu-toggle.test.tsx`, `plugin-surface-targets.test.ts`, `plugin-session-surfaces.test.tsx` |
| Agents, workers, background | `plugin-agents.test.ts`, `plugin-workers.test.ts`, `plugin-worker-*.test.tsx`, `plugin-background-tools.test.ts`, `plugin-background-ui.test.tsx`, `plugin-task-records.test.ts`, `plugin-inference.test.ts`, `plugin-learning.test.ts`, `plugin-history-performance.test.ts`, `plugin-side-compaction.test.ts` |
| Teaching questions | `plugin-question-*.test.ts` and `*.test.tsx` (16 files: canonical order, components, confirmation, contracts, dismiss route, frontend, grading core and grading, header, lifecycle, native, presentation recovery, projection, registrations, transcript, types) |
| Practice problems | `plugin-problem-*.test.ts` and `*.test.tsx` (8 files: components, contracts, flow, frontend, lifecycle, processing, registrations, types) |
| Submissions | `plugin-submission-*.test.ts` and `*.test.tsx` (10 files: components and opening, contracts, frontend and its model guard and normalization, native, ordering, projection images, types) |
| Documents | `plugin-document-*.test.ts` (6 files: types, browser access, proxy, frontend, integration) and `plugin-documents.test.ts` |
| Renderers and UI widgets | `plugin-renderers.test.tsx`, `plugin-markdown.test.tsx`, `plugin-button-colors.test.tsx`, `plugin-badge.test.tsx`, `plugin-chrome.test.tsx`, `plugin-tree.test.tsx`, `plugin-knowledge-picker.test.tsx`, `plugin-settings*.test.tsx`, `plugin-dictation.test.tsx`, `plugin-view-*` |
| Examples and authoring | `examples/plugins/example-ui.test.js`, `tests/helpers/plugin-authoring-fixture.ts`, `tests/helpers/plugin-chrome.tsx` |

**Theme tests (`learnharness/tests/`)** (checked by reading each file's test names):

| File | Covers (from its test names) |
|---|---|
| `themes.test.ts` | Theme file validator (accepts documented shape, drops unknown keys, names the first bad field, slugs), presets (valid, unique ids), `themeVars` adapter (Default vs `app/globals.css` literals, `--accent` is surface +14 per channel) |
| `themes-api.test.tsx` | Picking a preset keeps the background override; missing custom theme heals to Default; unknown theme id refused; importing a file makes a selectable card; bad file leaves nothing; first paint reads only the selected custom file |
| `theme-live.test.tsx` | Live theme and override changes repaint mounted graph without refetching or rebuilding; a server palette refresh cannot overwrite newer live colors or mode |
| `appearance-chrome.test.ts` | Native boot projection identical to every core preset; selected custom files resolve before render; absent or corrupt records fall back; native glyph contrast uses final paint |
| `button-custom-colors.test.tsx` | Plugin and host button custom colors: native primary defaults, state slots, no invented hover hues |
| `status-tokens.test.ts` | Status colors are theme tokens (no hard-coded red, green or amber classes under `components/` or `app/`) |
| `settings.test.ts`, `settings-resolution.test.ts` | Appearance record defaults (`theme` default, `background` null) and resolution |

`themeVars` output for the `--lh-*` tokens (`--lh-ink-strong`, `--lh-ink-italic`,
`--lh-ink-code`, `--lh-error`, `--lh-success`, `--lh-warning`) is covered by
`themes.test.ts` ("emphasis and status inks come straight from the theme"). Not covered by a
named theme test: the Mermaid light/dark follow-up, or that every `--lh-*` token is used on the
page (`status-tokens.test.ts` only checks that no hard-coded red/green/amber palette class is
left under `components/` or `app/`).

**Core plugin folder tests** (run inside each plugin, not part of the root test run):

| Plugin | Test files |
|---|---|
| Flashcards | 12 (storage and migrations, deletion and retry receipts, generation mocks, review, scheduling, dashboard, tree, frontend lifetimes) |
| Coding Questions | 8 (contracts, runner, editor, results, practice, frontend) |
| Drawing Pad | 16 (sheet, capture, theme races and theme tests, poses, settings, interactions, backend, frontend lifetimes) |
| Rich Code Blocks | 8 (contracts, SVG sanitizer, TeX runner and source limits, settings, lifetimes, render) |

### 6.2 New black-box tests the port needs

These tests treat the Rust app as a black box where possible. Each one can be written before the
port, against the current TypeScript app, and then run against the Rust app.

**Plugin host and state**

1. Load a fixture data directory with `plugins-state.json` (current format). Assert enable
   flags, `communityEnabled`, and `catalog` entries are read unchanged.
2. Discovery: a folder with a bad manifest (wrong `apiVersion`, `id` mismatch, missing entry,
   symlinked `dist/`) reports an error, activates nothing, and leaves files untouched.
3. Core ID reservation: a Community folder named `flashcards` is skipped and reported.
4. Enable and disable: disabling runs cleanup, keeps data, and re-enabling works. A community
   plugin cannot activate while Restricted mode is on.
5. Routes: `PUT /api/plugins/[id]` body validation (400), 409 while stopping, `POST
   /api/plugins/[id]/call` (404 unknown op, 409 disabled), asset route allowlist (backend and
   `data/` return 404).
6. Document route: 413 for over-size, 409 when busy, 403 for unsafe origin, 405 for GET.

**Themes**

7. Theme file parse: every missing or invalid key is named. Unknown keys are dropped. `mode`
   other than dark or light is refused. Round trip: export then import gives the same colors.
8. Slug and collisions: `Rosé Pine` gives `rose-pine`; a second import gives `rose-pine-2`;
   preset IDs are refused.
9. Overrides: each of the 12 keys, including the three legacy keys, is saved and read from the
   right place. `Reset all` clears them. Switching theme keeps them.
10. Token table: every preset yields the 26 CSS variables with the documented source. Default
    matches the old `globals.css` values exactly.
11. Missing custom file falls back to `default`, and the next appearance save repairs the
    record.

**Core plugins: data and behavior**

12. Flashcards storage: load a real `flashcards.json` (version 1) and write it back. Byte-level
    comparison is not required, but every field must round-trip. Unknown versions are refused.
13. Flashcards scheduling: FSRS-6 outputs for fixed inputs, learning and relearning steps,
    day-start boundary, daily new limit of 20 per deck, and DST days.
14. Flashcards generation: mocked model returns; chunk budget at 4000 estimated tokens; token
    estimate (UTF-16 code units ÷ 4 for source; UTF-8 bytes ÷ 3 plus 256 for full request);
    retry only failed chunks; delete waits for generation.
15. Coding Questions runner: exit 0 is passed; nonzero is failed; missing program, timeout at
    30 s, and signal are "error"; 64 KiB per stream truncation flags; `answer.txt` written and
    the run directory removed.
16. Drawing Pad settings: defaults (`#ffffff`, `#000000`, 50 %); invalid colors refused;
    `set-ink-color` accepts exactly one field; image scale 0 refused; export cap 2000×2000;
    padding 24 px; reference width 670 px at 16 px root.
17. Drawing Pad practice rule: an accepted new pose resets the board; a failed pose does not.
18. Rich Code Blocks settings: defaults all false; `set-family` with an unchanged value makes
    no write; malformed file is not rewritten; obsolete `inkColor` is ignored.
19. Rich source limits: 2 KiB, 16 KiB, 32 KiB (UTF-8) each refused above the limit. SVG above 2 MiB
    refused. Cache holds 32 entries and 8 MiB.
20. TeX timeout: 10 s from start, including cold load. The job is cancelled and the next job
    creates a new worker.

**Plugin contracts for the Rust API**

21. Native tool name rules (`^[A-Za-z_][A-Za-z0-9_-]{0,63}$`), type ID rules, and reserved
    names: a Rust registration with a reserved name fails at activation.
22. Question and problem type IDs: `code` with contract version 1 loads saved history with
    tool names `coding_question` and `coding_problem`.
23. Shortcut overrides: a saved `plugin:<pluginId>:<actionId>` value keeps working after the
    action is re-registered. Conflicting default bindings stay inactive.
24. Worker `requestId` reuse returns the same task; conflicting reuse throws; `timeoutMs` is
    wall-clock from acceptance.

**Catalog (if kept in scope)**

25. ZIP: refuse above 16 MiB compressed, 48 MiB expanded, 768 entries, 240-character names,
    16 path parts, symlinks, encryption, ZIP64.
26. Feed: `schemaVersion` must be 1; more than 256 listings is refused.

**Added during review**

27. Saved Flashcards strings: a fixture with `graph:`, `file:`, `manual:` proposition IDs,
    `fileSources`, batches with `kind`/chunk statuses, `creationReceipts` and
    `pendingSourceRemovals` loads and writes back unchanged.
28. Flashcards settings: `save-settings` accepts `thinkingOverride` (one of the seven levels or
    null) and `modelOverride: {provider,id}`; it refuses `fuzz`, out-of-range retention and
    non-increasing steps.
29. Notification topics: Flashcards emits `changed`/`batch-changed`, Drawing Pad and Rich Code
    Blocks emit `settings-changed`; a frontend listener receives them live and nothing is replayed
    after reconnect.
30. Document route: OPTIONS returns 204 with `Allow: OPTIONS, POST`, GET returns 405, and an
    unsafe origin gets 403 before either.

---

*End of draft. Only this file was written. Nothing in `learnharness/` was edited, built, or run.*

---

## Review log (Hy4 Flash Free / `opencode/hy4-flash-free`)

Reviewed against the TS reference in `learnharness/` (read-only) and the decisions in
`REVIEW-BRIEF.md`. Only this file was edited.

### Corrections (old → new, with source)

1. Route config: "all routes set `runtime = \"nodejs\"` + `dynamic`" → plugin/catalog route files
   set both; the two theme route files set only `dynamic` (Node is default).
   Source: `app/api/themes/route.ts`, `app/api/themes/[id]/route.ts`, `app/api/plugins/route.ts`.
2. Document route: "other HTTP methods 405" → GET/HEAD/PUT/PATCH/DELETE 405, OPTIONS 204 with
   `Allow: OPTIONS, POST`, unsafe origin 403 checked first on every method.
   Source: `src/server/plugin-transport.ts` (`createPluginDocumentRoute`).
3. Catalog routes: terse install/uninstall/image rows → exact request shapes and 409 conditions
   (`{sha256, action}` / `{revision, repository}`; query `path,repository,commit,readmePath`).
   Source: `src/server/community-plugin-catalog.ts`, `docs/plugin-architecture.md`.
4. Action contexts: "keyboard … plus `app` (with pathname)" → `{surface: "app", pathname}` is a
   flat variant, not an `app` object. Source: `src/core/plugins.ts` (`PluginActionContext`).
5. Shortcuts: "single mod/alt chord or F1–F24; no bare keys" → exact grammar
   `^(?:(mod)\+)?(?:(alt)\+)?(?:(shift)\+)?(.+)$`, allowed key set, and overrides in browser
   `localStorage` (`lh:keymap`), not the settings record.
   Source: `src/core/plugin-shortcuts.ts`, `docs/keyboard.md:34`.
6. Flashcards store citations: "`store.cjs` line ~61" → `store.cjs:60`; "line 51" →
   `store.cjs:50`; `fileSources` marked optional; atomic write details added.
7. Flashcards token estimate: "characters ÷ 4" → JS `.length` (UTF-16 code units) ÷ 4; full
   request unchanged (UTF-8 bytes ÷ 3 + 256). Source: `backend.cjs:87`, `backend.cjs:17`.
8. Drawing export: "apply image scale, then 2000 cap" → exact
   `min(pixelRatio * scale/100, 2000/w, 2000/h)` with `pixelRatio = min(devicePixelRatio, 2)`.
   Source: `geometry.ts` (`exportRaster`), `capture.ts:62`.
9. Theme preset line numbers: "144 to 207" → "144–206". Source: `src/core/themes.ts`.
10. "Recommendation not decided here: option (c)" → owner fixed GPUI + `gpui-kit` +
    `gpui-webview`, in-process Rust `lh-server` + optional axum, Pi in a Node sidecar; new
    3.2.1 carries the placements. Source: `REVIEW-BRIEF.md`, `07-architecture.md`.
11. §3.4 Pi: "under (b), backends use the Node sidecar directly" → sidecar stays Pi-only with
    zero LearnHarness logic; v1 Core code calls the Pi bridge from Rust.
    Source: `REVIEW-BRIEF.md`, `learnharness-rust/AGENTS.md`.
12. Risks R2/R6: mitigations changed from generic "Node worker / avoid (b)" to a hidden or
    docked `gpui-webview` renderer, never an inline scrolling child view.
13. Open Q1 rewritten as resolved by the owner; Q5/Q6 updated for the webview fallback and the
    Pi-only sidecar rule.
14. Test counts: "133 files mention plugin" → 136 (plus 467 total and 3 theme-name files).
    Source: `ls tests | wc -l`, `grep -rli plugin tests`.
15. Parity test 14: "chars ÷ 4" → UTF-16 code units ÷ 4.

### Additions

- Saved Flashcards strings that must survive the port: `graph:` / `file:` / `manual:`
  proposition IDs, `fileSources` field list, batch/chunk status vocabulary, migration fields
  `creationReceipts` and `pendingSourceRemovals`.
- `save-settings` also accepts `thinkingOverride` (`off|minimal|low|medium|high|xhigh|max`, null
  deletes) and `modelOverride: {provider,id}`; `fuzz` is saved but not settable.
- Live notification topics: Flashcards `changed` / `batch-changed`, Drawing Pad and Rich Code
  Blocks `settings-changed`.
- Rich Code Blocks: `prepareTexSource` blanks `\documentclass`/`\documentstyle` and injects
  `\usepackage{amsmath}` before `\begin{document}`; cache key is `language + "\0" + source`.
- §3.2.1 "Recommended v1 approach": placement table (Rust/GPUI vs hidden renderer webview) and
  the hard bits — CodeMirror editor, TikZ/TeX, SMILES, ABC notation, drawing canvas, shortcut
  overrides.
- §5 Q13: native replacement for browser `localStorage` key `lh:keymap`.
- §6.2 parity tests 27–30 (saved strings, settings validation, notification topics, OPTIONS/405).

### *(verify)* marks resolved

- `wry` version/platform support in option (b): replaced by `gpui-webview` 0.12.0 (a `wry`
  wrapper) from `REVIEW-BRIEF.md`; platform/airspace caveats cited from `07-architecture.md` §4.
- Theme test coverage: `themes.test.ts` ("emphasis and status inks come straight from the theme")
  pins the `--lh-*` token outputs; the mark was replaced with that citation. The remaining gap
  (Mermaid light/dark follow-up; every `--lh-*` token used on the page) is stated explicitly.

### Still unverified / could not settle

- Rust or GPUI replacements for CodeMirror, SMILES Drawer, abcjs, and a TeX engine; whether
  `gpui-kit` has a suitable editor or offscreen render path. These stay *(verify)* and need spikes.
- Exact `gpui-webview` platform support beyond `07-architecture.md`, and whether
  isomorphic-tikzjax can run outside a DOM (the Pi sidecar must remain Pi-only).
- `wasmtime` / QuickJS / `resvg` / `nix` suitability for a later community-plugin or sanitizer
  design; no claim was settled.
- Mermaid theme follow-up has no named test; 06/04 own that behavior.
