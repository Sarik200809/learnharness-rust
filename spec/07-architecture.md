# 07 — Architecture, Process Model, Stack & Workspace

## 1. Scope

This document defines the cross-cutting technical architecture for the Rust port of LearnHarness:

- **In scope:** how the Rust app hosts and drives Pi (`@earendil-works/pi-agent-core` + `@earendil-works/pi-ai`), the TS/Rust boundary and wire protocol, backend runtime & persistence model, frontend framework viability check (GPUI + embedded web content vs alternatives), process model, desktop packaging/signing/auto-update, credential storage, native PDF/SVG/image/browser-helper replacements, Cargo workspace layout, dependency-direction enforcement, and AI-native DevX / weak-laptop compile strategy.
- **Left to other sections:** exact on-disk JSON/JSONL schemas and migrations (`01-data-and-storage.md`), prompt/tool/provider/subagent behavioral details (`02-agent-and-tools.md`), turn state machine, SSE replay/coalescing, and full 50-route HTTP inventory (`03-turns-streaming-and-recovery.md`), extraction/graph/import pipeline (`04-knowledge-graph-and-imports.md`), plugin API v1 and theme contracts (`05-plugins-and-themes.md`), GPUI screen/component design (`06-ui-design.md`), and the full test inventory / parity harness (`08-testing-and-parity.md`).

---

## 2. Current Behavior Inventory (Must-Not-Regress)

### 2.1 Process Topology & Desktop Shell
- **Two-process packaged app** ([`electron/main.cjs:1-25`](../learnharness/electron/main.cjs:1), [`electron/main.cjs:215-250`](../learnharness/electron/main.cjs:215)): Electron 44 main process launches a private standalone Next 16 child (`server.js`) via `process.execPath` with `ELECTRON_RUN_AS_NODE=1` on `127.0.0.1:<ephemeral-port>`.
- **Single-instance lock** ([`electron/main.cjs:137-148`](../learnharness/electron/main.cjs:137)): `app.requestSingleInstanceLock()` prevents two instances from fighting over `LH_DATA_DIR`; second launch focuses existing window. Dev shell (`LH_DEV_URL`) uses `<userData>-dev` so it can run beside packaged app ([`electron/main.cjs:130-132`](../learnharness/electron/main.cjs:130)).
- **Desktop API capability & origin guards** ([`electron/main.cjs:714-719`](../learnharness/electron/main.cjs:714), [`src/server/desktop-access.ts:6-79`](../learnharness/src/server/desktop-access.ts:6)):
  - Packaged mode injects a 64-hex-char per-launch secret (`LH_DESKTOP_API_SECRET`) via header `x-learnharness-desktop` (timing-safe comparison); unauthorized requests receive refusal `"Desktop API access requires the trusted LearnHarness window."`.
  - Browser-only mode (`LH_DESKTOP_SERVER !== "1"` and no secret) checks `Host` against `localhost`, `*.localhost`, IP literals, or comma-separated `LH_ALLOWED_HOSTS` (blocks DNS rebinding), and enforces `sec-fetch-site === "same-origin"` / `origin` match on non-`GET`/`HEAD`/`OPTIONS` writes.
- **Desktop IPC bridge (`window.lh`)** ([`electron/preload.cjs:45-114`](../learnharness/electron/preload.cjs:45)): exposes `platform`, `takeStartupMessage`/`dismissStartupMessage`, `getPathForFile`, `chooseAttachmentFolder`, `openPluginsFolder`, `chatgpt.*`, `subscriptions.*`, `expandWindow` (widens window to `SIDEBAR_AUTOCLOSE = 928px`), `setAppearance`, `onZoom`/`getZoom` (clamped `0.75..=2.0`), `onUpdateStatus`/`installUpdate`/`getUpdateState`/`checkForUpdates`, `onOpenSettings`.
- **Child lifetime**: main kills server child on `before-quit`, `exit`, `SIGHUP` ([`electron/main.cjs:693-695`](../learnharness/electron/main.cjs:693)). macOS keeps app resident when all windows close and pauses subscription polling until reactivated ([`electron/main.cjs:685-690`](../learnharness/electron/main.cjs:685)).
- **Logging**: persistent log appended to `<userData>/logs/main.log`; broken stdout pipes (`EPIPE`) must never crash the GUI ([`electron/main.cjs:193-213`](../learnharness/electron/main.cjs:193)).

### 2.2 Exact Inventory of Pi Package Usage (`@earendil-works/pi-*` 1.7.0)

Every runtime and type import across `src/`, `app/`, `components/`, `electron/`, and `scripts/` (verified via AST/regex sweep):

#### `@earendil-works/pi-agent-core` (v1.7.0, MIT, `engines.node >= 22.19.0`)
| Symbol | Kind | Used in | Purpose |
|---|---|---|---|
| `Agent` | value & type | `src/agent/teacher-agent.ts:1`, `src/agent/subagents/pi-run.ts:1`, `src/agent/plugin-agents.ts:2`, `src/server/pi/ui-stream.ts:1`, `src/server/jobs.ts:78` | Core turn execution loop (`new Agent({...})`, `.subscribe()`, `.prompt()`, `.continue()`, `.steer()`, `.abort()`, `.state.messages`) |
| `AgentEvent` | type | `ui-stream.ts`, `call-ids.ts`, `pi-run.ts`, `teacher-agent.ts`, `plugin-workers.ts`, `subscription-request-cycle.ts`, `components/session-core.ts` | Streaming lifecycle events (`agent_start`, `turn_start`, `message_start`, `message_update`, `message_end`, `tool_execution_start`, `tool_execution_update`, `tool_execution_end`, `turn_end`, `agent_end`) |
| `AgentMessage` | type | `native-messages.ts` (augmented via `declare module`), `teacher-agent.ts`, `pi-run.ts`, `compaction.ts`, `turn-service.ts`, `ui-stream.ts`, `plugin-agents.ts` | Extensible message union holding native LLM messages + LearnHarness custom markers |
| `AgentTool`, `AgentToolResult` | type | `src/agent/tools.ts`, all 16 files under `src/agent/tools/*`, all subagents, `plugin-*.ts` | Tool contract (`name`, `label`, `description`, `parameters` TypeBox schema, `execute(toolCallId, params, signal, onUpdate)`) |
| `BeforeToolCallContext`, `ToolCallHooks` | type | `src/agent/teacher-agent.ts:375`, `src/agent/narration-guard.ts:1`, `src/agent/plugin-question-tools.ts:1` | Pre-tool-call gating (Claude narration guard + plugin question occurrence validation) |
| `PrepareRequestContext` | type | `src/agent/subscription-request-cycle.ts:1` | Hook invoked immediately before every provider HTTP request (`prepareRequest`) |
| `ThinkingLevel` | type | `models.ts`, `settings.ts`, `model-catalog.ts`, `contracts/*`, 6 UI components | `"off" \| "minimal" \| "low" \| "medium" \| "high" \| "xhigh" \| "max"` |

**Load-bearing `Agent` constructor hooks used by LearnHarness** ([`src/agent/teacher-agent.ts:359-430`](../learnharness/src/agent/teacher-agent.ts:359), [`src/agent/subagents/pi-run.ts:86-111`](../learnharness/src/agent/subagents/pi-run.ts:86)):
1. `identity` (`APP_IDENTITY`: `learnharness/<version>` + repo URL)
2. `sessionId` (persisted `chatId` for foreground; `randomUUID()` for subagents)
3. `initialState` (`systemPrompt`, `model`, `thinkingLevel`, `tools`, `messages`)
4. `streamFn` (wrapped by `guardEmptyLengthStream`, `backgroundCaptureStream`, `createWorkerRequestScope`, `chatGPTStream`, `nativeSubscriptionStream`, `streamClaudeCode`)
5. `onProviderStreamEvent` (opt-in `LH_PROVIDER_EVENTS=1` raw JSONL debug recorder)
6. `beforeToolCall` (async hook: narration guard + plugin question ledger)
7. `finishTurn` (returns `{ action: "end" }` to stop cleanly after questions, `problem`, `probe_done`, `maxTurns`, or extractor submit — crucially exits *before* steering poll)
8. `steeringMode: "all"` (joins all queued job-delivery/handoff markers at one turn boundary)
9. `convertToLlm: toLlmMessages` (strips app metadata, flattens markers, applies compaction cut, repairs dangling tool calls)
10. `prepareNextTurnWithContext` (injects new side-chat reference entries before subsequent internal model calls)
11. `prepareRequest` (updates foreground/background `callPurpose`, drives `ChatGPTRequestCycle`, validates context budget before dispatch)

