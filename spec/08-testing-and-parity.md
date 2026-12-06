# 08 Testing and parity

Status: draft (section 08). Owner: the spec team. Read-only analysis of `learnharness/`. Nothing was run: `node_modules` is not installed, and the laptop is weak. Items marked *(verify)* were not checked against a running system.

## 1. Scope

**Covers:**
- How the TypeScript test suite runs today (commands, CI, fixtures, fakes).
- A full inventory of the 460 test files in `learnharness/tests/`, grouped by area.
- A class for each group: portable black-box (A), logic rewritten 1:1 (B), React/UI needs a GPUI equivalent (C), Electron/Next-specific, retired (D).
- A parity strategy: shared fixture corpus, scripted fake provider, differential runs, the TS app as oracle, and a coverage tracker.
- Risks and open questions.

**Leaves to other sections:**
- On-disk formats, versions, ports, settings, auth: `01-data-and-storage.md`. Golden fixtures are listed here only as test inputs.
- Turn lifecycle, SSE, and the full HTTP API list: `03-turns-streaming-and-recovery.md`. The HTTP cases here point to that list.
- Pi boundary and process model: `07-architecture.md`. The fake-provider design depends on it (open question Q1).
- Plugin host API: `05-plugins-and-themes.md`.
- Screens and interactions: `06-ui-design.md`.

**Counting note.** The brief says about 467 files in `tests/`. The real numbers are:
- 460 test files (306 `*.test.ts`, 154 `*.test.tsx`).
- 502 files in `tests/` in total. The other 42 are helpers (`tests/helpers/` 7, top-level helpers 4), fixtures (26), and Python skill tests (5). *(verify with `find tests -type f | wc -l`)*
- Test case count: 4,824 by a regex over `test(` / `it(` lines. This is a lower bound. Titles generated in `for` loops (for example `for (const p of ...) test(...)`) are not counted. Treat it as "about 5,000" *(verify)*.

---

## 2. Current behavior inventory

### 2.1 How the suite runs today

| Check | Command (source) | What it does |
|---|---|---|
| Unit and integration tests | `NODE_ENV=test tsx --test tests/*.test.ts tests/*.test.tsx` (`package.json` script `test`) | Runs every top-level test file with Node's built-in runner via `tsx`. No Jest or Vitest. No separate test config file. |
| Typecheck | `tsc --noEmit` (`typecheck`) | `tsconfig.json`: `strict`, `noUncheckedIndexedAccess`, `verbatimModuleSyntax`. Includes `**/*.ts(x)`, so test files are typechecked too. |
| Lint | `eslint .` (`lint`) | `eslint.config.mjs` restricts imports in `src/`. `tests/` and `scripts/` are unrestricted (`eslint.config.mjs:19`). |
| Skill readers | `python3 -B -m unittest discover -s tests/skills -v` | Only in CI. Four Python test files. No app runtime and no network. |
| Smoke gates | `scripts/smoke-*.mjs` (13 files), `build-server.mjs`, `smoke-server.mjs --electron` | Not part of `npm test`. Need a fresh build. Some need local Chrome. `docs/development.md:121-131` lists them. |

Where it runs:
- `.github/workflows/ci.yml`, job `quality` (ubuntu-24.04, Node 26): `npm ci`, `plugins:setup`, typecheck, `npm test`, Python skill tests, lint.
- `.github/workflows/ci.yml`, job `standalone` (macos-15 arm64, windows-2025, ubuntu-24.04): runs four native tests under `npx electron --import tsx --test` (`pdf-native-render`, `pdf-ops`, `svg-native-render`, `browser-service`). Then build, `smoke-provider-runtime`, `smoke-plan-labels`, `build-server`, `smoke-server --electron`.
- `.github/workflows/release.yml:45-47` runs typecheck, `npm test`, and lint before release.
- No coverage tool. `package.json` has no c8, nyc, or coverage script *(verify no CI coverage upload)*.

Docs that describe checks:
- `docs/development.md:108-131` ("Checks"): offline tests, golden fixtures, skill tests, and runtime gates.
- `docs/architecture.md:206`: starting points for reading tests (`chat-flow`, `session-core`, `turn-recovery`, `job-delivery-recovery`, `extraction`, `notes-import-route`, `practice-flow`, `prompt-overrides`, `golden-fixtures`, `plugin-*`).
- `docs/development.md:117`: "The suite requires no paid models or real sign-in." Some tests bind loopback ports and spawn processes.

**Test mechanisms (how fakes are wired):**

| Mechanism | Evidence | Used by |
|---|---|---|
| Pi faux provider (`createFauxCore`, `fauxText`, `fauxThinking`, `fauxToolCall`, `fauxAssistantMessage`) from `@earendil-works/pi-ai` | `chat-flow.test.ts` imports these; the test's header says it drives the teacher loop "with zero tokens" and records the prompt each response step receives | 45 files call `createFauxCore` *(grep count)* |
| Fake `claude` CLI | `tests/fixtures/claude-code/fake-claude.mjs`. Reads stream-json on stdin, replays a scenario JSONL. Directives: `hold`, `exit`, `call`, `start-call`, `cancel-call`, `checkpoint`, `wait-for-message`, `ignore-term`, `reply`. | `claude-code-harness`, `claude-code-stream`, `claude-code-empty-thinking`, `claude-code-refusal-details` (4 files reference `fake-claude`) |
| Injected engines and ports | `fetchImpl`, `deps`, or `inject` arguments; `web.ts` search port | 35 files *(grep count, rough)* |
| Virtual DOM | `linkedom` (`parseHTML`). `tests/modal-dom.ts` adds the focus and event APIs that linkedom lacks. | 122 files import `linkedom`. `react-dom/server` in 70, `react-dom/client` in 89. No jsdom. |
| Real route handlers | `app/api/**/route.ts` imported directly; `src/server/*` called with plain `Request`/`Response` | 36 files import `app/api/`; 114 import `src/server/` |
| Loopback and processes | `node:http` or `127.0.0.1` in 21 files; `child_process` in 31 | Browser service, Claude Code harness, MCP bridge, subscription tests |
| Golden real data | `tests/fixtures/golden-data/`, read by `golden-fixtures.test.ts` through `LH_DATA_DIR` | 1 test file, 10 cases |
| Frozen regression corpora | `tests/fixtures/tool-rendering/*.json` (matrix: 13 runs of model-authored output; two other JSON case lists) | `tool-content-presentation.test.tsx` |
| Synthetic binaries | `sample-3page.pdf`, `not-a-pdf.txt`, `helpers/tiny-pdf.ts`, `security-tls/{cert,key}.pem` | PDF and TLS tests |

**Fixture folders (complete list of non-test data):**
- `tests/fixtures/golden-data/`: `README.md` (the "fixture law"), `settings.json`, `chats/` (2 records: a teach-side master with every marker kind, and a practice lifecycle), `graph/` (7 ledgers: nodes 282 lines, chains 160, sessions 8, coverage 93, sources 4, render settings, positions), `jobs/` (5 records covering kind x status).
- `tests/fixtures/claude-code/`: `fake-claude.mjs`, `text.jsonl`, `tool.jsonl`, `signed-out.jsonl`.
- `tests/fixtures/tool-rendering/`: three regression JSON files.
- `tests/fixtures/security-tls/`, `tests/fixtures/not-a-pdf.txt`, `tests/fixtures/sample-3page.pdf`.
- `tests/skills/README.md`: the Python skill tests. Run separately. "No real installed-user profile, provider keys, app server, LLM, or network is used."

**Golden fixture law** (`tests/fixtures/golden-data/README.md`, owner ruling 2026-10-10). The directory is a real data dir with records written by the real app and never hand-edited. An intentional format change updates the fixtures in the same commit. An unintentional change fails `golden-fixtures.test.ts`. The `chats/` and `jobs/` files are deliberately the unstamped legacy shape. Stamped writes are pinned by `schema-stamps.test.ts`.

**Title conventions.** Many titles cite issue or ruling numbers (for example `#110`, `#362`, `#461`, `#642`, `#671`, "owner 2026-09-26", "owner ruling"). These are regression anchors. The coverage tracker in section 3 must keep them.

### 2.2 Inventory by area

Counts are files and test-title lines from the grep. The file lists come after the table. `.tsx` is shown on UI files. `.ts` is omitted.

| # | Area | Files | Cases (approx) | What the group pins |
|---|---|---|---|---|
| 1 | Turns, streaming, recovery, sessions, side chats (logic) | 60 | 726 | Turn lifecycle, settlement and recovery, compaction and token accounting, side chats, practice/probe seams, session identity and folders, opening messages, usage |
| 2 | Turns, streaming, recovery (UI) | 32 | 234 | Activity dock, answered cards, streaming and markdown in chat, side-thread panels, phase dividers, new-session draft |
| 3 | Jobs and workers | 6 | 115 | Job store records, delivery and recovery of job results, worker admission and request limits, notes-import queue |
| 4 | Agent tools | 36 | 484 | Tool parsing and healing, question tool contracts, read/fs/glob/file-access rules, search and web tools, PDF researcher tool, citations, path and image handling |
| 5 | Prompts and agent instructions | 4 | 53 | Prompt override paths and layout, rich-code-block instruction text, practice tool gating, provider-neutral agent loops |
| 6 | Providers, subscriptions, Claude Code, ChatGPT, custom endpoints | 41 | 409 | Claude Code stream mapping, tool bridge, binary and install checks, refusal details; ChatGPT auth, catalog, stream and usage; custom endpoint normalization and lifecycle; model catalog; pricing; Gemini thought signatures |
| 7 | Provider and subscription UI | 14 | 122 | Connection and key forms, usage meters, model-catalog setup, dictation UI, zero-keys pill |
| 8 | Graph, extraction, knowledge, notes import, sources | 32 | 442 | Graph merger and derivation, extraction transcript view and triggers, proposition candidates, clusters, coverage fingerprints, citations, notes import routes and paths, source organization and deletion, graph canvas math, chain navigation |
| 9 | Storage, stores, golden fixtures, on-disk formats | 10 | 100 | Atomic writes, failed-save preservation, delete leftovers, golden real-data reads, schema stamps, `LH_DATA_DIR` seam, fresh-environment key switch, render-settings sanitizing |
| 10 | Settings, auth and keys | 21 | 225 | Settings factory and resolution, settings body parse, auth keys and store, server key boot fill, dictation language and preference, file-access settings |
| 11 | Plugin host, runtime, contracts, packaging | 35 | 284 | Plugin manifest and contracts, local install, host transport, background tool adapter, workers, placements, shortcuts, view context, core plugin build, community catalog |
| 12 | Plugin teaching features (questions, problems, submissions, grading) | 28 | 203 | Plugin question and problem contracts, canonical order, grading core and flow, submission immutability and ordering, native projections |
| 13 | Plugin UI (React) | 32 | 348 | Plugin frontends, badges, chrome, tree, settings sliders, renderers, worker tooltip and activity, shortcut integration, plugin session surfaces |
| 14 | Themes and appearance | 12 | 88 | Theme file import validator, theme presets and overrides, appearance delta, status tokens, ligatures, font menu, reading font CSS, light surfaces |
| 15 | Keyboard, dialogs, popups, interaction layers, dock | 22 | 188 | Keyboard layout normalization and dispatch, layered Esc, backdrop dismiss, Enter submit split, interaction-layer ordering, dock height and morph, menu placement, host dialog |
| 16 | UI components (composer, cards, markdown, math, files, sidebar) | 35 | 446 | Composer actions and attach, question and tool cards, markdown and math rendering, file-path chips and drop zones, sidebar rows and folders, plan block layout, PDF/SVG image display |
| 17 | HTTP routes and API handlers | 12 | 73 | Route status codes and bodies: artifact UI, chat birth stamp, custom provider, folder and source deletion, markdown export, notes import, STT token, Claude Code status, browser Host check, Next SSR dev render |
| 18 | Desktop shell, Electron, native renderers, browser service | 27 | 282 | Desktop startup and payload, Electron entry, dev server readiness, browser service lifetime and readiness, headless isolation, PDF/SVG native render and text layer, PDF cancellation, KaTeX security, mac signing, release asset inventory |
| 19 | Misc | 1 | 2 | `completion.test.ts`: a helper that waits for a save to finish. It must return the result and keep the original error. It must fail clearly if the save never completes. |