#### `@earendil-works/pi-ai` (v1.7.0, MIT, `engines.node >= 22.19.0`)
| Entrypoint | Runtime values imported | Types imported | Purpose |
|---|---|---|---|
| `@earendil-works/pi-ai` | `createModels`, `createProvider`, `createAssistantMessageEventStream`, `calculateCost`, `clampThinkingLevel`, `getSupportedThinkingLevels`, `hasApi`, `normalizeContext` | `Api`, `AssistantMessage`, `AssistantMessageEvent`, `AssistantMessageEventStream`, `CacheRetention`, `Context`, `ImageContent`, `JsonObject`, `JsonValue`, `Message`, `Model`, `ModelAuth`, `Models`, `MutableModels`, `Provider`, `SimpleStreamOptions`, `StopReason`, `StreamFunction`, `SystemMessage`, `TextContent`, `ThinkingLevel`, `Tool`, `ToolCall`, `ToolResultMessage`, `TranscriptContext`, `Usage`, `UserMessage` | Federated multi-provider model registry, streaming abstraction, thinking clamp, cost calculation, context normalization |
| `@earendil-works/pi-ai/providers/all` | `builtinProviders`, `getBuiltinModels` | — | Loads all 39 built-in provider JSON catalogs (`dist/providers/data/**/*`) |
| `@earendil-works/pi-ai/api/lazy` | `lazyApi`, `lazyStream` | — | Lazy Bedrock transport wrapper + lazy error stream for unavailable custom models |
| `@earendil-works/pi-ai/api/bedrock-converse-stream` | dynamic `import()` | — | AWS Bedrock Converse streaming (`models.ts:118`) |
| `@earendil-works/pi-ai/api/openai-completions.lazy` | `openAICompletionsApi` | — | Custom OpenAI-compatible endpoints (`src/server/custom-provider.ts:9`) |
| `@earendil-works/pi-ai/api/openai-responses` | `streamSimple` | — | Direct Responses API transport for ChatGPT subscription (`src/agent/chatgpt-stream.ts:2`) |
| `@earendil-works/pi-ai/api/anthropic-messages` | — | `AnthropicEffort` | Effort mapping for Claude Code CLI (`src/agent/claude-code/stream.ts:24`) |
| `@earendil-works/pi-ai/api/transform-messages` | `transformMessages` | — | Foreign-model signature/history normalization before provider alias rewrite (`chatgpt-stream.ts:4`, `subscription-stream.ts:3`) |
| `@earendil-works/pi-ai/providers/github-copilot` & `/xai` | dynamic `import()` | — | Native OAuth subscription flows (`electron/subscriptions.cjs:36`, `src/server/web-subscriptions.ts:32-34`) |
| `@earendil-works/pi-ai/utils/event-stream` | `AssistantMessageEventStream` | — | Stream wrappers for ChatGPT, native subscriptions, worker request admission, plugin inference |
| `@earendil-works/pi-ai/utils/json-parse` | `parseStreamingJson`, `parseToolCallArguments` | — | Incremental tool-argument JSON parsing in Claude Code stream adapter (`claude-code/stream.ts:25`) |
| `@earendil-works/pi-ai/utils/transcript` | `getCurrentSystemPrompt`, `getCurrentTools` | — | Extracting active system prompt & tool list from `TranscriptContext` in Claude Code bridge |

**Note on `pi-ai` runtime dependencies** (verified via `npm view @earendil-works/pi-ai@1.7.0`): depends on `openai`, `@anthropic-ai/sdk`, `@google/genai`, `@aws-sdk/client-bedrock-runtime`, `@aws-sdk/credential-provider-node`, `@smithy/node-http-handler`, `http-proxy-agent`, `https-proxy-agent`, `partial-json`, `@earendil-works/pi-schema`, `@earendil-works/pi-telemetry`, and dynamically loads `dist/providers/data/**/*` JSON files and `dist/auth/oauth/{load,github-copilot,xai,device-code,trusted-url}.js` ([`next.config.ts:97-111`](../learnharness/next.config.ts:97)).

### 2.3 Storage, Persistence & Concurrency Contracts
- **Data layout** ([`config.ts:20-159`](../learnharness/config.ts:20), [`docs/architecture.md:149-166`](../learnharness/docs/architecture.md:149)):
  - Mutable state under `LH_DATA_DIR` (default `<repo>/data/`, packaged `<userData>/data/`): `chats/*.json`, `jobs/*.json`, `graph/{nodes,chains,sessions,coverage}.jsonl`, `graph/{sources,source-organization,positions,render-settings,format}.json`, `settings.json`, `prompts/`, `themes/<id>.json`, `core-plugin-data/<id>/`, `plugins/<id>/{dist,data}/`, `debug/`.
  - Auth/keys under `LH_AUTH_FILE` (default `<repo>/auth.json`, packaged `<userData>/auth.json`, mode `0600`) + sibling `chatgpt-credentials.json`, `github-copilot-credentials.json`, `xai-credentials.json` (mode `0600`).
- **Atomic writes** ([`src/store/atomic-write.ts:35-120`](../learnharness/src/store/atomic-write.ts:35)): write `<file>.tmp-<uuid>` (`O_CREAT|O_EXCL`, explicit `fchmod` when `mode` given), `fsync`, close, rename with 100 ms exponential-backoff retry (`5..40 ms`) on Windows sharing violations (`EPERM`/`EACCES`/`EBUSY`). Only explicit callers allow non-symlink in-place fallback; leftover temps cleaned on delete.
- **Auth file strictness** ([`src/store/auth.ts:56-100`](../learnharness/src/store/auth.ts:56)): ordinary reads treat absent/corrupt `auth.json` as `{}`; writes read strictly (only truly absent file initializes `{}` — corrupt file or dangling symlink throws `AuthStorageError` without overwriting); preserves unknown JSON fields; real env vars override file keys.
- **Concurrency model**: single-process ownership over JSON/JSONL files; synchronous per-store read-modify-write; process-global FIFO worker-request admission gate (`agent.workerRequestConcurrency`, default `8`, any positive integer, no cap) ([`docs/architecture.md:96-100`](../learnharness/docs/architecture.md:96)); process-global FIFO audit-through-merge lock; per-chat turn liveness (`409` on competing turn).
- **Hexagonal boundaries** ([`eslint.config.mjs:7-70`](../learnharness/eslint.config.mjs:7)):
  - `components/**` → `src/core` only (pure, browser-safe)
  - `app/**` → `src/core` + `src/server` barrels only
  - `src/core/**` → never imports `src/agent`, `src/server`, or `src/store`
  - `src/agent/**` → never imports `src/server` or `src/store` (receives `ports.ts` via factories/closures)

### 2.4 Embedded Web Content, Media, PDF & Browser Helper
- **Interactive HTML demos** ([`components/artifacts/demo-card.tsx:15-233`](../learnharness/components/artifacts/demo-card.tsx:15)): rendered in a sandboxed iframe (`sandbox="allow-scripts"`, no `allow-same-origin` → opaque origin) with injected bridge script posting `{type: "demo-resize", height}` via `postMessage`.
- **Demo verification helper** ([`src/agent/subagents/headless.ts:98-422`](../learnharness/src/agent/subagents/headless.ts:98), [`electron/main.cjs:92-124`](../learnharness/electron/main.cjs:92)):
  - Primary: spawns own Electron binary with `--browser-service` (sanitized env stripping `ELECTRON_RUN_AS_NODE`, `LH_DEV_URL`, `LH_DESKTOP_API_SECRET`, `LH_DESKTOP_SERVER`), IPC-owned lifetime, prints `BROWSER_SERVICE_CDP <port>` (15 s timeout), connects via `puppeteer-core`.
  - Fallback: system Chrome/Chromium/Edge (`CHROME_PATH` then OS paths), launched headless per job (`--disable-gpu --no-sandbox --disable-dev-shm-usage`).
  - Isolation: loads on `about:blank`, intercepts requests allowing only `http:`, `https:`, `data:`, `blob:`, `about:` (aborting `file:` etc. with `accessdenied`), waits `settleMs` (default 2000 ms), evaluates optional `probe` JS expression, captures `consoleErrors`, `pageErrors`, `failedRequests`, retires to `about:blank` (5 s timeout; kills helper on cleanup failure).
- **SVG rasterization** ([`src/agent/subagents/headless.ts:426-517`](../learnharness/src/agent/subagents/headless.ts:426)): `@resvg/resvg-js` (Rust `resvg` via N-API), `fitTo: width` (default 900×700 if attrs absent), `loadSystemFonts: true`, `#ffffff` background, two render-only repairs for ordinary figures (missing `xmlns`, `&nbsp;`), strict input for annotations, single-IDAT PNG canonicalization (`providerSafePng`). Never falls back to a browser.
- **PDF parsing & rendering** ([`src/agent/subagents/pdf-ops.ts:26-150`](../learnharness/src/agent/subagents/pdf-ops.ts:26), [`headless.ts:523-673`](../learnharness/src/agent/subagents/headless.ts:523), [`src/agent/tools/pdf-figure.ts:9-150`](../learnharness/src/agent/tools/pdf-figure.ts:9)):
  - Text/triage (`pdf_info`, `pdf_extract`, `pdf_search`, notes import Markdown conversion): `pdfjs-dist` legacy build with `standard_fonts/`. No OCR.
  - Native page/crop render: `pdfjs-dist` + `@napi-rs/canvas` (Skia), default 150 DPI, `MAX_PDF_CANVAS_PIXELS = 16_000_000`, `MAX_PDF_CANVAS_SIDE = 8192`, `pdf-figure` caps file size at 64 MiB, long side 1600 px, `MAX_FIGURE_DPI = 300`, `MIN_CROP_SIDE = 16`, single-IDAT PNG output.
- **Image processing** ([`src/agent/tools/learner-image-dimensions.ts:2-94`](../learnharness/src/agent/tools/learner-image-dimensions.ts:2), [`src/agent/image-processing/resize-core.mjs:10-120`](../learnharness/src/agent/image-processing/resize-core.mjs:10), [`learner-image-worker.mjs:1-17`](../learnharness/src/agent/image-processing/learner-image-worker.mjs:1)):
  - Header-only pre-decode check: max 25 MiB, 16 MP, 8192 px/side (PNG, JPEG, GIF, WebP, BMP).
  - Off-thread normalization via `@silvia-odwyer/photon-node` (Rust/WASM): applies EXIF orientation, strips metadata, Lanczos3 resize, PNG first then JPEG quality ladder `[jpegQuality, 85, 70, 55, 40]` shrinking by `0.75x` until under byte cap (`1 MiB` base64 & `1600px` for snapshots; `4.5 MiB` base64 & `2000px` for model inputs). SHA-256 snapshot IDs in `ChatRecord.imageSnapshots`.
- **Trusted local plugins (API v1)** ([`docs/plugin-architecture.md:9-120`](../learnharness/docs/plugin-architecture.md:9)): core plugins (`core-plugins.json`: Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks) and community plugins run CommonJS Node backends in-process and ESM browser frontends mounted into host `HTMLElement`s.

### 2.5 Packaging, Signing & Auto-Update
- **Targets** ([`electron-builder.yml:102-194`](../learnharness/electron-builder.yml:102), [`docs/desktop-release.md:7-110`](../learnharness/docs/desktop-release.md:7)):
  - macOS Apple Silicon (`arm64`): signed (Developer ID Application) + notarized + stapled DMG + updater ZIP (`latest-mac.yml`); Xcode 26+ `actool` compiles `build/icon.icon` (Liquid Glass) + fallback `icon.icns`; `NSMicrophoneUsageDescription` + hardened runtime.
  - Windows `x64`: unsigned per-user one-click NSIS installer (`LearnHarness-<v>-x64-setup.exe` + `latest.yml`).
  - Linux `x64`: AppImage + `.deb` (`latest-linux.yml`), desktop ID `learnharness.desktop`.
- **Auto-update**: GitHub Releases anonymous public feed; check at startup + every 24h; auto-download + install on quit or explicit Restart; manual check in Settings → General; `LH_UPDATE_FEED` test override; Linux AppImage rewrites `Exec`/`TryExec` in regular top-level `$XDG_DATA_HOME/applications/*.desktop` files atomically on versioned filename change ([`electron/main.cjs:581-594`](../learnharness/electron/main.cjs:581)).

---

## 3. Rust Design & Architectural Decisions

### 3.1 Decision 1: Hosting Pi (`@earendil-works/pi-agent-core` & `@earendil-works/pi-ai`)

#### Research Findings on Pi
- **Upstream repository:** `https://github.com/earendil-works/pi` (MIT, TypeScript monorepo, ~189k LOC).
- **Does Pi have an RPC/stdio mode?** `@earendil-works/pi-coding-agent` (v1.7.0) exposes `./rpc-entry` (`dist/bundle/rpc-entry.js`) for driving the coding CLI headlessly over stdio. However, **`@earendil-works/pi-agent-core` and `@earendil-works/pi-ai` are pure TypeScript libraries with no built-in RPC server**, and `pi-coding-agent`'s RPC protocol is tightly coupled to its coding-agent session/tool model rather than LearnHarness's custom hooks (`finishTurn`, `beforeToolCall`, `prepareRequest`, `prepareNextTurnWithContext`, `convertToLlm`, `guardEmptyLengthStream`, `chatGPTStream`, `nativeSubscriptionStream`).
- **Rust ports/bindings:** No official Rust port or FFI binding exists from Earendil Works. Community coding-agent rewrites (e.g., `nktkt/pi`) reimplement a subset of the coding CLI, not `pi-ai`'s 39-provider catalog, official vendor SDKs (`openai`, `@anthropic-ai/sdk`, `@google/genai`, `@aws-sdk/client-bedrock-runtime`), or native OAuth flows.
- **Runtime constraints:** Both packages declare `"engines": { "node": ">=22.19.0" }` and rely on Node built-ins (`node:http`, `node:crypto`, `node:stream`, `undici`, `http-proxy-agent`, AWS Smithy handlers, `gcp-metadata`, and dynamic ESM imports of `dist/providers/data/**/*` and `dist/auth/oauth/*`). Note that `pi-ai` also exports `./bun-oauth`, indicating partial Bun awareness upstream.

#### Options Weighed
1. **Option A — Thin Node.js sidecar over NDJSON JSON-RPC on stdio:** A small dedicated TS package (`sidecar/pi-host/`, ~500–800 LOC) runs under a bundled Node 22+ binary (or Node SEA + unpacked `node_modules/@earendil-works`) spawned as a child of the Rust process with stdin/stdout pipes.
2. **Option B — Bun compiled sidecar (`bun build --compile`) over NDJSON JSON-RPC on stdio:** Same `sidecar/pi-host/` TS code compiled into a single native binary (~60–85 MB) via Bun.
3. **Option C — Embedded JS runtime in Rust (`deno_core` or `rquickjs`):** Run `pi-ai` and `pi-agent-core` in-process via V8 (`deno_core`) or QuickJS-NG (`rquickjs`).

| Criterion | Option A: Node.js sidecar (stdio JSON-RPC) | Option B: Bun `--compile` sidecar (stdio JSON-RPC) | Option C: Embedded `deno_core` / `rquickjs` |
|---|---|---|---|
| **Compatibility with `pi-ai` 1.7.0** | **100%** (official target `node >= 22.19.0`; zero SDK patches) | High, but dynamic imports (`providers/data/**`, `auth/oauth/*`, `gcp-metadata`, AWS SDK) need careful bundler config & testing | **Broken out-of-the-box:** neither `deno_core` nor `rquickjs` includes `node:*` built-ins, CJS/ESM `node_modules` resolution, or TLS/proxy/AWS SDK support |
| **Maintenance & Pi upgrades** | `npm update` + smoke test | `npm update` + re-verify bundler asset tracing | High ongoing polyfill/shim burden on every Pi or vendor SDK bump |
| **Crash & memory isolation** | Sidecar crash does not crash GPUI; auto-restartable | Same as A | V8/QuickJS panic or OOM kills the whole desktop app |
| **Bundle size overhead** | ~45–65 MB compressed (Node binary + pruned `node_modules`) | ~60–85 MB single executable | `deno_core` adds ~40 MB + massive C++/V8 compile/link times; `rquickjs` small (~2 MB) but unusable with vendor SDKs |
| **Cold start & RPC latency** | ~120–250 ms once at app boot (long-lived process); <0.3 ms/frame | ~40–80 ms once at boot; <0.3 ms/frame | Instant, zero IPC |
| **Packaging complexity** | Ship Node binary + pruned `sidecar/` dir as bundle resource; sign Node binary on macOS | Single signed binary per OS | Single Rust binary (if it worked) |

**Recommendation: Option A (Node.js sidecar over NDJSON JSON-RPC on stdio), keeping the sidecar code Bun-compatible so Option B can be benchmarked as a packaging optimization later.** Option C is disqualified because `pi-ai`'s real value is its Node SDK ecosystem (`openai`, `@anthropic-ai/sdk`, `@google/genai`, `@aws-sdk/*`, `gcp-metadata`, proxy agents, OAuth), which breaks in bare `deno_core` and `rquickjs`. Option A guarantees zero subtle HTTP/TLS/SDK divergence from upstream Pi while isolating JS/V8 completely from the Rust desktop process.

#### TS vs. Rust Boundary

| Responsibility | Owner | Reason |
|---|---|---|
| `pi-ai` provider registry, 39-provider JSON catalog, `streamSimple`, `calculateCost`, `clampThinkingLevel`, `getSupportedThinkingLevels`, `transformMessages`, `normalizeContext` | **TS sidecar** | Core Pi functionality; fixed decision |
| `pi-agent-core` `Agent` turn loop (`prompt`/`continue`/`steer`/`abort`), `guardEmptyLengthStream`, `ToolCallIdUniquifier` (or in Rust on wire), `onProviderStreamEvent` | **TS sidecar** | Keeps Pi's exact turn-loop semantics, tool-call streaming, and steering queue intact |
| `chatGPTStream` & `nativeSubscriptionStream` + native OAuth (`github-copilot`, `xai`) + ChatGPT OAuth (`electron/chatgpt.cjs`) | **TS sidecar** (OAuth/token lease can also live in Rust; see below) | `nativeSubscriptionStream` directly invokes `provider.streamSimple` and `pi-ai`'s OAuth modules; keeping all Pi provider transports + `chatgptStream` in the sidecar keeps one clean provider boundary (while Rust owns the encrypted/0600 credential files on disk and hands leases over RPC, OR sidecar reads the `0600` files directly under `LH_AUTH_FILE`'s parent dir — recommend **Rust owns credential files + sends short-lived leases to sidecar** so the UI and Rust store remain the single disk owner) |
| Custom OpenAI-compatible provider registration (`openAICompletionsApi`) | **TS sidecar** (config synced from Rust) | Uses `pi-ai`'s `createProvider` + `openAICompletionsApi` |
| **Claude Code CLI bridge** (`src/agent/claude-code/*`) | **Rust** (recommended) *or* TS sidecar | In TS it only imports Pi *types* plus two trivial helpers (`parseStreamingJson`, `getCurrentTools`). Implementing the CLI spawner + local MCP tool bridge directly in Rust removes `@modelcontextprotocol/sdk` from the sidecar and gives native process-group supervision. *(Alternative: keep in sidecar for Phase 1 parity, port to Rust later — flagged in §5.)* |
| **All tools** (`probe`, `quiz`, `explain`, `ask_user_question`, `probe_done`, `plan_init`, `problem`, `conclude`, `send_to_user`, `read`, `ls`, `find`, `grep`, `web_search`, `fetch`, `show_image`, `visual`, `pdf_read`, `research`, `demo`, graph readers) | **Rust** | Tools execute locally in Rust with direct access to `lh-store`, `lh-media` (PDF/SVG/image), `lh-browser` (CDP), and sensitive-path guards; Pi calls Rust via `tool.execute` RPC |
| **Hooks & policy** (`convertToLlm`/`toLlmMessages`, `beforeToolCall` narration guard, `finishTurn` question/probe_done/problem stopper, `prepareNextTurnWithContext` side-chat injection, `prepareRequest` context-budget check) | **Rust** (policy) called synchronously/async over RPC by thin TS hook adapters | Keeps 100% of LearnHarness domain rules in Rust unit-testable crates (`lh-core`, `lh-agent`), while Pi still owns the loop mechanics |
| **Persistence, turn liveness, SSE/event replay & coalescing, compaction orchestration, jobs/delivery/recovery, extraction pipeline, graph store/layout, side-chat orchestration, worker-request concurrency gate, settings/keys/themes** | **Rust** | Zero Node/Next dependency; fast, deterministic, unit-testable in Rust |