Sum: 460 files. No file is in two groups. The list below was generated from the file system, and every test file is listed once.

#### File lists by group

### 1 Turns, streaming, recovery, sessions, side chats (logic)
- files: 60, test cases: 726
- names: activity-feed, background-capture, background-turn-limits, cache-retention, chat-flow, chat-kind, chat-store-events, coding-practice-flow, compaction-reasoning, compaction-service, compaction, content-recovery, context-usage, cost-summary, dismissal-park, dispatch-card-elapsed.tsx, events, learner-image-snapshots, length-stop-reason, malformed-question-recovery, narration-guard, opening-delivery, opening-leases, opening-prompt, pending-authority, phases, plan-blocks, plan-layout-node-ids, plan-tree, practice-flow, practice-heal, practice-record, probe-done, prober-stop-after-probe-done, render-abort-turn-dialog.tsx, render-stats-bar.tsx, retry-failed-turn, reveal-arrival, session-cache-hit-rate, session-core, session-folders, session-identity, session-markdown, session-navigation, side-chat-cli-budget, side-chat-delivery, side-chat, side-context-budget, side-conversation-context, startup-messages, stats-cache-interaction.tsx, stats-meter-interaction.tsx, stream-activity, tool-abort, transcript-rows, turn-liveness, turn-preparation, turn-recovery, usage, use-side-thread

### 2 Turns, streaming, recovery (UI)
- files: 32, test cases: 234
- names: activity-destinations.tsx, answered-card-layout.tsx, chat-input-performance.tsx, chat-markdown-streaming.tsx, chat-plugin-action-refresh.tsx, disclosure-store.tsx, escaped-code-recovery.tsx, expand-by-default.tsx, learner-images.tsx, plan-chip-toggle.tsx, plan-layout-refresh.tsx, plan-window.tsx, reading-thinking-field.tsx, render-activity-dock.tsx, render-compaction-divider.tsx, render-live-tool-card.tsx, render-minimal-home.tsx, render-new-session.tsx, render-phase-divider.tsx, render-practice-surface.tsx, render-queued-steers.tsx, render-startup-message.tsx, render-update-banner.tsx, render-update-settings.tsx, server-events.tsx, session-context.tsx, session-find.tsx, session-width-settings.tsx, side-thread-float, side-thread-input.tsx, side-thread-stream.tsx, side-thread.tsx

### 3 Jobs and workers
- files: 6, test cases: 115
- names: job-delivery-recovery, job-write-integration, jobs, notes-import-queue, worker-admission-integration, worker-request-admission

### 4 Agent tools
- files: 36, test cases: 484
- names: agent-image-paths, call-ids, citation-actions, citation-source, citations, composer-tokens, exa-integration, file-access, file-paths, file-tool-limits, fs-tools, fuzzy, glob-directory-boundaries, graph-tools, image-processing, native-input-images, option-letters, pdf-reader, question-core, question-layout, question-tools, read-tool, researcher-pdf, safe-fetch-connector, safe-fetch, search-expansion-integration, search, selection-text, send-to-user, thinking-default, title-from-prompt, tool-content-presentation.tsx, tool-heal, tool-parts, tool-toggles-bridge, web-search

### 5 Prompts and agent instructions
- files: 4, test cases: 53
- names: practice-agents, prompt-overrides, provider-neutral-agents, rich-code-blocks-instructions

### 6 Providers, subscriptions, Claude Code, ChatGPT, custom endpoints
- files: 41, test cases: 409
- names: byok-refusal, chatgpt-auth, chatgpt-background, chatgpt-catalog, chatgpt-file-store, chatgpt-request-cycle, chatgpt-stream, chatgpt-usage, claude-code-binary, claude-code-context-window, claude-code-empty-thinking, claude-code-harness, claude-code-installation, claude-code-opt-in, claude-code-provider, claude-code-refusal-details, claude-code-stream, claude-code-tool-bridge, claude-code-transcript, claude-code-version-runner, compaction-native-parity, custom-endpoint, custom-provider-boundaries, custom-provider-lifecycle, custom-provider-restart, gemini-thought-signature, model-catalog, models-settings-repair, openrouter-free-models, pricing-native-parity, pricing-transport, provider-events, provider-runtime-payload, provider-tracing, remote-model-catalog, runtime-path-tracing, subscription-auth, subscription-background, subscription-stream, web-subscription-payload, web-subscriptions

### 7 Provider and subscription UI
- files: 14, test cases: 122
- names: chatgpt-connection-ui.tsx, chatgpt-ui.tsx, claude-code-context-ui.tsx, claude-code-status-ui.tsx, claude-code-usage.tsx, custom-provider-key-clear.tsx, custom-provider-ui.tsx, dictation-flow.tsx, dictation-picker.tsx, model-catalog-setup.tsx, subscription-connection-ui.tsx, subscription-usage.tsx, web-subscription-client.tsx, zero-keys.tsx

### 8 Graph, extraction, knowledge, notes import, sources
- files: 32, test cases: 442
- names: chain-navigation, clusters, commit-input.tsx, commit-positions, coverage, delete-node-dialog.tsx, extraction-triggers-and-routes, extraction, graph-canvas, graph-context, graph-pricing.tsx, graph-rename-labels, graph-view-filters, graph, layout, notes-import-paths, notes-import.tsx, pan-zoom, proposition-candidates, render-chain-table.tsx, render-extraction-coverage.tsx, render-graph-chrome.tsx, render-sidebar-folders.tsx, render-source-folders.tsx, session-clusters, source-access, source-deletion-ui.tsx, source-directory-ui.tsx, source-name-ui.tsx, source-organization, source-selection, source-tree-drag.tsx

### 9 Storage, stores, golden fixtures, on-disk formats
- files: 10, test cases: 100
- names: atomic-write, bounded-form-data, data-dir-seam, fresh-env-keys, golden-fixtures, render-settings, schema-stamps, settings-store, store-delete-leftovers, store-writes-atomic