#### Sidecar Wire Protocol Sketch (NDJSON JSON-RPC 2.0 over stdio)

Framing: newline-delimited UTF-8 JSON (`\n` terminated) on `stdin`/`stdout`; `stderr` reserved strictly for unstructured diagnostics forwarded to `tracing`. One long-lived sidecar process per app instance; all concurrent turns/subagents/streams multiplex by `run_id` / `stream_id`.

```rust
// Shared protocol types (exported to TS via `ts-rs` into sidecar/pi-host/src/protocol.generated.ts)

#[derive(Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RpcEnvelope {
    Request { id: u64, method: String, params: serde_json::Value },
    Response { id: u64, #[serde(flatten)] outcome: RpcOutcome },
    Notification { method: String, params: serde_json::Value },
}

#[derive(Serialize, Deserialize, TS)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum HostToSidecar {
    // Lifecycle & catalog
    Ping,
    SyncAuthEnv { env_overrides: BTreeMap<String, Option<String>> },
    CatalogList,
    CatalogSyncCustom { config: Option<CustomProviderConfig> },
    CatalogRefreshRemote,
    CostCalculate { provider: String, model_id: String, usage: UsageInput },
    ThinkingResolve { provider: String, model_id: String, requested: Option<ThinkingLevel> },

    // OAuth subscription flows (native Copilot/xAI via pi-ai)
    OAuthStart { provider_id: String, attempt_id: String },
    OAuthRespond { attempt_id: String, prompt_id: String, value: String },
    OAuthRefresh { provider_id: String, credential: serde_json::Value },
    OAuthCancel { attempt_id: String },

    // Managed Pi Agent run (prober, teacher, practice, subagents, plugin agents)
    AgentStart {
        run_id: String,
        session_id: String,
        model: ResolvedModelSpec,
        system_prompt: String,
        tools: Vec<ToolDeclaration>, // JSON Schema from Rust
        messages: Vec<serde_json::Value>,
        cache_retention: Option<CacheRetention>,
        steering_mode: SteeringMode, // "all"
        background: bool,
        hooks: EnabledHooks, // which callbacks to invoke back into Rust
        record_raw_provider_events: bool,
    },
    AgentSteer { run_id: String, messages: Vec<serde_json::Value> },
    AgentAbort { run_id: String },

    // Single-shot / custom-loop streams (side-chat, visual-maker, pdf-reader, compaction, plugin inference)
    StreamStart {
        stream_id: String,
        model: ResolvedModelSpec,
        context: serde_json::Value, // normalized TranscriptContext
        options: StreamStartOptions,
    },
    StreamAbort { stream_id: String },
}

#[derive(Serialize, Deserialize, TS)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SidecarToHostRequest {
    // Bidirectional callbacks invoked by Pi hooks during an Agent run
    ToolExecute { run_id: String, tool_call_id: String, tool_name: String, args: serde_json::Value },
    HookBeforeToolCall { run_id: String, tool_call_id: String, tool_name: String, args: serde_json::Value, assistant_message: serde_json::Value },
    HookConvertToLlm { run_id: String, messages: Vec<serde_json::Value> },
    HookPrepareNextTurn { run_id: String, messages: Vec<serde_json::Value> },
    HookPrepareRequest { run_id: String, messages: Vec<serde_json::Value> },
    HookFinishTurn { run_id: String, assistant_message: serde_json::Value, tool_results: Vec<serde_json::Value> },
    LeaseSubscriptionAuth { run_id: String, provider: String, model_id: String, background: bool },
    AcquireWorkerPermit { run_id: String }, // enforces process-global FIFO worker concurrency in Rust
}

#[derive(Serialize, Deserialize, TS)]
#[serde(tag = "method", content = "params", rename_all = "snake_case")]
pub enum SidecarToHostNotification {
    AgentEvent { run_id: String, event: serde_json::Value }, // slimmed AgentEvent (no duplicate assistantMessageEvent)
    AgentDone { run_id: String, final_messages: Vec<serde_json::Value>, aborted: bool, error: Option<String> },
    StreamEvent { stream_id: String, event: serde_json::Value },
    RawProviderEvent { run_id: String, payload: serde_json::Value },
    ReleaseWorkerPermit { run_id: String, permit_id: u64 },
}
```

**Backpressure & cancellation:** Rust maintains a `DashMap<String, RunHandle>` with bounded `tokio::sync::mpsc` channels per run. `AgentAbort` cancels both the Pi `AbortController` in TS and any in-flight `ToolExecute` `CancellationToken` in Rust. If the sidecar exits unexpectedly, Rust marks all active runs failed with a surfaced error (never silent empty settlement), preserves partial persisted state, and respawns the sidecar lazily on next request (with exponential backoff).

---

### 3.2 Decision 2: Backend Stack & Persistence Architecture

#### Options Weighed
1. **Option A — In-process Rust library only:** GPUI calls backend services directly via Rust traits/channels; no HTTP server exists.
2. **Option B — Separate local HTTP/SSE daemon (`axum`):** GPUI talks exclusively over `http://127.0.0.1:<port>` + SSE, mirroring today's Electron → Next server split.
3. **Option C — Hybrid: in-process service library (`lh-server`) + thin optional `axum` HTTP/SSE adapter (`lh-http`):** GPUI calls `lh-server` directly in-process; `lh-http` wraps the exact same `AppServices` for headless/CLI/LAN mode, black-box HTTP parity tests, and serving local assets/demo URLs/plugin endpoints if needed.

| Criterion | Option A: In-process library only | Option B: Local HTTP/SSE server only | Option C: Library core + thin `axum` adapter |
|---|---|---|---|
| **Desktop latency & simplicity** | Zero HTTP serialization, no port/secret/CORS plumbing | Serializes every event & chat JSON over loopback; requires `desktopAPISecret` | Same zero-overhead direct calls for GPUI |
| **Parity testing against existing 50 `app/api/` routes** | Cannot reuse HTTP route contracts/smoke tests directly | Full HTTP testability | Full HTTP black-box parity tests via `tower::ServiceExt::oneshot` (no bound sockets needed!) |
| **Headless / LAN / CLI / future plugin HTTP assets** | Unsupported | Supported | Supported via `learnharness-server` binary or optional embedded loopback listener |
| **Code duplication** | None | Forces UI to replicate HTTP client/SSE reconnect logic | None — `lh-http` is a thin (<2k LOC) transport layer over `lh-server` |

**Recommendation: Option C (In-process `lh-server` library + thin `axum` `lh-http` adapter).** The desktop app calls `AppServices` directly in Rust (streaming turn events via `tokio::sync::broadcast` / `mpsc` channels into GPUI entities without SSE framing or auth secrets). Simultaneously, `lh-http` exposes the 50-route REST/SSE surface over the exact same `AppServices`, enabling headless/LAN mode (`LH_ALLOWED_HOSTS` + origin checks preserved) and deterministic HTTP parity tests using `tower::ServiceExt::oneshot`.

#### Core Backend Crate Selections
| Concern | Crate (verified on crates.io) | Reason |
|---|---|---|
| Async runtime | `tokio` 1.54 | De facto standard; `axum`, `reqwest`, `chromiumoxide`, stdio child I/O, `CancellationToken` (`tokio-util`), `spawn_blocking` for CPU/file work |
| HTTP/SSE adapter | `axum` 0.8 + `tower-http` | Ergonomic extractors, first-class SSE (`axum::response::Sse`), in-memory `oneshot` testing, zero proc-macro overhead |
| HTTP client | `reqwest` 0.13 (`rustls`) | Web search adapters, page fetching, remote catalog, GitHub releases/plugin ZIPs, Deepgram STT token minting; `rustls` avoids OpenSSL cross-compile pain |
| Serialization | `serde` 1.0 + `serde_json` 1.0 | Exact JSON/JSONL byte-format compatibility (including preserving unknown keys via `#[serde(flatten)] extra: Map<String, Value>`) |
| Error handling | `thiserror` 2.0 (libs) + `anyhow` 1.0 (bins) | Typed domain errors map cleanly to HTTP status codes (`409`, `503`, `400`, `404`) and UI error banners |
| Logging / tracing | `tracing` 0.1 + `tracing-subscriber` 0.3 + `tracing-appender` | Structured span-based diagnostics per `chat_id`/`run_id`/`job_id`; non-blocking file appender to `<userData>/logs/main.log` (never dies on stdout `EPIPE`) |
| Concurrency primitives | `tokio::sync` (`Semaphore`, `Mutex`, `broadcast`, `watch`) + `parking_lot` | `Semaphore` implements the dynamic `workerRequestConcurrency` FIFO gate (with live permit resize wrapper); `broadcast` replaces `SERVER_EVENT_TYPES` bus |