### 10 Settings, auth and keys
- files: 21, test cases: 225
- names: api-key-hook, auth-keys, auth-provider-keys, auth-store, dictation-language, dictation-preference, dictation-warm, file-access-settings, mac-signing-toolchain, prompt-segment-settings.tsx, research-settings.tsx, server-keys, settings-admission, settings-body, settings-dialog-interaction.tsx, settings-pure, settings-resolution, settings-signal, settings, setup-dialog-interaction.tsx, stt-token-route

### 11 Plugin host, runtime, contracts, packaging
- files: 35, test cases: 284
- names: community-plugin-catalog, core-plugin-build, core-plugins, plugin-agents, plugin-api-reference, plugin-authoring-bundle, plugin-background-tools, plugin-contributions, plugin-document-browser-access, plugin-document-frontend, plugin-document-integration, plugin-document-proxy, plugin-document-types, plugin-documents, plugin-history-performance, plugin-host, plugin-inference, plugin-install-local, plugin-integration, plugin-learning, plugin-placements, plugin-setup, plugin-shortcuts, plugin-side-compaction, plugin-surface-targets, plugin-task-records, plugin-teaching-integration, plugin-transport, plugin-types, plugin-view-context, plugin-view-types, plugin-view, plugin-workers, plugins-contract, side-plugin-assessments

### 12 Plugin teaching features: questions, problems, submissions, grading
- files: 28, test cases: 203
- names: plugin-grading-flow, plugin-grading-types, plugin-problem-contracts, plugin-problem-flow, plugin-problem-frontend, plugin-problem-lifecycle, plugin-problem-processing, plugin-problem-registrations, plugin-problem-types, plugin-question-canonical-order, plugin-question-confirmation, plugin-question-contracts, plugin-question-dismiss-route, plugin-question-frontend, plugin-question-grading-core, plugin-question-grading, plugin-question-native, plugin-question-projection, plugin-question-registrations, plugin-question-types, plugin-submission-contracts, plugin-submission-frontend-model-guard, plugin-submission-frontend-normalization, plugin-submission-frontend, plugin-submission-native, plugin-submission-ordering, plugin-submission-projection-images, plugin-submission-types

### 13 Plugin UI (React)
- files: 32, test cases: 348
- names: demos.tsx, plugin-background-ui.tsx, plugin-badge.tsx, plugin-button-colors.tsx, plugin-chrome.tsx, plugin-dictation.tsx, plugin-frontend.tsx, plugin-knowledge-picker.tsx, plugin-markdown.tsx, plugin-menu-toggle.tsx, plugin-problem-components.tsx, plugin-question-components.tsx, plugin-question-header.tsx, plugin-question-lifecycle.tsx, plugin-question-presentation-recovery.tsx, plugin-question-transcript.tsx, plugin-renderers.tsx, plugin-session-surfaces.tsx, plugin-settings-slider.tsx, plugin-settings.tsx, plugin-shortcut-integration.tsx, plugin-submission-components-opening.tsx, plugin-submission-components.tsx, plugin-tree.tsx, plugin-ui.tsx, plugin-view-actions.tsx, plugin-view-input-readers.tsx, plugin-view-shell.tsx, plugin-worker-activity.tsx, plugin-worker-defaults.tsx, plugin-worker-header.tsx, plugin-worker-tooltip.tsx

### 14 Themes and appearance
- files: 12, test cases: 88
- names: appearance-chrome, button-custom-colors.tsx, code-ligatures.tsx, font-menu.tsx, light-surfaces.tsx, reading-font-css, render-layout.tsx, status-badge.tsx, status-tokens, theme-live.tsx, themes-api.tsx, themes

### 15 Keyboard, dialogs, popups, interaction layers, dock
- files: 22, test cases: 188
- names: backdrop-dismiss, dock-height.tsx, dock-morph, dock-state-key, dock-switch, enter-submits, esc-layering, host-dialog.tsx, interaction-layer-replay, interaction-layers, keyboard-interaction-routing.tsx, keyboard-layout-rebind.tsx, keyboard-layout, keyboard-section-ownership.tsx, keyboard-toggle-sidebar, menu-shell-pure, modal-integration.tsx, passive-tooltip.tsx, popup-interaction-layers.tsx, selection-actions, selection-toolbar.tsx, tooltip-mechanism.tsx

### 16 UI components (composer, cards, markdown, math, files, sidebar)
- files: 35, test cases: 446
- names: attachment-picker, chain-navigation-ui.tsx, citation-chip.tsx, citation-comment-editor.tsx, citation-layer-integration.tsx, citation-thinking.tsx, composer-actions.tsx, composer-attach.tsx, content-view-interaction.tsx, display-math-copy.tsx, file-path-chip.tsx, file-path-drop-zone.tsx, host-markdown-math.tsx, host-markdown.tsx, md-nobreak.tsx, page-surface-integration.tsx, path-input.tsx, pending-question-form.tsx, question-layout-dock.tsx, question-preview.tsx, render-cards.tsx, render-composer.tsx, render-markdown.tsx, render-md-blocks.tsx, render-plan-block.tsx, render-remote-images.tsx, render-settings.tsx, render-sidebar.tsx, render-streaming-math.tsx, repair-math-display.tsx, research-sources.tsx, submission-evaluation-indicator.tsx, submitted-image-viewer.tsx, svg-image.tsx, tool-content-interaction.tsx

### 17 HTTP routes and API handlers
- files: 12, test cases: 73
- names: artifact-ui, browser-api-access, chat-birth-stamp, chat-dev-render.tsx, chatgpt-dev-ipc, claude-code-status-http, custom-provider-route, folder-deletion-route, markdown-export, notes-import-route, source-deletion-route, source-organization-route

### 18 Desktop shell, Electron, native renderers, browser service
- files: 27, test cases: 282
- names: automatic-updates, browser-service-lifetime, browser-service-readiness, browser-service, demo-runtime-payload, desktop-api, desktop-dev-startup, desktop-entry, desktop-payload, desktop-platform, external-links, file-path-preload, headless-helper-lifecycle, headless-isolation, headless-png, katex-security, learner-image-smoke-lifetime, next-compression-drain, pdf-conversion-cancellation, pdf-figure-annotation.tsx, pdf-markdown, pdf-native-render, pdf-ops, pdf-path-check, server-title-guard, svg-native-render, verify-release

### 19 Misc
- files: 1, test cases: 2
- names: completion


### 2.3 Classification

**Classes**
- **A. Black-box portable.** Can become a language-neutral case: given input files, a fake-provider script, and requests, the saved files, HTTP responses, or event stream must match. Runs against TS and Rust.
- **B. Logic, rewritten 1:1.** Pure functions or stores. Port as Rust unit tests with the same inputs and expected values.
- **C. UI/React.** Needs a GPUI equivalent. The TS test asserts DOM or markup. The Rust test asserts a view model.
- **D. Electron/Next-specific.** Obsolete after the port. Each one needs a named replacement for the guarantee it pins.

Most groups mix classes. The table gives the main class and the exceptions.

| # | Group | Main class | Exceptions and notes |
|---|---|---|---|
| 1 | Turns, sessions, side chats (logic) | **B** | **A subset:** `chat-flow`, `practice-flow`, `probe-done`, `prober-stop-after-probe-done`, `retry-failed-turn`, `length-stop-reason`, `malformed-question-recovery`, `content-recovery`, `turn-recovery`, `opening-delivery`, `side-chat-delivery`, `coding-practice-flow`, `background-capture`. These are scripted end-to-end runs and become A cases. `compaction*`, `usage`, `context-usage`, `cost-summary` are numeric B. `render-abort-turn-dialog.tsx`, `render-stats-bar.tsx`, `dispatch-card-elapsed.tsx`, `stats-cache-interaction.tsx`, `stats-meter-interaction.tsx` are **C** and sit here by area. `session-identity`, `session-folders` are B. |
| 2 | Turns (UI) | **C** | `learner-images`, `server-events` also test wiring. Map to view-model tests. |
| 3 | Jobs and workers | **B** | **A:** `job-write-integration`, `job-delivery-recovery` (store files and delivery order). `worker-*` admission numbers are B. `notes-import-queue` is B. |
| 4 | Agent tools | **B** | **A:** `read-tool`, `fs-tools`, `file-tool-limits`, `glob-directory-boundaries`, `file-access`, `pdf-reader`, `researcher-pdf`, `web-search`, `search`, `search-expansion-integration`, `exa-integration`, `safe-fetch`, `safe-fetch-connector` (fake HTTP and fixture files). `tool-content-presentation.tsx` is **C** with a frozen corpus. |
| 5 | Prompts | **A** | `prompt-overrides` (path rules and mirror layout) and `rich-code-blocks-instructions` (instruction text) become golden prompt-bytes cases. `practice-agents` (tool gating table) is A. `provider-neutral-agents` is B. |
| 6 | Providers and subscriptions | **A** | **A:** `claude-code-stream`, `claude-code-tool-bridge`, `claude-code-transcript`, `claude-code-refusal-details`, `claude-code-empty-thinking`, `chatgpt-stream`, `chatgpt-request-cycle`, `custom-endpoint`, `subscription-stream`. These drive a fake wire, so they port as scenario cases. **B:** mapping and auth (`chatgpt-auth`, `chatgpt-catalog`, `model-catalog`, `pricing-*`, `byok-refusal`, `gemini-thought-signature`). **D:** `claude-code-binary`, `claude-code-installation`, `claude-code-version-runner`, `provider-runtime-payload`, `provider-tracing`, `runtime-path-tracing`, `pricing-native-parity`, `compaction-native-parity`. These test a Node or Electron runtime. Replacement: wire-level A cases (open question Q3). |
| 7 | Provider UI | **C** | `zero-keys` has a pure truth function (B). |
| 8 | Graph, extraction, sources | **B** | **A:** `extraction-triggers-and-routes`, `notes-import-route` (in group 17), `source-*-route` (17), `notes-import-paths`, `notes-import-queue`, and the graph derivation through `golden-fixtures`. **C:** `render-*` in this group, `chain-navigation-ui`, `notes-import.tsx`, `commit-input.tsx`, `source-*-ui`, `delete-node-dialog`, `graph-pricing.tsx`, `md-nobreak.tsx`. `graph-canvas`, `pan-zoom`, `layout` are B (camera and layout math). |
| 9 | Storage and golden | **A** | `golden-fixtures`, `schema-stamps`, `store-writes-atomic`, `store-delete-leftovers`, `data-dir-seam`, `fresh-env-keys`, `chatgpt-file-store` are A. `atomic-write` is B for the unit rules and A for "failed save leaves the old file whole". `render-settings.ts` (sanitizer) is B. `render-settings.tsx` is C. |
| 10 | Settings, auth, keys | **B** | **A:** `settings-body`, `settings-resolution`, `server-keys` (boot with env and files), `fresh-env-keys`. **C:** `settings-dialog-interaction`, `setup-dialog-interaction`, `research-settings.tsx`, `prompt-segment-settings.tsx`, `dictation-flow.tsx`. **D:** `mac-signing-toolchain` (macOS signing). |
| 11 | Plugin host and runtime | **B** | **A:** `plugin-install-local`, `plugins-contract`, `plugin-workers`, `plugin-transport`, `plugin-host`, `plugin-background-tools`, `community-plugin-catalog` (fixture catalog). **D:** `core-plugin-build`, `plugin-setup`, `plugin-authoring-bundle`, `plugin-api-reference`, `demos.tsx` (build and bundle steps that run Node). The plugin runtime itself is an open question (Q4). |
| 12 | Plugin teaching features | **B** | **A:** `plugin-grading-flow`, `plugin-problem-flow`, `plugin-question-native`, `plugin-submission-native`, `plugin-question-registrations` (scripted flows). `*-frontend*.ts` are B (model logic). |
| 13 | Plugin UI | **C** | No pure-logic exceptions. Each file is a DOM or markup test. |
| 14 | Themes and appearance | **A** for the validator, **B** for the rest | **A:** `themes` (import validator, theme files). **B:** `appearance-chrome`, `status-tokens`, `reading-font-css`, `font-menu` (pure menu results). **C:** `themes-api.tsx`, `theme-live.tsx`, `render-layout.tsx`, `code-ligatures.tsx`, `light-surfaces.tsx`, `status-badge.tsx`, `button-custom-colors.tsx`. |
| 15 | Keyboard, dialogs, dock | **B** | **A:** `keyboard-layout` (non-Latin layout table: input event and layout data give an action; this is language-neutral data). **B:** `esc-layering`, `enter-submits`, `backdrop-dismiss`, `keyboard-toggle-sidebar`, `menu-shell-pure`, `dock-morph`, `dock-state-key`, `dock-switch`, `interaction-layers`. **C:** `*.tsx` (routing, rebind, host dialog, modal, popup layers, setup dialog, path input, tooltips, selection toolbar, dock height). |
| 16 | UI components | **C** | Pure helpers inside these files (for example `repair-math-display`, `display-math-copy`, `plan-block` layout) are B. Each file still needs a view-model test. |
| 17 | HTTP routes | **A** | Each route test asserts status and body for given requests. Port as A cases directly. Exceptions: `chat-dev-render.tsx` (Next SSR development build, **D**), `chatgpt-dev-ipc` (Electron IPC, **D**). `api-key-hook` and `bounded-form-data` are A. `browser-api-access` (Host check) is A. |
| 18 | Desktop, Electron, native | **D** (desktop) and **A** (renderers) | **D:** `desktop-*`, `electron*`-named files, `automatic-updates`, `external-links`, `file-path-preload`, `server-title-guard`, `browser-service-*`, `headless-*`, `next-compression-drain`, `demo-runtime-payload`, `mac-signing-toolchain`, `verify-release` (release asset inventory, replaced by Rust packaging checks). **A (output comparison):** `pdf-native-render`, `pdf-ops`, `pdf-markdown`, `pdf-conversion-cancellation`, `svg-native-render`, `image-processing`, `katex-security`. **C:** `pdf-figure-annotation.tsx` (real pdfjs and Skia). |
| 19 | Misc | **B** | `completion.test.ts` uses `tests/completion.ts`. *(verify its contract)* |