#### Persistence & File I/O Model
- **Keep plain JSON/JSONL files and single-process ownership** to satisfy Priority #1 (zero migration: existing `LH_DATA_DIR` and `LH_AUTH_FILE` load unchanged).
- **Enforce single-owner safety** with an advisory lockfile (`<LH_DATA_DIR>/.lock`) using `std::fs::File::try_lock()` (stabilized in Rust 1.89) in addition to the OS single-instance lock, so a CLI/headless server and desktop app cannot corrupt the same profile.
- **Synchronous disk I/O behind per-store serialization:** Keep the `ChatStore`, `GraphStore`, `JobStore`, `SettingsStore`, `AuthStore`, `ThemeStore`, `PromptOverrideStore`, and `SourceOrganizationStore` traits synchronous at the storage layer (matching `src/core/ports.ts` semantics where read-modify-write sections like `updateSideChats` or `appendTurnUsage` are atomic with respect to other threads via an internal per-store `parking_lot::Mutex` or single-writer actor), invoked via `tokio::task::spawn_blocking` from async services so disk `fsync` never stalls Tokio worker threads or GPUI's 120fps render loop.
- **Exact atomic-write parity:** Port `src/store/atomic-write.ts` faithfully (`OpenOptions::new().create_new(true).write(true)` + Unix `mode` via `PermissionsExt::from_mode`, `file.sync_all()`, close, `std::fs::rename` with 100 ms backoff retry on Windows `ERROR_SHARING_VIOLATION`/`ERROR_ACCESS_DENIED`, explicit opt-in non-symlink in-place fallback).

---

### 3.3 Decision 3: Frontend Framework Sanity Check (GPUI + Embedded Web Content)

#### GPUI Current State (Verified December 2026)
- **Registry & fragmentation:**
  - Official upstream **`gpui` v0.2.2** (updated 2026-10-30, `https://github.com/zed-industries/zed`, **Apache-2.0**) is published on crates.io, though Zed's main `zed` repo still moves faster than crates.io releases.
  - **`gpui-ce` v0.3.0** (updated 2026-10-20, `https://github.com/gpui-ce/gpui-ce`, **Apache-2.0**) is an active community fork targeting standalone apps.
  - **`gpui-component` / `gpui-kit` v0.12.0** (updated 2026-11-30, `https://github.com/longbridge/gpui-kit`, **Apache-2.0**) provides shadcn-style widgets, Markdown/table/input/popover components, and **`gpui-webview` v0.12.0** (`wry` v0.57/0.58 wrapper) — **note:** `gpui-component` 0.12 currently pins `gpui-pre =0.3.15` and optional `gpui-fast ^0.1.20` (not stock `gpui 0.2.2`).
- **Platform support:** macOS (Metal, first-class), Windows (Win32 + DirectWrite + D3D, production in Zed), Linux (Wayland + X11 + Parley text shaping, production in Zed).
- **Known gaps & risks (verified against `zed-industries/zed` and `gpui-webview`):**
  1. **Accessibility:** AccessKit integration exists, but `gpui_linux` has active AT-SPI bugs (static text browse-mode gaps, X11 coordinate translation, cached views dropping focus/a11y nodes, clipped elements still reporting visible).
  2. **IME (CJK / dead-key composition):** Supported via platform native input layers, but Windows IME handling has required recurring fixes (backspace interception, pre-edit cleanup, RIME/Sogou edge cases).
  3. **Rich educational content:** GPUI has no native LaTeX/KaTeX math renderer, no Mermaid DAG renderer, no XYFlow graph canvas, and no embedded HTML/JS engine. Math, Mermaid, and the interactive knowledge graph must be rendered via native GPUI canvas/SVG (`resvg` or Typst/math layout engine *(verify)*) or webviews.
  4. **Embedded webviews (`gpui-webview` + `wry`):** Works by placing an OS native child view (`WKWebView` on macOS, `WebView2` on Windows, `WebKitGTK` on Linux) over a GPUI rect:
     - **macOS:** `WKWebView` supports `gpui-fast` layer compositing so GPUI popovers/menus/side-thread floaters render *above* the webview.
     - **Windows:** `WebView2` has airspace/z-order caveats where native child views can paint over GPUI overlays unless `WebView2` composition mode is used.
     - **Linux:** `WebKitGTK` embedding works reliably under **X11/XWayland**, while native **Wayland** subsurface embedding remains limited/fragile (notably relevant on Niri and other tiling Wayland compositor!).
     - **Scroll clipping:** Native OS child views are **not** clipped by GPUI's GPU scissor/scroll containers; inline demo cards inside a scrolling chat require either hiding/clamping the webview bounds during scroll, capturing a static screenshot thumbnail while scrolling, or opening interactive demos in a dedicated docked/split pane or modal sheet.

#### Frontend Alternatives Compared