**Count of cases by class (approximate).** A-candidate files (groups 5, 6, 9, 17, parts of 1, 3, 4, 8, 10, 11, 12, 14, 18): about 900 cases. C-candidate files (groups 2, 7, 13, 16, most of 15 and 18): about 1,400 cases. The rest is B. These counts come from the title regex, so they are rough *(verify)*.

**Which tests exist in the file list but have zero counted titles.** Five files use `for` loops or helpers that the regex does not count: `plugin-side-compaction`, `subscription-background`, `web-subscription-payload`, `chat-plugin-action-refresh.tsx`, `plugin-question-presentation-recovery.tsx`. They are real tests. The coverage tracker must count them as files.

---

## 3. Rust design (parity strategy)

The no-regression rule needs three things: the same behavior, the same bytes on disk, and the same HTTP and event outputs. The TS app stays runnable as the oracle until the port passes the corpus.

### 3.1 Shared fixture corpus

One directory, read by both implementations. Proposed path: `spec/parity/corpus/` (to be created later; not created here).

```
spec/parity/corpus/
  README.md                 normalization rules and case format
  <area>/<case-id>/
    case.json               description; TS test titles it replaces; steps
    data-in/                seed LH_DATA_DIR contents (copied per run)
    provider.json           fake-provider script (section 3.2)
    expected/               optional: normalized output reviewed by a human
```

- Seed data reuses `tests/fixtures/golden-data/` and the `claude-code` scenario files, unchanged. The golden law applies to both stacks.
- A case has ordered steps: an HTTP request, or an input event for the chat turn (the TS app takes one input event per POST, `chat-flow.test.ts` header). Each step names the expected status and whether the stream is consumed.
- Cases cover the A groups (section 2.3). Start with the 60 routes in `03` and the turn scenarios.

### 3.2 Scripted fake-provider format

The TS tests already use a script model: an ordered list of response steps, with each step's prompt recorded. The format below makes that explicit so both sides replay the same thing.

```json
{
  "format": "lh-fake-provider/1",
  "api": "openai-responses",
  "turns": [
    {
      "expect": { "lastUserContains": "explain fractions" },
      "steps": [
        { "thinking": "short reasoning" },
        { "text": "Let's start with halves." },
        { "toolCall": { "name": "quiz", "arguments": { "question": "What is 1/2 + 1/4?" } } }
      ]
    },
    {
      "steps": [{ "error": { "status": 429, "message": "rate limited" } }]
    }
  ]
}
```

Rules:
- Steps are replayed in order. `expect` is checked on the request. A mismatch fails the case on both sides. This turns the prompt into a test: the captured request body is an output.
- Step kinds: `text`, `thinking`, `toolCall`, `error` (status plus body), `delayMs` (ignored by default in differential runs), `abort`.
- The TS side maps the script to Pi's faux steps (`fauxText`, `fauxThinking`, `fauxToolCall`, `fauxAssistantMessage`), as `chat-flow.test.ts` does *(verify the mapping API in pi-ai 1.7.0; node_modules not installed)*.
- The Rust side must produce the same wire. Two options are in open question Q1: an HTTP fake that speaks each provider's wire format, or an in-process replay that matches what Pi produces. The HTTP fake tests more, since it also checks request payloads. *(verify that Pi 1.7.0 accepts a base-URL override for each provider; `custom-endpoint.test.ts` suggests yes)*

### 3.3 Differential testing

A runner (for example `parity/` as a small Rust or Node tool) does this for each case and each implementation (`ts`, `rust`):
1. Copy `data-in/` to a fresh temp `LH_DATA_DIR`. Set `LH_AUTH_FILE` to an empty `{}` file (the docs recommend this, `development.md:77-83`).
2. Start the server (TS: built standalone server; Rust: the port binary) with the fake provider's URL.
3. Run the steps. Record: HTTP status and selected headers, JSON body, SSE events, captured provider requests, and the final data dir tree.
4. Normalize (below). Write to `out/<impl>/`.
5. `diff -r out/ts out/rust`. Any difference fails the case.

Normalization rules (in `corpus/README.md`):
- Record ids (`chat_<base36 time>_<hex>`, `job_...`) replaced by ordinals in order of first appearance.
- Timestamps replaced by `<T+n>` relative to the first event.
- Random UUIDs replaced by ordinals.
- Absolute paths replaced by `<DATA>`, `<HOME>`, `<TMP>`.
- SSE: compare the event type sequence and payload fields. Ignore whitespace only in text that is streamed in chunks; compare the final settled text.
- Data files: compare JSON after parsing. Also compare raw bytes for files that the spec (01) says are byte-stable. This catches key order and indentation changes *(verify what TS writes: `JSON.stringify` indentation in the store code)*.

Determinism needs test seams in the oracle (clock, id generator, random source). Check first whether the TS app already has these *(verify)*. If not, see open question Q2.

### 3.4 Keeping the TS app as the oracle

- Pin the oracle to one git SHA (or a tag). Record it in `corpus/ORACLE`. Do not track `main` during the port.
- Build it in a GitHub Codespace (`scripts/codespace-setup`), not on the laptop. `npm ci`, `plugins:setup`, and the standalone build are heavy.
- Keep `npm test`, typecheck, and lint green on the oracle SHA. The oracle is the reference, so it must not rot.
- The HTTP API is the seam. UI behavior is not compared through HTTP.
- Changes to the oracle during the port are allowed only as fixes to the reference. Each one is a corpus case first. This keeps the fixture law: intentional format changes update the goldens in the same change.

### 3.5 UI parity (class C)

- No pixel comparison in version 1. Font, anti-aliasing, and GPUI layout differ from the browser. Pixel diffs would be noisy.
- For each C test, write a Rust view-model test against the same inputs. The TS test's input (props, state) becomes a Rust struct. The assertion (text shown, disabled state, order, visible or not) becomes an assertion on the view model.
- For the most important screens, add a manual smoke checklist written from `06-ui-design.md`. Owner tests by hand. *(decision for owner, Q6)*

### 3.6 Coverage tracker

A checklist file, proposed as `spec/parity/COVERAGE.md`, one row per TS test file (460 rows), with more rows for A-class files that have many cases.

| TS file | Group | Class | Cases | Rust replacement | Corpus case(s) | Status |
|---|---|---|---|---|---|---|
| `chat-flow.test.ts` | 1 | A | 41 | `crates/turns/tests/chat_flow.rs` (planned) | `turns/teach-quiz-loop` | todo |
| `golden-fixtures.test.ts` | 9 | A | 10 | `crates/storage/tests/golden.rs` (planned) | `storage/golden-read` | todo |

Rules:
- Generate the skeleton from the repo with a script (file list, group, and case count from the title regex). Edit the class and replacement by hand. Do not type 460 rows by hand.
- A row is `done` only when the Rust replacement runs in CI and the file's issue anchors (`#110`, `#362`, ...) appear in the Rust test name or doc comment.
- Class D rows need a named replacement guarantee, not "n/a". Example: `desktop-payload.test.ts` -> Rust package build check that lists the bundled assets.
- The tracker is checked against the TS suite on every oracle bump. A new TS file with no row fails the check.

### 3.7 New black-box tests the port needs

Beyond converting the existing files:
- One A case per HTTP route in `03` (about 60 routes). Each one is a request and its expected response.
- One turn case per turn state in `03` (start, stream, tool call, settle, recover, abort).
- Prompt golden cases: the system prompt bytes for each settings combination and each prompt override.
- Provider wire cases for each provider in `02` (Claude Code, ChatGPT, OpenRouter, custom endpoints, Google, OpenAI, Anthropic): one text reply, one tool call, one error, one rate limit.
- Upgrade cases: load each golden record and each older schema version from `01`.
- Keyboard layout table cases (data only).
- Theme validator cases (valid and invalid theme files).
- Native render cases: PDF text extraction and SVG-to-PNG size and hash tolerances.

### 3.8 Crate and tool choices

These are proposals. Verify each before adopting *(verify all crate names and versions; no web check was done in this draft)*:
- Test runner: `cargo test` with the standard harness, and `cargo nextest` if it helps CI speed.
- Snapshot tests for prompts and normalized outputs: `insta`.
- Fake HTTP provider: a small `axum` or `hyper` server inside the test crate, or `wiremock` (*verify*).
- Temp dirs: `tempfile`.
- JSON comparison: `serde_json` with an order-insensitive compare, plus a byte compare for byte-stable files.
- Differential runner: a separate `parity` workspace member, so the app crates do not depend on it.

---

## 4. Risks and hard parts

1. **Scale.** About 460 files and roughly 5,000 cases (lower bound). Class B alone is hundreds of files. Estimate the port effort per group before scheduling (`09-milestones.md`).
2. **Tests pin internals.** Many tests import `../src/...` directly, for example `src/core/native-messages.ts` and `src/store/chats.ts`. A 1:1 port of these tests depends on matching module shapes. Keep the contract at the data level (section 3.3), and keep internal unit tests only where the logic is pure.
3. **Pi streaming differences.** `architecture.md:52` says partial updates replace a slot and are not text deltas. Event streams from a Rust-side stack must match on settled content, and the normalization in 3.3 must not hide real differences. *(verify against 03 and 07)*
4. **Virtual DOM and React tests.** 122 files use linkedom, and about 1,400 cases sit in C-class files. Porting them to GPUI view models loses the DOM-level checks (focus order, attributes, `data-testid`). Some gaps are inevitable. List them in the tracker.
5. **Non-determinism.** Ids, times, random values, and process timing (31 files spawn children, 21 bind loopback ports). Flaky tests will be common in the port unless seams exist in both stacks.
6. **Native renderers.** PDF (pdfjs text layer), SVG (resvg), and KaTeX output will not match byte for byte in a Rust renderer. Decide the tolerance per case. Test text extraction, not pixels, where possible.
7. **Golden law in two codebases.** The rule "intentional format changes update the goldens in the same commit" must cover both stacks. Otherwise the TS oracle and the Rust port drift apart silently.
8. **Oracle drift.** If the TS app keeps changing during the port, the corpus goes stale. Freeze feature work on the TS app once the corpus exists, or pin the oracle and port its changes as corpus cases.
9. **Plugin runtime.** Plugin host tests (group 11, 12) assume a JavaScript plugin model. If plugins move to another runtime, most of group 11 becomes a rewrite, not a port (open question Q4).
10. **Dropped Electron guarantees.** Group 18 and parts of 10 pin guarantees the Rust app must keep, for example the desktop startup budget (30 s, `development.md:20`), browser service lifetime, and asset inventory. Each needs a named replacement check, or the guarantee is lost silently.
11. **Regression anchors.** Titles cite issue numbers. If a row is marked done without the anchor, a known bug can come back. The tracker rule in 3.6 covers this.
12. **Test runner blind spots.** `npm test` runs top-level files only. The `helpers/` and `skills/` folders are not in its glob. The tracker must list them explicitly.
13. **Smoke gates are not in `npm test`.** The 13 `scripts/smoke-*.mjs` files need a build and sometimes Chrome. They are the only check of some runtime paths (provider payload trace, plan label fit in real Chrome). Each needs a corpus case or a named Rust gate.