| Criterion | Option A: GPUI (`gpui-kit` + `gpui-webview`) | Option B: Dioxus 0.7/0.8 (Desktop WebView / Blitz) | Option C: Tauri v2 + Web UI (React/Solid/Leptos) | Option D: Slint 1.19 / egui (`eframe` 0.38) |
|---|---|---|---|---|
| **License compatibility (AGPL-3.0)** | Apache-2.0 (fully compatible) | MIT/Apache-2.0 (fully compatible) | MIT/Apache-2.0 (fully compatible) | Slint: GPL-3.0-only (compatible via AGPL §13) or commercial; egui: MIT/Apache-2.0 |
| **Pure-Rust UI (goal #3)** | **Yes** (except `wry` strictly for untrusted HTML demos) | Yes (`rsx!` in Rust, rendered in OS WebView via `wry` today; Blitz native renderer still maturing *(verify)*) | No (JS/TS or Rust-WASM in OS WebView) | Yes (Slint uses `.slint` DSL; egui is immediate-mode Rust) |
| **Interactive HTML demos & Plugin UIs** | Hardest: `gpui-webview` (`wry`) airspace/clipping & Wayland caveats; existing DOM plugins need webview host or API v2 | Easy: already inside WebView (sandboxed `<iframe>` works identically to today) | **Trivial:** sandboxed `<iframe>`, existing CSS themes, KaTeX, Mermaid, XYFlow, and API v1 DOM plugins work almost verbatim | Hardest: no native webview integration (`wry` manual wiring); poor rich-text/math ergonomics |
| **Math (KaTeX/Temml), Markdown, Graph Canvas** | Must build/integrate native renderers (e.g. `resvg`/custom GPUI canvas for graph + math rasterizer/Typst) | Reuse web KaTeX/Temml + SVG/Canvas | Reuse existing web stack | High custom rendering effort |
| **Performance & Memory (2-core / 16 GB laptop)** | **Best:** native GPU 120fps, ~40–80 MB RAM, instant startup | Medium (~100–180 MB OS WebView, no bundled Chromium) | Medium (~100–180 MB OS WebView, ~5x lighter than Electron) | **Best** (~30–60 MB RAM), but egui looks non-native and lacks IME/a11y polish |
| **Compile times (2-core laptop)** | Heavy (~3–6 min clean, manageable when isolated in `lh-app`) | Medium-Heavy | Light for Rust core; fast frontend HMR | Medium |

**Viability Verdict & Recommendation:**
- **GPUI is viable for the core LearnHarness desktop UI**, *provided* the owner accepts three concrete engineering tradeoffs:
  1. Pin to **`gpui-kit` (`gpui-component` + `gpui-webview` v0.12)** rather than raw `gpui` to avoid rebuilding text inputs, menus, dialogs, scrollbars, and `wry` wiring from scratch (accepting the `gpui-pre`/`gpui-fast` fork dependency until upstream `gpui` absorbs them).
  2. Host **interactive HTML demos** in a dedicated docked/split or modal `wry` pane (or thumbnail-in-scroll + click-to-interact `wry` pane) rather than live scrolling native child views, avoiding GPUI scroll-clipping and Windows/Wayland airspace bugs.
  3. **Defer community JS/DOM plugins (API v1)** as Priority #4 permits — porting the 4 core plugins (Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks) as native Rust/GPUI modules, and deciding later whether community plugins run in a `wry` host or a new native/WASM Plugin API v2.
- **Sanity-check warning:** If 100% parity with API v1 DOM plugins, KaTeX/Temml streaming math, Mermaid plans, inline sandboxed iframes, and screen-reader accessibility on Linux Wayland is required in v1 without months of custom GPUI widget engineering, **Tauri v2 (with a Rust backend replacing Next.js/Electron)** or **Dioxus Desktop** delivers ~80% of the memory/speed win over Electron at a fraction of the UI risk. Flagged explicitly in §5 for owner sign-off.

---

### 3.4 Decision 4: Process Model & Desktop Concerns

#### Proposed Process Topology

```mermaid
flowchart LR
    UI["Rust Desktop App (GPUI + lh-server + lh-store)"]
    HTTP["Optional axum HTTP/SSE (lh-http, headless/tests)"]
    PI["Pi Sidecar (Node.js + pi-agent-core + pi-ai)"]
    CC["Claude Code CLI (on-demand, optional)"]
    CDP["System Chrome / Chromium (on-demand CDP, demos only)"]
    WV["Embedded WebView (wry, interactive demo pane)"]

    UI <-->|"In-process Rust calls & tokio channels"| HTTP
    UI <-->|"NDJSON JSON-RPC over stdio"| PI
    UI <-->|"stream-json stdio + local MCP"| CC
    UI <-->|"CDP over loopback WS"| CDP
    UI ---|"OS child view + IPC"| WV
```

- **Default desktop run:** 1 Rust process (`learnharness`) + 1 long-lived Node sidecar (`pi-host`). Zero Next.js, zero Electron, zero bundled Chromium.
- **Single-instance lock:** OS-native single-instance IPC (Unix domain socket in `$XDG_RUNTIME_DIR` / `~/Library/Caches` or Windows named mutex) + advisory `File::try_lock()` on `<LH_DATA_DIR>/.lock`.

#### Packaging & Auto-Update

| Option | Formats | Signing / Notarization | Auto-Update | Verdict |
|---|---|---|---|---|
| **A. `cargo-packager` v0.11.8 + `cargo-packager-updater` v0.2.3** | macOS `.app`/`.dmg`, Windows NSIS `.exe` / `.msi`, Linux `.AppImage` & `.deb` | Native macOS codesign + notarization support; NSIS unsigned/signed | Built-in Ed25519-signed JSON feed updater over GitHub Releases | **Recommended** |
| **B. `cargo-dist`** | Tarballs, shell/PS1 installers, Homebrew/Winget | Manual CI scripts for `.app`/`.dmg`/notarization | No turnkey GUI app-bundle updater | Better for CLIs, weak for GUI desktop installers |
| **C. Custom `xtask` + OS tools (`create-dmg`, `makensis`, `appimagetool`, `cargo-deb`)** | Full control over all 4 formats | Manual scripts (`codesign`, `notarytool`, `stapler`) | Must write custom updater + Sparkle/NSIS/AppImage swap | High maintenance; only use if `cargo-packager` blocks a specific edge case |

- **Recommendation:** Use **`cargo-packager` + `cargo-packager-updater`** with thin `xtask` pre/post hooks for:
  - macOS: Xcode 26+ `actool` compilation of `build/icon.icon` + `icon.icns` fallback (mirroring `scripts/after-pack.cjs`), `NSMicrophoneUsageDescription` in `Info.plist`, signing the bundled Node sidecar binary & `libpdfium.dylib` with hardened runtime entitlements before notarizing.
  - Linux AppImage: preserve the exact atomic `$XDG_DATA_HOME/applications/*.desktop` `Exec`/`TryExec` repointing logic from [`electron/desktop-entry.cjs`](../learnharness/electron/desktop-entry.cjs) inside the Rust updater hook before relaunch.
  - Release verification: port [`scripts/verify-release.ts`](../learnharness/scripts/verify-release.ts) to `cargo xtask verify-release` to validate draft tag, asset counts, and signed feed manifests.

#### Credential Storage
- **Options:** (A) Preserve `auth.json` (`0600`) + `*-credentials.json` (`0600`) atomic files; (B) Migrate to OS keychain via `keyring` v4.2.0; (C) Hybrid (preserve files by default, optional OS keychain backend later).
- **Recommendation: Option A (with Option C trait seam).** Today's product contract explicitly guarantees zero-migration `auth.json` (`LH_AUTH_FILE`), hand-editability, env-var precedence, and *no* OS credential-store prompts ([`electron/chatgpt.cjs:57`](../learnharness/electron/chatgpt.cjs:57), [`src/store/auth.ts:1-16`](../learnharness/src/store/auth.ts:1)). Keeping `AuthStore` as a trait lets `keyring` be added later as an opt-in without breaking existing user data directories.

#### Demo Verification Browser Helper (Replacing Electron `--browser-service`)
Without Electron, the app no longer ships a bundled 200 MB Chromium binary.

| Option | Pros | Cons |
|---|---|---|
| **A. System Chrome/Chromium/Edge via CDP (`chromiumoxide` v0.9.1)** | Zero bundle bloat; 100% parity with `runDemoOnPage` (`about:blank`, CDP `Fetch.enable` request scheme filter, `consoleErrors`, `pageErrors`, `failedRequests`, `Runtime.evaluate` probe); matches existing `CHROME_PATH` fallback | Requires Chrome/Chromium/Edge installed on user's machine (clear error if absent) |
| **B. Offscreen `wry` WebView** | Zero external browser install; uses OS WKWebView / WebView2 / WebKitGTK | Cannot reliably mirror CDP `requestfailed` / network interception uniformly across all 3 OS engines; requires GUI main-thread lifecycle on macOS/Linux |
| **C. Optional on-demand Chrome-for-Testing download** | Works on Chrome-less machines without bloating base installer | Adds ~150 MB download/cache UX and security-update maintenance |

**Recommendation: Option A (`chromiumoxide` over system Chrome/Chromium/Edge with `CHROME_PATH` override) as primary**, with a clean `DemoVerifier` trait so Option C (one-click "Download headless browser" in Settings) or Option B can be added if users without Chrome hit friction. Note: to avoid compiling all of `chromiumoxide`'s huge generated CDP schema on weak laptops, a thin ~300 LOC custom CDP client over `tokio-tungstenite` implementing only the 5 CDP domains LearnHarness uses (`Target`, `Page`, `Fetch`, `Runtime`, `Log`) is an attractive compile-time optimization.

#### Native PDF Rendering & Text Extraction (Replacing `pdfjs-dist` + `@napi-rs/canvas`)

| Option | Rendering Quality | Text Extraction & Search | Bundle / Build Impact | License |
|---|---|---|---|---|
| **A. `pdfium-render` v0.9.6** (Google PDFium C++ lib) | **Best** (Chromium's engine; handles scanned/JBIG2/complex math/encrypted/malformed PDFs, rotation, exact crop) | **Best** (char/line bounding boxes → faithful `pdf-markdown` conversion) | Must bundle prebuilt `libpdfium` (~10–20 MB per OS/arch) & sign on macOS | MIT/Apache-2.0 (PDFium: Apache-2.0/BSD) |
| **B. `hayro` v0.9.0** (pure Rust) + `hayro-syntax` / `unpdf` | Very good (tested against 1,600+ pdf.js/PDFBox PDFs), pure Rust CPU rasterizer | `hayro` is a renderer/interpreter; structured Markdown text extraction needs custom layout code on top of `hayro-interpret` *(verify)* | **Zero** C/C++ deps or dynamic libs; fast cross-compile | Apache-2.0/MIT |
| **C. MuPDF (`mupdf` FFI)** | Excellent, tiny (~2 MB) | Excellent | C build / FFI complexity; AGPL-3.0 (compatible with LearnHarness AGPL-3.0) | AGPL-3.0 |

**Recommendation: Option A (`pdfium-render` v0.9.6 with dynamically loaded bundled `libpdfium`)** for v1 parity. LearnHarness's `pdf-reader` and `pdf-figure` tools operate on real-world academic lecture slides, textbooks, LaTeX math PDFs, and JBIG2 scans where PDFium's battle-tested parser, font fallback, rotation, crop geometry (`MAX_PDF_CANVAS_PIXELS = 16_000_000`, `MAX_PDF_CANVAS_SIDE = 8192`), and text extraction match or exceed `pdfjs + Skia`. Keep PDF behind a `PdfEngine` trait so `hayro` can replace it once pure-Rust text layout reaches parity.

#### SVG Rasterizing & Image Processing
- **SVG (`resvg` v0.50.0):** Direct native Rust dependency — LearnHarness *already* uses `@resvg/resvg-js`, which is N-API bindings to this exact Rust crate. Use `usvg` + `resvg` + `tiny-skia` + `fontdb` (`load_system_fonts()`), preserving the 2 ordinary-figure repairs (`xmlns`, `&nbsp;`), strict annotation mode, `#ffffff` fill, and single-IDAT PNG canonicalization (`providerSafePng`). Zero browser fallback.
- **Image processing (`image` v0.25.10 + `fast_image_resize` v6.2.0 + `kamadak-exif` v0.6.2):** Replaces `@silvia-odwyer/photon-node` (WASM) with native SIMD-accelerated Rust (note: `photon-rs` 0.3.3 hasn't updated since May 2025, whereas `image` + `fast_image_resize` are actively maintained and faster). Runs on `tokio::task::spawn_blocking` with cooperative cancellation checks, implementing the exact header-only pre-decode guard (`25 MiB` / `16 MP` / `8192 px`), EXIF orientation bake + metadata strip, Lanczos3 resize, PNG → JPEG `[q, 85, 70, 55, 40]` → `0.75x` shrink loop, and SHA-256 snapshot hashing.

---

### 3.5 Decision 5: Cargo Workspace Layout & AI-Native DevX

#### Workspace Crate Map & Dependency Law

Mirrors [`eslint.config.mjs`](../learnharness/eslint.config.mjs) and [`docs/architecture.md`](../learnharness/docs/architecture.md) — enforced structurally by Cargo's acyclic crate graph (illegal imports fail to compile!):

```mermaid
flowchart TD
    CORE["lh-core (pure types, view/graph/compaction/settings, storage traits)"]
    PROTO["lh-pi-protocol (RPC wire types + ts-rs export)"]
    STORE["lh-store (JSON/JSONL/atomic-write/auth adapters)"]
    MEDIA["lh-media (pdfium, resvg, image resize, EXIF)"]
    BROWSER["lh-browser (CDP demo verifier)"]
    PI["lh-pi-client (Node sidecar supervisor + JSON-RPC client)"]
    AGENT["lh-agent (prompts, tools, subagents, narration guard, Claude Code)"]
    SERVER["lh-server (composition root, turns, jobs, extraction, side-chat, events)"]
    HTTP["lh-http (thin axum REST/SSE adapter + desktop/origin guards)"]
    APP["lh-app (GPUI desktop binary + wry demo webview + updater)"]
    CLI["lh-server-bin (headless HTTP server binary)"]
    XTASK["xtask (build, sidecar bundle, ts-gen, verify-release)"]

    STORE --> CORE
    PI --> PROTO
    PI --> CORE
    AGENT --> CORE
    AGENT --> MEDIA
    AGENT --> BROWSER
    AGENT --> PROTO
    SERVER --> CORE
    SERVER --> STORE
    SERVER --> AGENT
    SERVER --> PI
    SERVER --> MEDIA
    HTTP --> CORE
    HTTP --> SERVER
    APP --> CORE
    APP --> SERVER
    APP --> HTTP
    CLI --> SERVER
    CLI --> HTTP
```

| Crate | One-line purpose | Forbidden dependencies (enforced by Cargo + `cargo-deny`) |
|---|---|---|
| `lh-core` | Pure domain contracts (`ChatRecord`, `LhMessage`, `GraphNode`/`Chain`, `UserSettings`, `Theme`), pure algorithms (`toLlmMessages`, `projectView`, `graphSnapshot`, `coverage`, `compaction`, `argument-heal`, `layout`), and storage port traits (`ChatStore`, `GraphStore`, `JobStore`, `AuthStore`, etc.) | No `tokio`, `reqwest`, `std::fs` I/O, `lh-store`, `lh-agent`, `lh-server`, `gpui` |
| `lh-pi-protocol` | Serializable JSON-RPC envelopes, Pi message/event DTOs, and `#[derive(TS)]` bindings exported to `sidecar/pi-host/` | Pure types only (`serde`, `serde_json`, `ts-rs`) |
| `lh-store` | Filesystem adapters implementing `lh-core` ports: atomic temp-rename writes, `chats/`, `jobs/`, `graph/*.jsonl`, `settings.json`, `auth.json` (`0600`), `themes/`, `prompts/`, advisory `.lock` | Never imports `lh-agent`, `lh-server`, `lh-http`, `gpui` |
| `lh-media` | Native PDF info/markdown/render (`pdfium-render`), SVG rasterizer (`resvg`), image header guard & Lanczos3/EXIF normalization (`image` + `fast_image_resize` + `kamadak-exif`), `providerSafePng` | No agent/server/UI deps |
| `lh-browser` | Isolated demo verifier via system Chrome/Chromium/Edge CDP + `DemoVerifier` trait + fake test double | No agent/server/UI deps |
| `lh-pi-client` | Spawns/supervises `sidecar/pi-host`, NDJSON stdio transport, bidirectional RPC dispatch, crash recovery | No `lh-store` or `lh-server` |
| `lh-agent` | Prompt composition & overrides, all builtin tools, `fs-shared` sensitive-path guard, narration guard, subagent runners (`researcher`, `demo-builder`, `visual-maker`, `pdf-reader`, `extraction`), worker request FIFO gate, Claude Code CLI bridge | Never imports `lh-store` or `lh-server` (receives ports via traits/closures, matching `eslint.config.mjs`) |
| `lh-server` | Composition root (`AppServices`), per-chat turn liveness/runs/replay/coalescing, job delivery & restart recovery, side-chat service, extraction & source-deletion orchestration, event bus, key/subscription lease manager | Never imports `axum` or `gpui` |
| `lh-http` | Thin `axum` router implementing all 50 `/api/**` routes, SSE streams, `desktop-access` & `LH_ALLOWED_HOSTS` guards | Only imports `lh-core` and `lh-server` (mirrors `app/` barrel rule!) |
| `lh-app` | Native GPUI desktop app (`gpui-kit` + `gpui-webview`), single-instance IPC, native menus/zoom/chrome, `cargo-packager-updater`, `.desktop` repointing | Consumes `lh-core` + `lh-server` (plus optional `lh-http` for local plugin/asset serving) |
| `lh-server-bin` | Standalone headless/LAN HTTP server binary (`learnharness-server`) | Thin `main.rs` over `lh-server` + `lh-http` |
| `xtask` | Workspace automation (`ts-export`, `stage-sidecar`, `package`, `verify-release`, `check-boundaries`) | Dev-only |
| `sidecar/pi-host/` | Minimal TS Node package hosting `@earendil-works/pi-agent-core` + `@earendil-works/pi-ai` over stdio NDJSON | Zero LearnHarness business logic |

#### AI-Native DevX & Tooling
- **Task runner:** **`just`** (`Justfile`) for human/agent single-command ergonomics (`just check`, `just test-core`, `just test-all`, `just ts-bindings`, `just dev-headless`, `just dev-desktop`) backed by `cargo xtask` for complex cross-platform build/release logic.
- **Test runner:** **`cargo-nextest` v0.9.152** — process-per-test isolation (critical because tests mutate scratch `LH_DATA_DIR`/`LH_AUTH_FILE` and env vars!), ~2–3x faster parallel execution, JUnit/JSON output for AI agents, and clean `--filter` targeting.
- **Snapshot & golden tests:** **`insta` v1.49.0** for deterministic view projections (`projectView`), prompt compositions, Mermaid plans, and graph snapshots; dedicated `lh-store` golden fixture suite reading the existing [`learnharness/tests/fixtures/golden-data/`](../learnharness/tests/fixtures/golden-data/) corpus unchanged.
- **Rust → TS type generation (`ts-rs` vs `specta`):**
  - `ts-rs` v12.0.1 (MIT, stable, lightweight derive macro) vs `specta` v2.0.0-rc.28 (MIT, still RC, full RPC reflection graph for `rspc`/`tauri-specta`).
  - **Recommendation: `ts-rs` v12.0.1.** We only need clean `.ts` types for `lh-pi-protocol` (not an RPC framework); `ts-rs` is stable, compiles fast, and integrates as a deterministic `cargo test -p lh-pi-protocol export_bindings` + CI `git diff --exit-code` drift check.
- **Architecture & license linting:** `cargo-deny` v0.22.3 (enforces license allowlist compatible with AGPL-3.0, bans duplicate/unwanted crates, and enforces crate-graph rules) + `clippy` with workspace lints (`unwrap_used = "warn"` in lib crates).

#### Keeping Compile Times Fast on a Weak Laptop (2 Cores, 16 GB RAM) + Codespaces
1. **Strict GUI decoupling:** `lh-core`, `lh-pi-protocol`, `lh-store`, `lh-media`, `lh-browser`, `lh-pi-client`, `lh-agent`, `lh-server`, and `lh-http` have **zero** GPUI/GPU/WebView dependencies. 85%+ of backend/agent/storage work runs with:
   ```sh
   cargo nextest run --workspace --exclude lh-app
   ```
   keeping incremental check/test cycles to a few seconds even on 2 cores / 16 GB RAM.
2. **Linker & cache:** `.cargo/config.toml` uses `mold` on Linux (`lld` on macOS/Windows) and `RUSTC_WRAPPER=sccache` when available (with GitHub Actions cache in CI and persistent cache in Codespaces).
3. **Dev profile optimization:**
   ```toml
   [profile.dev]
   debug = "line-tables-only" # cuts linker RAM & binary size drastically on 16 GB laptop
   split-debuginfo = "unpacked" # faster incremental link on macOS/Linux

   [profile.dev.package."*"]
   opt-level = 2 # fast resvg/image/pdfium in tests, compiled once and cached
   ```
4. **Workspace feature unification (`cargo-hakari` v0.9.39):** Maintains a `workspace-hack` crate so `serde`/`tokio`/`reqwest` aren't recompiled multiple times when switching between `-p lh-core`, `-p lh-http`, and `-p lh-app`.
5. **Codespaces devcontainer:** Ship `.devcontainer/devcontainer.json` (8-core/16-core Linux machine) pre-baked with Rust stable, `mold`, `sccache`, `cargo-nextest`, `just`, Node 22/26, `libwebkit2gtk-4.1-dev`, and `xvfb` for heavy `lh-app` builds and full-suite runs.
6. **CI Matrix:**
   - `quality` (`ubuntu-24.04`): `cargo fmt --check`, `cargo clippy --workspace --exclude lh-app`, `cargo nextest run --workspace --exclude lh-app`, `ts-rs` drift check, `cargo deny check`, sidecar `npm test` + `tsc --noEmit`.
   - `desktop` (`macos-15`/`macos-26` arm64, `windows-2025` x64, `ubuntu-24.04` x64): full workspace build including `lh-app`, native `lh-media` (PDFium + resvg + image) & `lh-browser` (CDP) tests, packaged smoke test (`xtask smoke-packaged`).
   - `release` (on `v<version>` tags or manual rehearsal dispatch): `cargo-packager` + macOS signing/notarization + `xtask verify-release` draft gate.

---

## 4. Risks and Hard Parts

1. **GPUI crate fragmentation & platform edge cases:** `gpui` (0.2.2), `gpui-ce` (0.3.0), and `gpui-kit`/`gpui-component` (pinning `gpui-pre =0.3.15` + `gpui-fast`) are not drop-in compatible. Tracking `gpui-kit` buys widgets + `wry` webviews immediately, but ties upgrade cadence to Longbridge's fork. Linux Wayland `wry` child-view embedding (notably on Niri) and `gpui_linux` AccessKit AT-SPI gaps are active upstream rough edges.
2. **Interactive demos & DOM plugins in a non-browser UI:** Demos expect an inline auto-resizing sandboxed HTML/JS viewport; native OS webviews (`wry`) cannot be GPU-clipped inside GPUI scroll containers. API v1 community plugins mount arbitrary DOM/CSS directly into the app page (`HTMLElement`), which has no native GPUI equivalent without hosting plugin views in webviews or introducing a breaking Plugin API v2.
3. **Bidirectional Pi sidecar re-entrancy & cancellation:** A single foreground turn can invoke parallel tool calls (`ToolExecute`), trigger `beforeToolCall`, `prepareRequest`, `prepareNextTurnWithContext`, `finishTurn`, and receive mid-turn `AgentSteer` job deliveries *while* background subagents run concurrently on the same sidecar. Stale RPC replies after abort, deadlock if the sidecar blocks waiting on a Rust callback while Rust waits on a sidecar notification, and memory spikes from full-snapshot `message_update` frames require strict async multiplexing and slimming (`message` only, never `assistantMessageEvent`) *inside* the sidecar before writing to stdout.
4. **Removing Electron's bundled Chromium for demo verification:** Today, packaged LearnHarness guarantees zero-install demo verification by spawning itself with `--browser-service`. Removing Electron means users without Chrome/Chromium/Edge installed will hit a clear unavailable error on `demo` jobs unless an offscreen `wry` verifier or optional browser download is provided.
5. **macOS notarization of bundled sidecar + PDFium:** Hardened runtime notarization requires signing *every* embedded Mach-O binary (`node` sidecar binary, `libpdfium.dylib`, any native `.node` addons if present — note: moving `resvg`, `photon`, and `@napi-rs/canvas` to Rust eliminates *all* native `.node` addons from the Node sidecar!).
6. **Streaming math (KaTeX/Temml) & Mermaid DAGs in GPUI:** Rendering streaming LaTeX equations and interactive Mermaid plans natively in GPUI with zero visual regression is non-trivial compared to HTML/CSS; `06-ui-design.md` must choose between native math layout, SVG rasterization (`resvg` + Typst/math engine), or webview islands.

---

## 5. Open Questions for the Owner

1. **Frontend commitment (GPUI vs. Tauri v2 / Dioxus fallback):** Given GPUI's crate fragmentation (`gpui` vs `gpui-ce` vs `gpui-kit`), Linux Wayland `wry` limitations, and the cost of reimplementing Markdown+KaTeX+Mermaid+XYFlow+DOM plugins natively, do you want to commit to **GPUI (`gpui-kit` + `gpui-webview` in a dedicated demo pane)**, or evaluate **Tauri v2 / Dioxus** for faster parity?
2. **Community & Core Plugins strategy:** Should the 4 core plugins (Flashcards, Coding Questions, Drawing Pad, Rich Code Blocks) be ported as built-in Rust/GPUI features while community plugins (API v1) are deferred to a later milestone (and if revived later, run inside `wry` webviews or redesigned as Plugin API v2)?
3. **Demo verification without Electron:** Is requiring system Chrome/Chromium/Edge (`CHROME_PATH` + auto-detect over CDP) acceptable for the `demo` subagent, or do you want an on-demand Chrome-for-Testing downloader or an offscreen `wry` verifier?
4. **PDF engine (`pdfium-render` vs. pure-Rust `hayro`):** Are you comfortable bundling prebuilt `libpdfium` (~10–20 MB per OS) for bulletproof rendering + text extraction parity, or do you prefer pure-Rust `hayro` (zero C++ binaries, higher risk on malformed/math/scanned PDFs and custom Markdown extraction)?
5. **Pi sidecar runtime (Node.js vs. Bun `--compile`):** Confirm starting with bundled **Node.js** (100% official Pi target, zero bundler surprises) and only switching to `bun build --compile` if an early smoke spike proves all 39 providers + Bedrock + OAuth dynamic imports pass cleanly.
6. **Claude Code CLI bridge location:** Port `src/agent/claude-code/*` directly to Rust (`lh-agent`) in v1, or leave it inside the TS Pi sidecar initially to minimize Phase 1 risk?
7. **Windows signing & Linux packaging:** Keep Windows NSIS unsigned (as today in `electron-builder.yml`) and keep both Linux AppImage + `.deb` via `cargo-packager`?

---

## 6. Parity Tests

### Existing Reference Tests Covering This Area (`learnharness/tests/` & `scripts/`)
- **Pi engine, model catalog, pricing & provider streams:** `model-catalog.test.ts`, `remote-model-catalog.test.ts`, `openrouter-free-models.test.ts`, `models-settings-repair.test.ts`, `worker-request-admission.test.ts`, `worker-admission-integration.test.ts`, `scripts/smoke-provider-runtime.mjs`.
- **Subscriptions & Claude Code bridges:** `chatgpt-auth.test.ts`, `chatgpt-background.test.ts`, `chatgpt-catalog.test.ts`, `chatgpt-file-store.test.ts`, `chatgpt-request-cycle.test.ts`, `chatgpt-stream.test.ts`, `chatgpt-usage.test.ts`, `subscription-auth.test.ts`, `subscription-background.test.ts`, `subscription-stream.test.ts`, `web-subscriptions.test.ts`, `claude-code-*.test.ts` (13 files), `scripts/smoke-web-subscriptions.mjs`.
- **Storage atomicity, auth & golden compatibility:** `atomic-write.test.ts`, `store-writes-atomic.test.ts`, `auth-store.test.ts`, `auth-keys.test.ts`, `auth-provider-keys.test.ts`, `server-keys.test.ts`, `golden-fixtures.test.ts`.
- **Desktop shell, API access, packaging & updater:** `desktop-api.test.ts`, `browser-api-access.test.ts`, `desktop-dev-startup.test.ts`, `desktop-entry.test.ts`, `desktop-payload.test.ts`, `desktop-platform.test.ts`, `server-title-guard.test.ts`, `scripts/smoke-server.mjs`, `scripts/verify-release.ts`.
- **Media, PDF, SVG & browser helper:** `pdf-native-render.test.ts`, `pdf-ops.test.ts`, `pdf-markdown.test.ts`, `pdf-conversion-cancellation.test.ts`, `pdf-path-check.test.ts`, `pdf-reader.test.ts`, `svg-native-render.test.ts`, `image-processing.test.ts`, `learner-image-snapshots.test.ts`, `learner-image-smoke-lifetime.test.ts`, `browser-service.test.ts`, `browser-service-lifetime.test.ts`, `browser-service-readiness.test.ts`, `scripts/smoke-demo-runtime.mjs`, `scripts/smoke-image-runtime.mjs`.

### New Black-Box Parity Tests Required for the Rust Port
1. **Pi sidecar protocol & fault-injection suite (`lh-pi-client`):** round-trip `AgentStart` → `ToolExecute` + all 5 hooks (`beforeToolCall`, `convertToLlm`, `prepareNextTurn`, `prepareRequest`, `finishTurn`) → `AgentSteer` → `AgentAbort` against a fake-provider Pi sidecar; kill sidecar mid-turn (`SIGKILL`) and assert surfaced error, zero silent empty settlement, liveness release, and clean respawn.
2. **Type-generation drift test (`lh-pi-protocol`):** regenerate TS types via `ts-rs` and assert `sidecar/pi-host/src/protocol.generated.ts` matches committed file and passes `tsc --noEmit`.
3. **Golden-data read/write byte compatibility (`lh-store`):** load `learnharness/tests/fixtures/golden-data/` into `lh-store`, verify parsed records + unknown-field preservation on round-trip, and verify `File::try_lock()` rejects a concurrent second process on the same `LH_DATA_DIR`.
4. **HTTP parity harness (`lh-http`):** drive all 50 `/api/**` routes via `tower::ServiceExt::oneshot` against fake `PiClient` + scratch `LH_DATA_DIR`, asserting status codes (`200`, `202`, `400`, `404`, `409`, `503`), `LH_ALLOWED_HOSTS` / same-origin checks, and SSE `TurnWireEvent` framing.
5. **Native media equivalence (`lh-media`):** verify PDFium page-count/crop/rotation/markdown output, `resvg` SVG repairs + single-IDAT PNG (`providerSafePng`), and `image`+`fast_image_resize` EXIF/budget bounds (`25 MiB`/`16 MP`/`8192 px`, `<1 MiB` snapshot, `<4.5 MiB` model resize) on synthetic fixtures.
6. **CDP demo verifier isolation test (`lh-browser`):** verify `file://` requests are aborted, `console.error` / uncaught exceptions / failed requests populate `DemoRunResult`, `probe` evaluates, and target resets to `about:blank` (or kills helper on cleanup timeout).
7. **Packaged artifact smoke (`xtask smoke-packaged`):** on all 3 CI OSes, launch the packaged bundle with scratch `LH_DATA_DIR`/`LH_AUTH_FILE`, confirm sidecar boot + provider catalog load + PDF/SVG/image paths + clean shutdown with zero orphan child processes.