---

## 5. Open questions for the owner

- **Q1. Pi as in-process library or as a sidecar?** This decides the fake-provider design. In-process, the faux replay works for TS and needs a matching fake for Rust. As a sidecar, a fake HTTP wire server works for both and tests more. Depends on `07-architecture.md`.
- **Q2. Test-only seams in the TS oracle.** Clock, id generator, and random source, so the differential runner is deterministic. Adding these changes the TS repo. Allowed as a branch of the oracle, or only as a fork? The brief says the TS repo is read-only for this spec.
- **Q3. Claude Code provider.** Does the Rust port keep Claude Code as a CLI subprocess with the same scenario protocol? If yes, the `fake-claude` scenario format becomes a shared fixture. If no, group 6's A cases change.
- **Q4. Plugin runtime.** Are core and community plugins still JavaScript (embedded runtime)? This decides whether group 11 and 12 tests are A (scenario-based) or B (rewritten).
- **Q5. Byte-stable or semantically equal on disk?** Should Rust write files byte-identical to TS (key order, indentation, trailing newline), or equal after parsing? Byte-identical is stricter and easier to test. It may also restrict the Rust serializer *(verify what the TS writers emit)*.
- **Q6. UI acceptance.** Is a view-model test plus a manual checklist enough, or does the owner want screenshot comparison for key screens? Screenshot diffs are noisy across GPUI and the browser.
- **Q7. Smoke gates.** Keep the 13 `smoke-*.mjs` runtime gates as corpus cases, as Rust gates, or retire them? Each needs an answer.
- **Q8. Python skill readers.** Are `skills/learnharness/` and `tests/skills/` a product (kept) or only a test oracle for the data formats? They are an independent reader of the same files, which makes them a useful second opinion.
- **Q9. Tracker ownership.** Generated from the repo and hand-edited, or fully hand-maintained? The plan above assumes generated skeleton plus hand-edited class and replacement.
- **Q10. Count.** The brief says 467 files in `tests/`. The repo has 460 test files and 502 files total. Confirm which number the owner means *(verify)*.

---

## 6. Parity tests

This section lists which existing files cover this area, and what new black-box tests the port needs. The file lists are in section 2.2. Rows in the tracker are the same files.

**Existing coverage by contract (the must-not-regress list for testing):**

| Contract | Existing files (main) | Class | New black-box test needed |
|---|---|---|---|
| Golden real data reads | `golden-fixtures`, `data-dir-seam`, `schema-stamps`, `store-writes-atomic`, `store-delete-leftovers` | A | Rust reads the same golden dir and asserts equal parsed records and read-only behavior |
| Turn lifecycle, recovery, side chats | `chat-flow`, `practice-flow`, `turn-recovery`, `retry-failed-turn`, `length-stop-reason`, `probe-done`, `side-chat-delivery`, `opening-delivery` | A (subset) + B | Scripted case per turn state in `03`; differential diff of data dir and events |
| Jobs and workers | `jobs`, `job-delivery-recovery`, `job-write-integration`, `worker-admission-integration`, `worker-request-admission` | A (subset) + B | Job records on disk after each job kind and status (five golden jobs) |
| HTTP route contracts | 12 files in group 17, plus `api-key-hook`, `browser-api-access`, `bounded-form-data` | A | One case per route in `03` (about 60) |
| Providers (wire) | `claude-code-*`, `chatgpt-stream`, `chatgpt-request-cycle`, `custom-endpoint`, `subscription-stream` | A | Fake wire case per provider: text, tool call, error, rate limit |
| Prompts | `prompt-overrides`, `rich-code-blocks-instructions`, `practice-agents` | A | Prompt bytes per settings combination (snapshot) |
| Agent tools and files | `read-tool`, `fs-tools`, `file-access`, `search`, `web-search`, `safe-fetch` | A (subset) | Tool call through the turn, output and events compared |
| Graph derivation | `graph`, `golden-fixtures`, `coverage`, `extraction` | B + A | Derived view from golden ledgers matches (JSON compare) |
| Themes | `themes` | A | Valid and invalid theme files: same accept or reject and messages |
| Keyboard | `keyboard-layout`, `keyboard-toggle-sidebar` | A (data table) | Layout table cases: input event to action |
| Native render | `pdf-native-render`, `pdf-ops`, `pdf-markdown`, `svg-native-render`, `image-processing` | A (outputs) | Text extraction equal; image size and hash within tolerance (Q6) |
| UI behavior | groups 2, 7, 13, 15 (tsx), 16 | C | View-model tests plus manual checklist (Q6) |
| Desktop and packaging | group 18 (D files), `verify-release` | D | Named replacement check per guarantee (section 4, item 10) |

**Rules for new tests:**
- Black-box cases live in the corpus and run on both stacks. A case is not done until both pass or a documented difference is accepted in the tracker.
- Logic tests live next to the Rust crate they test. Same inputs and expected values as the TS test.
- Each new case names the TS test titles it replaces, so the tracker can link them.
