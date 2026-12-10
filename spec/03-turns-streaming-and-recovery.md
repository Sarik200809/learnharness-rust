# 03 — Turns, streaming, recovery, jobs, side chats, compaction, and the full HTTP API

## Scope

Scope of this section. It pins the runtime heart of LearnHarness for a no-regression Rust port:
how one application **turn** is admitted, run, streamed, settled and recovered
(`src/server/chat-handler.ts`, `turn-service.ts`, `turn-runs.ts`, `turn-liveness.ts`,
`turn-preparation.ts`, `dismissal-park.ts`, `commit-positions.ts`, `src/server/pi/ui-stream.ts`,
`src/server/pi/call-ids.ts`, `src/server/events-stream.ts`, `src/core/events.ts`); the native
message model and its two projections (`src/core/native-messages.ts`, `src/core/view.ts`,
`src/core/input-events.ts`, `src/core/pending.ts`, `src/core/tool-parts.ts`); client-side
reattachment (`components/session-core.ts`); background jobs and steer/wake delivery
(`src/server/jobs.ts`, `src/agent/subagents/*`, `src/core/contracts/jobs.ts`, `src/store/jobs.ts`);
side chats (`src/server/side-chat.ts`, `src/core/side-chat.ts`, `src/server/side-context-budget.ts`,
`src/agent/side-chat.ts`) including the delivery-watermark contract in `docs/architecture.md`;
compaction and accounting (`src/server/compaction.ts`, `src/core/compaction.ts`,
`src/core/context-usage.ts`, `src/core/cost-summary.ts`, `src/core/prices.ts`, `src/server/pricing.ts`,
`docs/compaction-accounting.md`, `docs/tool-content-recovery.md`, `src/agent/tool-execute.ts`,
`src/agent/argument-heal`/`src/core/argument-heal.ts`); and **Appendix A**, the complete HTTP API
inventory.

Out of scope (covered elsewhere, per `spec/_drafts/BRIEF.md`): agent/tool construction, prompts,
providers and Pi wiring (`src/agent/**` beyond what a turn invokes — `02-agent-and-tools.md`);
on-disk formats for the graph/settings/auth (`01-data-and-storage.md`); the knowledge-graph
extraction pipeline itself (`04-knowledge-graph-and-imports.md`); plugin host (`05-plugins-and-themes.md`);
UI rendering (`06-ui-design.md`); process model and Pi boundary (`07-architecture.md`); test inventory
(`08-testing-and-parity.md`). The extraction pipeline *hook* at turn settlement is in scope; extraction
internals are not.

A key constraint from the brief: **Pi stays the agent core.** `@earendil-works/pi-agent-core` 1.7.0 +
`@earendil-works/pi-ai` 1.7.0 provide provider streaming, the `Agent` class, tool loop, events. The Rust
app drives Pi somehow; it does not replace Pi. `Agent` semantics referenced here (`agent.continue()`,
`agent.steer()`, `agent.abort()`, `finishTurn`, `steeringMode`, `convertToLlm`, `prepareNextTurnWithContext`,
`prepareRequest`, `message_start/update/end`, `tool_execution_*`, `turn_end`, `agent_end`, `stopReason`
`stop|length|toolUse|error|aborted`, `terminate`, `clearSteeringQueue`, `prompt`) are Pi contracts
(verified in-repo against pi-agent-core; the Pi packages themselves are not vendored in this repo).

All facts below are read from the reference source; anything not directly verified in code is marked
*(verify)*.

---

## Current behavior inventory

### 1. Turn lifecycle

### 1.1 Vocabulary

- **Conversation**: durable `ChatRecord` (`src/core/contracts/chat.ts:24`) with native `LhMessage[]`,
  settings, optional plan `tree`, `turns`, `extractions`, `sideChats`, `imageSnapshots`, `kind`
  (`"teach"` default | `"practice"`), `version`. `CURRENT_CHAT_VERSION = 2`. Missing `kind` reads teach.
  (`src/core/contracts/chat.ts:19,24-57`.)
- **Turn / application turn**: one `POST /api/chat` (or server-originated steer) → native appends →
  **one fresh Pi `Agent` built from saved history** → one `agent.continue()` driven loop that can make
  several model calls and execute tools → settlement. A turn is **not** an HTTP connection, not a single
  generation, not a question. `src/server/chat-handler.ts:81-98`, `src/agent/teacher-agent.ts`.
- **`TurnInput`** (`src/core/input-events.ts`): one explicit event, never a client transcript.
  Client-originated `ChatInput`:
  - `text {text, images?}` — learner message; rejected if blank and no images.
  - `answer {toolCallId, answer: QuestionAnswerData, occurrence?}` — graded result for the pending
    question tool call; `occurrence` exact `{messageId, contentIndex, toolCallId, toolName}` required when
    images are present.
  - `continue` — run next turn on current record; appends only deferred practice-dismissal conclusion.
  - `retry` — retry a failed model response; **no new append**; omits eligible failed tail from *temporary*
    agent context only; failed attempts stay on disk.
  - `retry-question {messageId, contentIndex, toolCallId}` — replace current *malformed* question batch;
    appends an `isError` toolResult `{questionRecovery: true}` per malformed call; target must be
    `status==="malformed"`, no other `answerable` sibling; honest 400 otherwise.
  - `thinking {problemCallId, text, images?, occurrence?}` — practice: learner's working on the active
    problem; appends `practice-thinking` marker + deferred-dismissal conclusion; not for plugin problems.
  - `next` — practice-only move-on; requires kind practice + nothing active; appends `practice-next`.
  - `plugin-question-answer {questionId, occurrence, answer, thinking?, readingThinking?, images?}` —
    canonical plugin question; exact occurrence; server validation + optional async grading
    (`claimPreparingTurn`); 409 if turn already running.
  - `plugin-problem-submission {problemId, occurrence, submission, thinking?, images?}` — canonical
    plugin problem; exact occurrence; async processing; 409 if turn running.
  Server-originated: `steers {steers: LhMessage[]}` (wake pipeline; `SteerInput`; not client-originated;
  same composition). `parseChatInput` (`input-events.ts`) strictly validates; `ChatInputError` → 400.
  Unknown `type` → 400 `unknown input type`.
- **Dismissal is not a turn input** (`DismissInput`, `/api/chats/[id]/dismiss`): `dismiss`, `dismiss-problem`,
  `dismiss-plugin-question`; turn-less write-ahead + `record-changed`, or **parked** while a turn runs.

### 1.2 `handleChatRequest` / `handleChatInput` (`src/server/chat-handler.ts:201-231`)

`POST /api/chat` body `{chatId, input}`. `chatId` non-string/empty → **404 `{"error":"Unknown chat"}`**.
Body invalid JSON → **400 `{"error":"Invalid JSON body"}`**. `parseChatInput` error → **400**. Unknown chat
→ **404**. One composition root serves **client requests and wake-pipeline steers identically**
(`setTurnRunner(...handleChatInput...)`, `chat-handler.ts:135-141`).

### 1.3 Admission pipeline (exact order; `chat-handler.ts:231-...`)

All gates run **before** `beginTurn` and **before** any durable write; refused input leaves **no liveness
effects** and **nothing durable changes**. Order:

1. `reconcilePluginQuestionCompatibility(chatStore, chatId)` (no-op while turn running); chat re-read;
   captured `{createdAt, kind}`; `freshSubmission` (text/thinking/answer/plugin-question-answer/
   plugin-problem-submission).
2. `assertPluginQuestionInputAllowed` (no pending `answerable`/`unreadable` plugin question unless the
   input answers/dismisses it) → **400**. `assertNativeSubmissionTarget` (answer/thinking occurrence
   authority; image-bearing submissions require exact `occurrence`) → **400**.
   `requirePluginProblemTarget` → **400**. `plugin-question-answer` must match `pendingPluginQuestionOf`
   (`questionId` + occurrence) → **400**. `input.type!=="steers"`.
3. **409** `"A turn is already running for this session"` if `plugin-question-answer`/
   `plugin-problem-submission` and `isTurnRunning(chatId)`.
4. Plugin host resolution: `plugin-problem-submission` → `resolveProblemType`; `plugin-question-answer`
   → `resolveQuestionType`; host failure → **400** `"Problem unavailable"` / `"Question unavailable"`.
5. **Retry pre-validation** before catalog refresh/compaction/any effects: `retryDrops(record.messages)`
   for `retry`; `questionRecoveryAppends` for `retry-question`; `ChatInputError` → **400**. Re-validated
   after awaited gates (`retryDrops` recomputed on current truth; `sideBudgetRetryDrops` for the
   local side-budget Retry crossing *only* compaction performed by its own preflight gate).
6. **THE UNIVERSAL TURN GATE (BYOK)**: `resolveConversationSpec(record.settings, effective.models.strong)`
   → `{provider, id, ...}`; **no factory floor**; if empty → **503 `models_not_configured`**
   `{error:"No model configured — set up your models first", code:"models_not_configured", missing:["strong"]}`.
   Placement: before `beginTurn`, before write-ahead, before downstream resolution.
7. **THE KEY-PRESENCE GATE**: conversation provider key must be present (env-first `providerKeyPresent`;
   `refreshConnectionCatalog` for subscription providers first; `steers` + subscription +
   `!connectionBackgroundAllowed(provider)` (+ `CLAUDE_CODE` key for Claude Code) → **403**
   `"Background use is off for this connection..."`; then `providerKeyPresent` → **503
   `provider_key_missing`** `{error, code:"provider_key_missing", provider, slots:["strong"]}`.
8. **THE COMPACTION GATE**: `awaitCompaction(chatId)`; if record still over threshold → `ensureCompacted`
   **synchronously inside this request**; `canStart = !isTurnRunning && connectionBackgroundAllowed`;
   `projectMessages` includes prospective input + side-question entries; **nothing model-facing interleaves
   with a running compaction**; **409** if a competing preflight started compaction / turn owns chat
   (checked again after contribution await; no await between check and ownership/write). Skipped under
   `NODE_ENV=test`. `callPurpose = {background: input.type==="steers" || (input.type==="continue" &&
   reconstructRequestCause(...)!=="foreground")}`.
9. Engine construction (`piEngineForSpec`, never throws past this; subscription dispatch lifecycle;
   `retentionForSlot("strong")`); `compactionEngine`; engine-build failure → **503** (`chatGPTStreamError`/
   `nativeSubscriptionError` "model catalog" / `"The selected model is unavailable."`).
10. Submission image preparation (`prepareSubmissionImages` / `prepareSubmissionImageChannels` /
    `prepareProblemSubmissionImageChannels`) → `ChatInputError` **400**.
11. **Side-context prospective check**: compute prospective list incl. `sideConversationEntries` (see §5);
    `fitsSideContext` (hard admission, `sideContextWindow`, `COMPACTION_RESERVE_TOKENS`, `retry` handling;
    `SIDE_CONTEXT_BUDGET_ERROR`); oversized new exchanges stay pending, no watermark; an automatic batch
    (`steers` + subscription) blocked → **400** `SIDE_CONTEXT_BUDGET_ERROR` without persisting markers,
    automatic input restored; local refusal → actionable local failed response preserving main input +
    completed tools for Retry/larger model; settle-time compaction kick skipped.
12. **Final admission seam** (no await between checks and save/beginTurn): `submissionIsCurrent` rechecks
    captured session + model `JSON.stringify` + image policy + `checked.level` + plugin authority →
    **412 `submission-stale`** `{code:"submission-stale", error:"The submission target or selected model
    changed. Your input has been kept."}`. Fresh-submission revalidation. `retryOmissions` recomputed.
13. **Plugin-question/problem preparation**: `claimPreparingTurn` (pinned owner; **409** if can't claim;
    `preparation.signal`; `preparation.isCurrent()`; `submission-stale`; aborted → **409**);
    `preparePluginQuestionSubmission` / `preparePluginProblemSubmission`; optional async `grade`/`process`;
    `submission.finish(...)`; POST stays open through grading + canonical save then closes before teacher
    output (graded exception); `preparation.handoff(realHandle)`; `finish()`.
14. **THE PARALLEL-QUESTION GATE**: `answer`/`plugin-question-answer` leaving a sibling dangling →
    save merged write-ahead + `emit("record-changed")` + **`settledTurnResponse()` cheap terminal; no
    beginTurn, no turn**; results bind by `toolCallId`; last sibling fires one reaction turn with results
    adjacent (provider-shape law).
15. **ONE TURN PER CHAT**: `beginTurn(chatId)` → **409 `"A turn is already running..."`**; `turn-started`.
16. **WRITE-AHEAD PERSISTENCE**: `saveMessages(chatId, merged)` **before inference**; failure → **500
    "Your input could not be saved. Please try again."** (inference refused). `noteSteersDurable` (failure
    only logged; never misreports saved input). `persistBaseCount`; **staged automatic** for subscription
    `steers` (`stagedAutomatic`): input appended at `SubscriptionRequestCycle.commitStaged` at dispatch
    admission, not write-ahead; `restoreUncommittedAutomatic` on refusal; `persistBaseCount` updated.
17. **`registerLiveAgent(chatId, agent, allowDeferred, wakeSteerIds)` BEFORE `runPiTurn`** (start steering
    poll drains synchronously; pending registry markers re-steered); `restorePendingDeliveries`.
18. `runPiTurn(...)` (background object); `usedToolCallIds = collectToolCallIds(merged)`; `updateFlushMs`
    (default 100; `LH_UPDATE_FLUSH_MS`); `onError` masking; `onSettleError`; `onSettleFailure`;
    `onFinish`. `registerTurn` (or `preparation.handoff`); **POST returns `{ok:true}` immediately**
    ("connection diet B"), closes; submitter attaches `GET /api/chats/[id]/stream`. `stagedAutomatic`
    awaits `requestCycle.admission` → **403 `"Automatic follow-up remains deferred in its queue."`**;
    `providerEventNote`; `LH_PROVIDER_EVENTS`.
19. **Failure paths**: `preparation && inputSaved` → `rememberTurnFailure(chatId,"Failed to start the turn")`
    + `{ok:true}` (answer already durable; teacher failure via retained stream notice; not replayed);
    pre-handoff `turnClaimed && !handedOff` → apply parked dismissal + unregister + release + **500
    `{"error":"Failed to start the turn"}`**; `preparation.signal.aborted` → **409**; `ChatInputError`
    → **400**; `compactionInFlight` → **409**; every pre-handoff exit releases ownership + closes waiting
    views. Settlement-failure → `onSettleFailure`.
20. **`retry` semantic** (`retryDrops`, `retry-failed-turn`): retry only a failed turn; `failedTail` walks
    back over `stopReason==="error"` assistants + `plan-block` + `side-question*`; stops at
    `compaction` boundary; `before` must exist and not be `assistant`; `ids` omitted from temporary agent
    history (`agentMessages` filtered); **failed attempts persisted**; append only messages past
    `persistBaseCount`; `retryDrops` vs `failedResponseAtEnd` ordering; **not mount-time replay, not
    automatic retry of arbitrary failures**; not retryable after compaction (`"This response cannot be
    retried after compaction..."`); `sideBudgetRetryDrops`. **Provider-response retry is explicit.**
21. **`stopReason === "length"` empty-response guard** (`guardEmptyLengthStream`, `isEmptyLengthResponse`,
    `normalizeEmptyLengthResponse`, `emptyLengthErrorMessage`): a teacher/prober/practice response at output
    limit with **neither nonblank text nor tool calls** → `stopReason "error"` + errorMessage, retryable;
    content + usage preserved; **partial text + truncated tool-call recovery unchanged**; applies to
    teacher/prober/practice (`src/agent/teacher-agent.ts`).
22. **Malformed question handling**: `questionCallsOf` status `streaming|answerable|malformed|failed`;
    `malformed` (`stopReason==="length"` | `argumentsError` | `!parseQuestionInput`); malformed question
    calls **persist** + `isError` result; **`retry-question`**; `hasUnresolvedQuestion` blocks;
    `malformedQuestionsOf`; question call in `error/aborted` generation not pendable; no result orphan
    synthesized for error/aborted. **Question `terminate` + stopper** (`questionResult`, `problemResult`,
    `concludeResult`, `makeQuestionStopper`, `finishTurn`); synthetic question-pose placeholder
    `"Question posed — ..."` `details:null`, **in-memory only, never persisted, never reaches model**;
    persisted-filter in `persistTurn`; `problemResult` (`"Problem posed..."`, `details:null`, **persisted**,
    not filtered); `concludeResult` (`CONCLUDE_ACK_TEXT`, not terminate); `PROBE_DONE_ACK_TEXT`;
    `invalidInputResult` (`"Invalid tool input for tool ..."`, `details {tool, problems}`, `isError`).
23. **`probe_done`**: matching successful result (call + result, not `isError`, `details.ok!==false`;
    `hasProbeDone`, `probeDoneResultIds`); ends prober turn; **queues probe-handoff steer** `steer_probe_<chatId>`
    `probe-handoff` `HANDOFF_TEXT`; **`probeHandoffOwed` recovery** (trailing concluded batch, no later
    learner input, no delivered handoff; same marker id + wake gates; `restoreProbeHandoff`, also via
    `/api/jobs` `listJobs` and idle wake); **restart-safe**; refused/no-op `probe_done` doesn't hand off;
    teacher constructed from `hasProbeDone(agentMessages)`.
24. **`dismissalConclusion`** (`concludedByDismissalPair`, `pendingProblemDismissalOf`): practice dismissal
    marker `problem-dismissed` + synthetic `conclude(outcome:"dismissed")` + ack (`call_conc_<id>`,
    synthetic stamps `provider:"synthetic"`, `model:"synthetic-conclude"`, `api:"faux"`, zero usage) prepended
    to next input; `CONCLUDE_ACK_TEXT`; UI-only marker filtered from model.
25. **`endsInDismissal`**: last meaningful message is dismissed question result or plugin cancellation;
    **dismissal pause**: no auto-wake; job deliveries held; continuation fold demands nothing; next user
    message is the wake; `endsInQuestionRecovery`. **Silent idle/parked dismissals record only dismissal;
    cannot pre-publish unchecked side exchanges into compaction history.**
26. **`runWithAbortGuard`** per tool call: `TOOL_TIMEOUT_MS = 30_000`, `TOOL_ABORT_GRACE_MS = 250`;
    parent run signal; abort `"Operation aborted"`; timeout `"Tool "<name>" timed out after Ns — result
    discarded"`; error tool result (`isError`); **nothing partial persisted for a tool that never returns**
    *(the pi-level tool result on error path — verify exact pi shape)*. **PARKED DISMISSAL ordering law**:
    applied after `persistTurn`, before `endTurn`.
27. **Parked dismissal** (`dismissal-park.ts`): mid-turn `POST /api/chats/[id]/dismiss` → **202 parked**;
    one per chat last-write-wins; applied `applyParkedDismissal` after persist, before `endTurn`;
    validation at apply time; `ChatInputError` → dropped silently; `emit("record-changed")`; also on
    `onSettleFailure` + pre-handoff `finally`; `preparePluginQuestionDismissal` + `abortTurn` for plugin;
    `dismissAppends`; `problem-dismissed`.
28. **`reconstructRequestCause`** (`nativeInputCause`): `foreground|background|ambiguous`;
    `learner|automatic|neutral|unrecognizable`; seen-id duplicate check; synthetic-conclude exception;
    `callPurpose.background` mutation in `prepareRequest` + `SubscriptionRequestCycle`.
29. **`SubscriptionRequestCycle`** (subscription providers; `chatgpt`, native subscriptions, Claude Code):
    `AdmissionScope`; `captured`/`beforeDispatch`/`noDispatch`; `commitStaged`; `restoreAutomatic`;
    `rejectLocalRequest` (local context refusal ≠ provider admission; no auth-recovery); event `hold` +
    `release`; `hold` agent_end; `finishNativeCycle` `settle|resumeForeground`; `admission` promise;
    `usageWasAdmitted`; `markUnadmittedUsage`; `connectionBackgroundAllowed`; `connectionScopeCurrent`
    ("Subscription admission cancelled"); `connectionBackgroundAllowed` recheck; `resumeForeground` retry;
    **`stagedAutomatic`**; `foregroundOwed`; `inheritedBackground`. (Deep detail belongs to 02.)

### 1.4 Turn liveness (`src/server/turn-liveness.ts`)

- **globalThis registries** (Next module-instance discipline): `__lhTurnRegistry`, `__lhTurnOwners`;
  `__lhTurnRuns`, `__lhTurnFailures` (`turn-runs.ts`); `__lhParkedDismissals`; `__lhJobAborts`;
  `__lhWakePipeline`; `__lhCompaction`; `__lhEventBus`; `__lhSideChatService`. **Single process; not
  cross-process locking.**
- `beginTurn(chatId, preparationOwner?)`: **false if already running**; clears turn failure; sets
  `preparing`; `inFlight[chatId]=now`; **`emit("turn-started")` after write**. `endTurn(chatId, owner?)`:
  owner-fenced; `emit("turn-settled")` only if entry present. `isTurnRunning`: **`MAX_TURN_MS = 30*60_000`
  (30 min) lazy eviction**; preparing owners pinned (no expiry while executing); eviction event-free.
  `handoffTurn`: preparing→ordinary TTL, reset timestamp, no re-emit. `isTurnOwner`.
- `claimPreparingTurn` (`turn-preparation.ts`): one stable outer `PiTurnHandle`; `waiting` views;
  `subscribe()` replays `settledTurnResponse` pre-handoff then real handle; `abort()` (preparation
  abort controller or real); `handoff`; `finish` fenced; never expires while executing; **private
  preparation registers before awaiting callback; rechecks ownership without await**.
- `turn-runs.ts`: `registerTurn`/`unregisterTurn(ownerHandle?)`/`runningTurn`/`abortTurn`
  (`not_running`→caller 409)/`rememberTurnFailure`/`turnFailure`/`clearTurnFailure`
  (clears on next `beginTurn`, session deletion, exit); **one per chat**; **unregister LAST**;
  **`turnFailure` never stores messages**; `settledTurnResponse(chatId?)`.
- `rememberTurnFailure` also on `onSettleFailure`, `preparation && inputSaved`, `applyParkedDismissal`-safe.
- `abortTurn` (POST `/api/activity/abort` kind `turn`): `handle.abort()`; `{ok:false,reason:"not_running"}`→409.

### 1.5 `runPiTurn` — `PiTurnHandle`, event log, replay, coalescing, abort (`src/server/pi/ui-stream.ts`)

- Returns `PiTurnHandle { subscribe(): ReadableStream<Uint8Array>, abort(): void }`.
- **Turn is a server-side background object; clients are views.** POST response + `GET /api/chats/[id]/stream`
  are both `piTurnResponse(handle)`. **Disconnecting a browser detaches a view; only `abort()` kills.**
- SSE dialect: `data: {json}\n\n`, terminal `data: [DONE]\n\n`; headers `text/event-stream`,
  `Cache-Control: no-cache, no-transform`, `X-Accel-Buffering: no`. Events are **pi `AgentEvent` verbatim**
  (`agent_start`, `message_start`, `message_update`, `message_end`, `tool_execution_start`,
  `tool_execution_update`, `tool_execution_end`, `turn_start`, `turn_end`, `agent_end`) **+ slim
  `message_update` (`{type, message}` only; `assistantMessageEvent` stripped — "wire diet")** **+
  `{type:"error", errorText}`** **+ `{type:"turn-settled"}`** (terminal, from `settledTurnResponse`).
  **`message_update` carries FULL partial; replace slot; no delta assembly.** `message_end` full final.
- **Per-turn memory event log**; `settled`; `updateSlots`; **COMPACTION LAW**: keep settled events verbatim
  + latest `message_update` per in-flight message (key `"message"`) + latest `tool_execution_update` per
  toolCallId; `message_end`/`tool_execution_end` free slot; **replay cost content once, never chunk count**;
  **live fan-out coalesced ≤1/flush window (default 100ms), latest wins, insertion-ordered; flushPending
  before boundary; last pending precedes [DONE]; `unref`'d timer.**
- `subscribe()`: attach-then-replay synchronously; replay compacted log; live; after settle `[DONE]`;
  `cancel` detaches only. `settleWith()` filters `role:"system"`; `remapSettled`; `questions.settled`;
  `onFinish(messages, isAborted)`; on error `onSettleFailure` then `onSettleError` then `error` then
  `[DONE]`; `reportedErrorText` not doubled. `settledTurnResponse`. **memory-only failure notice.**
- `sawAbort` on assistant `message_end` `stopReason==="aborted"`; `abort()` sets `sawAbort`,
  `requestCycle.abort()`, `agent.abort()`; **settlement persists partial output on abort**; `onFinish`
  still called `isAborted=true`. `agent_end` → settle + close. Loop-level throw → `onError` (masked) →
  `error` → settle + close; never double-settle. `requestCycle` `bindRelease`/`hold` + `resumeForeground`
  loop; `do..while(!sawAbort)`.
- **TOOL-CALL ID UNIQUIFICATION (Lacan fix)** (`call-ids.ts`): `ToolCallIdUniquifier` seeded
  `usedToolCallIds`; per-message tables keyed by object identity (WeakMap); per-assistant-message epoch;
  `claim` mints `${orig}~2`,`~3`,...; rewrites assistant toolCall + paired toolResult + `tool_execution_*`
  + `turn_end` + `agent_end`; **`remapSettled` only this turn; history never rewritten; legacy dupes heal
  at fold `newest-first`; pi synthesizes ids for id-less providers**; `collectToolCallIds`.
- **Provider stream errors ride message verbatim** `message_end stopReason "error" + errorMessage`;
  **loop-level failure** `{type:"error", errorText}` masked by `onError`
  (`"An error occurred."`; `chatGPTStreamError`; `nativeSubscriptionError`; console.error);
  **tool-input validation never routes through onError** (rides `isError` result). `onSettleError`
  `settlementErrorText` = `TurnPersistenceError.message` `"The reply could not be saved."` else `"An
  error occurred."`.
- **Plugin question ledger** (`pluginQuestionLedgerFor`, `questions.wire`, `questions.settled`):
  private per-Agent proof of native execution; pose-ACK suppression from every carrier; `lhQuestions`;
  `lhQuestionOccurrence`. (Detail in 05.)

### 1.6 Settlement (`persistTurn`, `src/server/turn-service.ts`; called in `onFinish`; ordering)

**`persistTurn(chatStore, chatId, baseCount, turnMessages, isAborted)`** (`TurnPersistenceError` wraps;
`"The reply could not be saved."`): slice past `baseCount` (= `persistBaseCount`, retry temp-prefix-aware);
filter unsaved null-detail question placeholders; **filter non-error `QUESTION_TOOLS` `toolResult`**;
**stamp `id` `msg_<base36-time>_<8hex>`**; **`planBlocksFor`** one `plan-block` per turn's last successful
`plan_init` (idempotent `planCallId`); `saveMessages(...record.messages, ...stamped, ...blocks)`;
**persists even when aborted**; `isAborted` passed; returns stamped.

**`onFinish` order** (`chat-handler.ts`): filter admitted side ids → `persistTurn` → `noteSteersDurable` →
append `TurnUsage` (`appendTurnUsage`, idempotent `turnUsageId`, `messageId`=first new assistant,
`model`, `steps`, only if steps>0; `crypto.randomUUID()` id) → **graph gate** `triggerExtraction` (not
practice; `extractionEnabled`; `requestCycle.dispatched`; fresh `extractionChunkTokens`; `NODE_ENV!=test`;
`coverageOf`; skip `ModelsNotConfigured`/`ProviderKeyMissing`; `uncoveredTokens < chunkTokens` skip) →
**`applyParkedDismissal`** → `releaseOwnership` (`preparation.finish()` or `endTurn`+`unregisterTurn`) →
`unregisterLiveAgent` → `settleSteers(...,false,...)` → `reconcileUserSteers` → **`kickCompaction`**
(`NODE_ENV!=test`; not `pendingSideBudgetError`; `requestCycle.dispatched`; fresh settings; own model
kick; `canStart`). **`onSettleFailure`** instead on settlement throw: retain `turnFailure`, parked
dismissal, release, unregister, reconcile. **`endTurn` last** (durable truth before `turn-settled`);
**unregisterTurn last**. **`turn-settled` ≠ disk-write proof.**

### 1.7 Stop reasons / failure model

`stopReason`: `stop | length | toolUse | error | aborted`. Provider/stream errors → `stopReason:"error"`
+ `errorMessage`, persisted, **not executed tools**, pi filters at conversion; no orphan result
synthesized for `error`/`aborted`. **Abort** (`agent.abort()`): `stopReason:"aborted"`, partial content
persisted, dangling question calls get `INTERRUPTED_TEXT` at provider conversion, **not** retryable via
`retry` (`failedTail` collects `error` only) but conversation resumes from record. `endsInFailedTurn`
(stopReason `error`, not aborted); `failedResponseAtEnd`; `failedTail`. `INTERRUPTED_TEXT` =
`"The question was interrupted — the learner never answered; continue without holding a result for it."`
**`failed reply writes surfaced before terminal; not masquerading successful empty turns`; write-ahead
failure refuses inference.** **App-quit mid-turn**: registry memory-only; write-ahead + liveness TTL +
mount reattach recovers.

### 1.8 `needsContinuation` / mount continuation (`src/core/native-messages.ts:1064`; `session-core.ts`)

Record ends on un-consumed tool results (trailing contiguous `toolResult` batch; owning assistant has
calls; **all answered**; not dangling question; not plugin `answerable`/`unreadable`; **not
endsInDismissal**; **not endsInQuestionRecovery**; **`probeHandoffOwed` is separate**); client `continueIfOwed`
sends `{type:"continue"}` if ready + not `automaticContinuationBlocked` + no error; **mount continuation
is never permission to retry a failed turn**; `sendAutomaticallyWhen` is **quiz/ask-only** for jobs...

---

### 2. Streaming

### 2.1 `/api/chats/:id/stream` replay + live fan-out

`GET` → 404 unknown; `runningTurn(id)` → `piTurnResponse` else `settledTurnResponse(id)`. `POST /api/chat`
accepted input returns `{ok:true}`; submitter attaches same wire. **Prepared turns** outer handle;
**`turn-settled` + optional preceding `error` + `[DONE]`**; `turnFailure` precedes terminal.

### 2.2 `/api/events` notification channel (`src/server/events-stream.ts`, `src/core/events.ts`)

**Separate window-level** SSE; one per window; **notify-then-fetch** (frames carry type + tiny payload;
consumers fetch canonical `/api/chats/:id`, `/api/jobs`, `/api/activity`, etc.); **no durable replay**;
reconnect → resync; `: ping` every **25s**; `cancel` unsubscribes; `emit` snapshot + per-listener isolation;
`globalThis` bus; **no payload versioning**; **live turn's terminal controls settlement adoption so
notification fetch doesn't overwrite partial**; `SERVER_EVENT_TYPES` exactly:
`turn-started`, `turn-settled`, `jobs-changed`, `activity-changed`, `chats-changed`, `sources-changed`,
`subscriptions-changed`, `record-changed`, `compaction-changed`, `side-chats-changed`, `plugins-changed`,
`plugin-message`. (Payloads in `events.ts`.)

### 2.3 `chats-changed` silence law; `record-changed`

`chats-changed` only list-shape (create/rename/delete); content writers silent; `record-changed` for
turn-less record writes (dismissal, artifact-ui, compaction marker, side...). `side-chats-changed`;
`compaction-changed {chatId, running}`; `jobs-changed {chatId?}` post-write.

### 2.4 Client session model (`components/session-core.ts`)

**`SessionModel`** pure state machine (no React); `SessionStatus` `ready|submitted|streaming|error`;
`reconciliation` `ready|syncing|failed`; `readyRef`; `evaluating`; `automaticContinuationBlocked`.
`base` (canonical server) + `tail` (optimistic + streaming); `streamingIds`, `streamingMessageId`
(single in-flight assistant slot; `c_` local ids; `localId`); `incompleteUsageIds`; `executions`;
`unconfirmedAnswers`. **Single live consume** (`consumeAbort`; `latestRequest`); `connectionGeneration`.
- `applyWireEvent`: `error`; `agent_start` clears error + `automaticContinuationBlocked=false`;
  `message_start/update/end` replace slot; non-assistant upsert by id (base-skip); `tool_execution_end`
  executions; `turn_end` append results; `turn-settled`. **`tool_execution_end` after validation**;
  question placeholder ignored downstream. **apply `tool-input` raw always.**
- `send(input, ...)`: ready/reconciliation gates; plugin-pending checks; `answer` `questionKey` identity;
  optimistic appends; `postInputEvent`.
- **`postInputEvent` 409 identity-retry**: re-POST **same body**; poll `turnInFlight` (`/api/jobs`);
  `TURN_POLL_MS=500`, `TURN_WAIT_MAX_MS=30_000`; **bounded**; abortable; **plugin-question-answer &
  plugin-problem-submission excluded** (no automatic re-grading); `STREAM_DROPPED`.
- **Reattachment `resumeStream(refetchRecordFirst=true, allowRecovery=true)`**: attach-first;
  clean-slate; `readRecord(allowInFlight, recoveringDrop, tolerateHttpFailure)`; fetch `/stream`;
  `consumeStream`.
- **ONE recovery attachment**: `consumeStream` on premature EOF/`StreamReadError` **with `sawDone=false`**
  → `resumeStream(true,false)` once; `allowRecovery=false` second; repeated transport failure → error;
  `recoveringDrop`. **Never resend learner input.** `StreamReadError`. **read-only recovery.**
- `reconcile()` shared canonical read; `canonicalIssued`/`canonicalAcknowledged`/`canonicalEpoch`;
  `readRecord` adoption `replace|append|none`, staleness, `allowInFlight`, `mode!=="none" && imagePostOwner`,
  **append-only adoption** `appendMessages`, `absorbed` (`c_`), `forgetResolvedDrafts`, `readStats`
  `?view=stats`, `recoveringDrop`, `tolerateHttpFailure`, `isCurrent`.
- `consumeStream` terminal `sawDone`, `sawEvent`, `reconcile()` then ready + `onReattachSettled`.
- **`stop()`**; `settled`; `clearError`; `dismiss*`.
- **Question drafts survive optimistic unmount in memory**; **uncertain submissions reconcile saved record
  + running state before resending, scoped to same question occurrence**; `adoptRecord`; `appendMessages`.
  (Plugin question retry never automatic.)

### 2.5 Provider-side retry (Pi) vs app-level

Pi provider streaming has its own internal retry *(Pi-internal; not re-specified; not app retry)*. App
adds **no automatic retry of arbitrary failures**; explicit `retry`, `retry-question`, malformed
question re-issue, side `retry`, job respawn/`recoverStaleJobs`, `SubscriptionRequestCycle` resume,
`restoreProbeHandoff`, `applyParkedDismissal`, `rememberTurnFailure`, `single recovery attachment`,
`409 identity-retry`. **Pi filters `error`/`aborted` assistants at conversion.**

---

### 3. Native message model

### 3.1 `LhMessage` (`src/core/native-messages.ts`)

`UserMessage | AssistantMessage | ToolResultMessage | LhMarkerMessage` **+ `id`** (`msg_...`;
`newMessageId`); app-only `cliContextWindow?`, `lhQuestions?`, `lhQuestionOccurrence?` (never wire);
pi fields `role`, `timestamp`, assistant `content`, `api`, `provider`, `model`, `usage`, `stopReason`,
`errorMessage?`, `thinkingSignature`, `responseId?`, `argumentsError?` *(pi)*; **record IS agent state**
(`state.messages=record.messages`); **no persisted system message** (Pi synthesizes `SystemMessage` at
`messages[0]`, never saved; `toLlmMessages` preserves leading system as request chrome, carried ahead of
compaction head); **versioned `ChatRecord`**. Content blocks `text|thinking|toolCall|image`
(+`send_to_user` toolCall producing text). **`asAgentMessages`.**

### 3.2 `LhMarkerMessage` custom types (`role:"custom"`, `{id, customType, content, display, details,
timestamp}`; model face `content`, `details` UI-only): `graph-context`, `probe-handoff`, `subagent-steer`,
`subagent-abort`, `plan-block`, `practice-thinking`, `plugin-problem-submission`, `practice-next`,
`problem-dismissed`, `compaction`, `side-question`, `side-question-told`. (`side-question-told`
accepted/neutral on read; **not currently emitted**.) Marker texts single-sourced `core/contracts`:
`HANDOFF_TEXT`, `CONCLUDE_ACK_TEXT`, `NEXT_PROBLEM_TEXT`, `THINKING_LABEL="Your thinking"`,
`COMPACTED_HISTORY_HEADER`, `NEXT_PROBLEM`, `PROBE_DONE_ACK_TEXT`, `CONCLUDE_ACK_TEXT`, `SEND_TO_USER`.
**plan-block content `""`; UI-only.** `practice-thinking` images project; `plugin-problem-submission`
`nativeAnswerContent`; `side-question` `expandCitationsForModel`.

### 3.3 `toLlmMessages` (the ONE model-facing seam; `agent.convertToLlm`; never throws)

- strip `id`, `cliContextWindow`, `lhQuestions`, `lhQuestionOccurrence`.
- `user`/`assistant`/`toolResult` verbatim (signatures, usage, provider, model).
- custom → user message with `content`; filter `plan-block`, `problem-dismissed`, empty `side-question`,
  `compaction` when head resolved; `plugin-problem-submission`, `practice-thinking` (+images),
  `side-question`, etc.
- **COMPACTION CUT**: `activeCompactionOf` newest `compaction` marker with `firstKeptMessageId`;
  `keptIndexFor` (-1 → full-history fallback); emit `[COMPACTED_HISTORY_HEADER + summary]` once at top;
  slice from kept; skip `compaction` in retained tail; `keptIndexFor` never throws. Leading system first.
- **Dangling-call repair**: for `stopReason` not error/aborted assistants, for each `toolCall` with no
  matching result (incl. exact plugin-question `pluginQuestionResultMatches`; `readPluginQuestionMessageAnnotation`
  `absent|attempt|posed|unreadable`; `readPluginQuestionCancellation`; `answered` newest-first +
  `resultIdsFrom`), synthesize `toolResult` `INTERRUPTED_TEXT`, `isError:false`, paired; **no orphan for
  error/aborted**; **contract never throws.**
- **Citations**: `expandCitationsForModel` for user + `practice-thinking` + `side-question` + answers.
- **leading `SystemMessage`**; `nativeInputCause`/`reconstructRequestCause` operate pre-`toLlmMessages`.

### 3.4 `projectView` (`src/core/view.ts`; client-safe; pure)

- Grouping: consecutive assistant+toolResult into one assistant group; bounded by user/marker; group id
  first assistant id; `step-start`; reasoning partitioned first (stable); `LhViewMessage`; `LhViewPart`.
- Tool states `input-streaming → input-available → output-available|output-error`; `rawInput`,`errorText`;
  `result`; live `LiveTurnState {executions, inFlight, streamingIds}`; **streaming positive evidence**;
  **dock mounts only on clean `tool_execution_end`**; **question/problem placeholder fork**;
  `tool-<name>`; `data-*` parts; `send_to_user` → text; failed `send_to_user` error path; `conclude`
  `reveal`/`problemInput`; plugin question `pluginQuestion`,`pluginProblem`; `sourceMessageId`,
  `sourceContentIndex`. **`data-compaction-cut`** at first kept; `data-compaction` moment;
  `data-plan-block` spliced after last successful `plan_init`; `data-probe-handoff`, `data-graph-context`,
  `data-subagent-artifact`, `data-subagent-aborted`, `data-plugin-problem-submission`,
  `data-practice-thinking`, `data-practice-next`; `problem-dismissed`/`side-question*` not rendered;
  empty settled dropped. (Rendering details in 06.)
- `QUESTION_TOOLS = quiz, probe, ask_user_question, explain, recall`; `toolQuestionKind` `quiz|ask|explain`
  (probe→quiz, recall→explain); `JOB_TOOLS research,demo,visual`; `TOGGLEABLE_TOOLS research,demo,visual,
  pdf`; `WRITABLE_TOOL_KEYS + explain`; `findPendingToolCall`; `pendingQuestionOf`; `danglingQuestionOf`;
  `questionCallsOf`; `malformedQuestionsOf`; `hasUnresolvedQuestion`. **`QuestionAnswerData`** full shape;
  `compactAnswerForModel` (model-only reduction; `details` keeps full). `answeredCallIds`.
- **`tool-parts` parse-don't-cast**: `boundaryParse` TypeBox `Convert`+`Check`+`Clean` mirror;
  `healEncodedArguments`; `parseQuizInput`/`parseAskInput`/`parseExplainInput`/`parseQuestionInput`/
  `parseProbeDoneInput`; `quizInputProblems`/`askOptionProblems`/`explainInputProblems`; **display-only
  recovery never changes persisted args/identities/grading**; `docs/tool-content-recovery.md`;
  `withArgumentHeal`/`healToolRecord` at boundary; `invalidInputResult`. `QUESTION_TOOLS`.
- **Tool execution** `serverExecute`, `toToolResult`, `ToolInputError`, `runWithAbortGuard`
  (`TOOL_TIMEOUT_MS=30_000`, `TOOL_ABORT_GRACE_MS=250`); `questionResult`, `problemResult`, `concludeResult`.
- **`subagent-steer`** `SteerMessage`; `buildSubagentSteer`, `buildAbortSteer`, `buildJobFailureSteer`,
  `buildProbeHandoffSteer`, `steerDelivered`, `SteerDetails`, `SubagentResultMeta`, `SubagentArtifactData`;
  `setSteerUiInverted`. (§4.)

### 3.5 `input-events` appends (`inputAppends`, pure; orphan discipline)

`answer`→ dangling question + `newAnswerResult`; `text`→ `dismissalConclusion` + `newUserMessage`
(+images); `continue`→`dismissalConclusion`; `retry`→`[]`; `retry-question`→`questionRecoveryAppends`;
`thinking`→ active problem + `dismissalConclusion` + `newThinkingMessage`; `next`→ practice +
`dismissalConclusion` + `newNextMessage`; plugin canonical; **`steers`→`filter(steerDelivered)`**.
`dismissAppends`; `assertPluginQuestionInputAllowed`; `assertNativeSubmissionTarget`.
`newAnswerResult` `nativeAnswerContent` `compactAnswerForModel`, image channels `answer|thinking|
readingThinking` + labels, `details` full; `isError:false`. `newHandoffMessage`, `newGraphContextMessage`
(≤64 picks), `newPlanBlockMessage`, `newProblemDismissedMarker`, `concludedByDismissalPair`,
`newNextMessage`, `newThinkingMessage`, `newUserSteer`. `nativeInlineImageContent`.
**QUESTION_TOOLS results adjacency** provider-shape law.

### 3.6 `QUESTION gate` (`src/core/pending.ts`, native `danglingQuestionOf`)

`hasUnresolvedQuestion`, `questionCallsOf`, `pendingQuestionOf`, `danglingQuestionOf`,
`pluginQuestionCallsOf`, `pendingPluginQuestionOf`, `danglingPluginQuestionOf`, `isLiveQuestionPlaceholder`;
**`stopReason` pending→streaming; length/argumentsError/parse→malformed; error/aborted→failed; answered
not counted; plugin-annotated excluded; newest native assistant only; siblings in call order; first
answerable = dock subject; scan newest-message-first parts-forward.** `stopReason==="pending"`.

### 3.7 `retry-question`/`malformed`, `retry`, `retryDrops`, `failedTail`, `retry-question`. See §1.3.

### 3.8 Phase (`src/core/phases.ts`): `probe → plan → teach`, `phaseAt3Lh`, `ChatListItem`. (Detail in 06.)

### 3.9 Session markdown export, `sessionMarkdown`, `session-core` adoption. `commit-positions`. (Appendix A.)

---

### 4. Background jobs and delivery (`src/server/jobs.ts`, `src/agent/subagents/*`, `src/core/contracts/jobs.ts`)

### 4.1 Job record (`JobStore`, `data/jobs/*.json`, tab-indented, atomic; `CURRENT`; `src/store/jobs.ts`)

`JobRecord {id job_<...>, kind research|demo|visual|pdf|plugin, chatId, toolCallId, input?, delivery?{kind
result|abort|failure, status pending|delivered}, status running|done|error, activity, createdAt, updatedAt,
result?, error?, usage?:JobUsage, plugin?:PluginJobMetadata}`. **worker computation vs session delivery
separate**; `JobUsage {model, inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens,
reasoningTokens, cacheWrite1hTokens?, calls?:CallUsage[], steps, lastStep?}`; `accumulateJobUsage`
(`sumIfAny` undefined-preserving; `cacheWrite1h` unknown propagation; per-call `calls`; `steps`+1);
`piUsageToStep`; `KIND_ROLE research→researcher, demo→demoBuilder, visual→visualMaker, pdf→pdfReader`;
**ROLE_SLOT researcher→cheap, demoBuilder→cheap, extractor→cheap, auditor→cheap, visualMaker→vision,
pdfReader→vision, prober/teacher/sideQuestion→strong**. `CreateJobInit`, `JobPatch` immutable identity.
**Single-process coordination over JSON; not transactional queue; not exactly-once provider execution;
one server owner.** `jobs-changed` post-write. `listJobs` newest-activity-first. `findJobByToolCallId`
dedup. `writeJob` atomic; plugin-linked strict `0o600` + fsync + no in-place fallback; `deleteJobsForChat`;
`isJobLive`; `fireJobAbort`; `unregisterJobAbort`.

### 4.2 `createJobRunner` (`src/agent/subagents/runner.ts`)

- Job tools create job (dedupe `toolCallId`) + `spawn` fire-and-forget; **ack `Dispatched (job X). ...`**
  `RESEARCH_ACK/DEMO_ACK/VISUAL_ACK/PDF_ACK`; **model told not to wait/poll**; `input` saved before spawn;
  `resolveInput` (dispatch → saved → transcript `toolCall` scan). `serverExecute`.
- `runJob(jobId, input?)`: only `status==="running"`, builtin kind; `pickEngine` (test override →
  `engineFor(role)` fresh; `modelsNotConfigured`→`refuse`; `providerKeyMissing`→`refuse`); `makeLoopContext`
  (`AbortController`, `registerJobAbort`, `onUsage` fold + `updateJob({usage})` merge-patch); `KIND_RUNNERS`;
  `stillRunning`; **`refuse` → honest kind-shaped failure + `finishJob`**; **`finishJob` atomic terminal +
  `delivery pending` + `deliver(buildSubagentSteer)` without waiting**; aborted job (`status!=="running"`)
  no result/steer; `unregisterJobAbort` + final usage write in `finally`; `recoverStaleJobs` respawn.
- **Failure shapes** `isSubagentFailure`; research `Research failed:`, pdf `PDF failed:`, demo empty
  html `FAILED:`, visual empty svg; `steerText` model-facing; `JobStatus error` + activity `failed`.
- `runSubagent` (`pi-run.ts`): stateless Pi `Agent`; `convertToLlm` default; `finishTurn`
  `maxTurns`/`shouldStop`; `workerRequestStream` **process-global FIFO** `agent.workerRequestConcurrency`
  **default 8** `DEFAULT_LIMIT`; `validLimit` positive safe integer; `configureWorkerRequestAdmission`;
  `refreshWorkerRequestAdmission` (increase drains; decrease no cancel); queued cancellation;
  **release permit when request ends, before tools/child waits**; `bypassWorkerRequestAdmission`
  (compaction); **`AbortSignal.any`**; `usageWasAdmitted`; `markUnadmittedUsage`; `onUsage` only
  admitted `message_end`, not aborted; error → throw; **AbortError**; `runSubagent` error/aborted;
  `unknown invalid values rejected not clamped`. **Concurrent worker requests gate scope**; which
  requests share pool vs excluded (see architecture).
- **Side questions excluded**; **compaction `bypassWorkerRequestAdmission`**; **direct teacher/prober/
  practice excluded**; `purpose` not classification.

### 4.3 Steer contract (`SteerMessage`, THE ASYNC PROTOCOL)

`SteerMessage = LhMarkerMessage`. `steer_<jobId>`, `steer_probe_<chatId>`. `customType subagent-steer`
(result + `details{jobId,kind,toolCallId,result,ui?}` + model text `steerText`) / `subagent-abort`
(`aborted:true` `abortText`, or `failure` `buildJobFailureSteer`; same id space; `content` single-sourced).
**deterministic id IS idempotency key** `steerDelivered`. **Model-facing `content`; `details` UI-only;
no invented result; no learner-abort fabrication; no replay legacy terminal.** `subagent-abort`...
`setSteerUiInverted`. **`probe-handoff`** no job; `restoreProbeHandoff`; `probeHandoffOwed`. See §1.3.

### 4.4 Wake pipeline (`deliverJobResult`, `pump`, `settleSteers`, `registerLiveAgent`, `noteSteersDurable`, `restorePendingDeliveries`, `recoverStaleJobs`)

- **one registry per chat**; `QueuedSteer {steer,promise,waking?,wakeAgent?,deferred?,handedTo?}`; **dedupe
  by id**; **per-chat serialized pump** (`pumping`); **one logical delivery per id**; arrival order.
- **VEHICLE 1 LIVE RUN**: `agent.steer`, `steeringMode:"all"`; pi polls at turn boundaries (after
  assistant+toolResults; **never between toolCall and result**; **also at run start**; **finishTurn ends
  before steering poll → question-terminated run doesn't inject; strands → pending**); `handedTo`;
  no `probe-handoff` on live; `automaticFollowUpAllowed` (`connectionBackgroundAllowed`); `registerLiveAgent`
  before `runPiTurn`; `restoreUncommittedAutomatic`. In-run injection rides live stream; persisted by
  that run's settlement. **Main requests never wait for helper; no extra teacher call.**
- **VEHICLE 2 IDLE WAKE**: `waitForIdle` (no turn + no dangling question + queue non-empty;
  `POLL_MS=400`; **`GRACE_MS=750`** recheck; re-fetch after gates); `restoreProbeHandoff` first;
  `waking`; **ONE `turnRunner(chatId, {type:"steers", steers})` carrying EVERY pending marker**;
  same turn composition (write-ahead, liveness, extraction); `noteSteersDurable`; **403→parked**;
  **409→clear `waking`, `RETRY_BACKOFF_MS=[500,1000,2000,5000]`, re-loop**; 403/409 doesn't append;
  **200 alone ≠ durable receipt**; `deferOrReject`; **`deferred` on failed start + handed; job stays
  pending, no timer, no visible error; `orphaned`**. **steers excluded from own live handoff (`waking`).**
- **HOLD GATES**: `automaticFollowUpAllowed` (background consent; never cancel in-progress; `onSubscriptionChange`
  re-drain unconsumed; `automaticDeferred`); `deferred`; `waking`; `handedTo`; no live+turn;
  no `hasUnresolvedQuestion`; **`endsInDismissal` hold**; **`endsInQuestionRecovery` hold**; pending
  plugin question; parked dismissal; probe handoff rules; `connectionBackgroundAllowed`. **Pending questions,
  pause, consent, admission races hold delivery.** **Silent idle/parked dismissals can't pre-publish.**
- **COMPLETION `noteSteersDurable`**: called after canonical conversation persistence; `steerDelivered`
  marker in saved record → `finalizeSteer`→**`finalizeJob` delivery→`delivered`** (failure only logged;
  never replay); reconcile queue; `completeEntry`. **A saved marker acknowledges delivery, not HTTP
  acceptance or stream visibility.** `settleSteers` (delivered resolve; undelivered `handedTo` cleared +
  `wakeHere`; `deferred` on failed+handed job; re-pump); `reconcileUserSteers` (memory-only user steers).
- **RECOVERY**: `restorePendingDeliveries` (registerLiveAgent + `recoverStaleJobs`; rebuild from stored
  `delivery`; `buildAbortSteer`/`buildJobFailureSteer`/`buildSubagentSteer`; `steerDelivered` finalize;
  `notify plugin fallback`... `live plugin` skip; **legacy terminal without delivery never replayed**;
  `normalizeLegacyResult`); `recoverStaleJobs` `SWEEP_THROTTLE_MS=30_000` lazy off `/api/jobs`;
  `NODE_ENV!=test`; **`isJobLive` orphan**; re-check not turn running; **orphan `status==="running" &&
  !result` respawn** (`jobRunner.runJob`, activity `"recovering: re-running"`); pending restore + pump;
  **plugin `recoverPlugin` from canonical task records, never replay plugin code**; **restart recovery;
  known pending obligations; builtin worker respawn**; **not guaranteed exactly-once**. `restoreProbeHandoff`.
- **`setTurnRunner`, `setJobRespawn`, `setPluginJobRecovery`.**
- **Session deletion `discardChatDeliveries`, `clearTurnFailure`, `sideChats.stopAll`, `jobStore.
  deleteJobsForChat`; deleting session discards obligations; never wakes deleted chat.**
- `settleSteers(failed=true)`... `noteSteersDurable`... `userSteers` memory-only (lost on restart).

### 4.5 Composer mid-turn steering (`POST /api/chats/[id]/steer`, `prepareAndSteerChat`, `steerLiveChat`)

**not a turn; not follow-up; no live turn → 409**; `UserSteerInput {type:"steer", id client-minted
steer_<...>, text, images?}`; `newUserSteer`; `prepareSubmissionImages`; `submissionImagePolicyKey`;
**no await between identity/policy check and handoff**; recheck; `submission-stale`→**412**; `settled`
→409; registry copy `userSteers` (memory-only, `handedTo`); `reconcileUserSteers`; `restoreUncommittedAutomatic`;
`settleSteers`; **pi steering queue verbatim; persisted by settlement; stranded rides next run**;
`handOffEligible`. **Steering vs follow-up**: steering only inside a run; job markers vs user steers separate.

### 4.6 `dismissal`, `park`, `artifact-ui`. See §1.3, Appendix A.

### 4.7 Abort (`POST /api/activity/abort`)

kind `job`→`abortJob` (not_found→404, not_running→409, aborted→200; `status error "Aborted by learner"`,
`activity aborted`, `delivery kind abort pending`, `fireJobAbort`, `buildAbortSteer`, `normalizeLegacyResult`;
**only computing workers abortable; completed cannot; pending delivery still delivered; usage saved in
`finally` merge**); kind `plugin-worker`→`abortPluginWorkerActivity` (404); kind `turn`→`abortTurn`
(409 not_running); kind `extraction`→`abortExtraction` **idempotent 200**. id regex `^[A-Za-z0-9:_-]+$`;
400. **`NOT only computing workers in Background agents / accept abort`.**

### 4.8 `/api/jobs` + `/api/activity` + `/api/graph/status`

`/api/jobs?chatId=...` → `{jobs, turnInFlight}` + `recoverStaleJobs` (`listJobs`); `/api/activity` →
`activityFeed` `{jobs(running only+costUsd+title+contextLimit), pluginWorkers, extractions, graphRevision}`;
`/api/graph/status` → extraction `{id, chatId, title, phase queued|extracting|waiting|auditing|merging,
startedAt, usage, part}`. `activity-changed`, `jobs-changed`. **NOT in-flight teacher turns in activity.**

---

### 5. Side chats (`src/server/side-chat.ts`, `src/core/side-chat.ts`, `src/server/side-context-budget.ts`, `src/agent/side-chat.ts`)

### 5.1 What a side answer is

**Not an application turn.** `sideChats` `SideChatService` global. `createSideChatService`. One **tool-less
streamed call** per conversation on session's selected model (`resolveSideQuestionSpec`, `sideQuestion`
role; `models_not_configured`/`provider_key_missing` **503**; `refreshConnectionCatalog`; `piEngineForSpec`;
`sideUsageAdmitted`; `streamSideAnswer` `pi-ai` direct; **no agent loop, no tools, no Claude session
identity** (except `sessionId` for OpenCode Go; not Claude Code)); **no main-turn liveness; checks/problems/
main turns don't block; `beforeAsk=awaitCompaction`**; **model/key readiness**. **Side model isolated**
(`composeSideChatInstructions`, `side-chat` fragments + shared voice/accuracy/formatting + side-only
brevity + overrides; `SIDE_BASE`, `SIDE_STYLE`). **lesson as QUOTED DOCUMENT** `sideChatLessonDocument`
(not internal tool traffic, **not compaction summary**; `<lesson>`, `<passage>`, `activeCompactionOf`
cut; **private summary not supplied**; **SPOILER RULE** open check + active problem omit answer key/
explanation/committed solution/solutionReveal; answered full; `questionDisplayOptions` deterministic
shuffle; plugin opaque; `sideSegmentId`). `sideChatModelTurns` (own thread once separately; `working`;
`quotes`, `quoteCitations`, canonical citation `collectCitations`, `sideSegmentId` match; `anchorPointsAtProse`;
`textPartCount`; `send_to_user`; failed outputs). **fixed side-only brevity.**
- `SideChatThread {id, anchor, open, createdAt, messages, contextSnapshot?}`; `SideChatAnchor
  {messageId, partId <messageId>-t<n>, blockIndex, blockText}`; `SideChatMessage {id, role user|assistant,
  text, quotes?, quoteCitations?, at, model?, requestId?, stopped?, pending?, error?}`; `ChatRecord.sideChats`.
  `sideSegmentId`; `sideEntryPoints`; `newSideThread side_<messageId>`; `newSideQuestion`.
- Input `SideAskInput`, `parseSideAskInput`: `SIDE_QUESTION_MAX_CHARS=8000`, `SIDE_QUOTES_MAX=5`,
  `SIDE_QUOTE_MAX_CHARS=4000`, `ID_RE ^[A-Za-z0-9_-]{1,128}$`, `requestId`, `retry`, `working`,
  `quoteCitations`, `threadId`/`anchor`; `SideChatInputError`→400. `parseSideOpenInput`.
- `sideConversationEntries` re-exported; `sideChats.list`, `ask`, `watch`, `snapshot`, `setOpen`, `stop`,
  `stopAll`, `settled`.
- **wire**: `POST /api/chats/[id]/side-chats` **NDJSON `application/x-ndjson`** `SideStreamEvent
  {thread|text|done|error}` `{type:"thread"}`, `{type:"text", full text so far replace}`,
  `{type:"done", thread}`, `{type:"error"}`; `text` slot replace; **partial on stop saved `stopped:true`;
  error saved `error`; interrupted `"Reply interrupted before completion"`**; `answering`; `watch`
  attach; closing detaches not kills; **stop keeps partial; `stop`→409 nothing running**; `requestId`
  dedupe; 409 if running; `stopAll` on session delete.
- **Closing hides; saved reopenable; not silently changes conversation; go-to-current separate history;
  per-thread drafts; docking; `side-chats-changed`; `record-changed`.** (UI in 06.)
- **Side answer usage recorded `appendTurnUsage` `turns`** under answer id `provider:id`, one `CallUsage`,
  `usageWasAdmitted`, `sideUsageAdmitted`, `catch` deleted; `at`. **`stopped` partial no usage fabrication.**
- Side error doesn't affect main; `catch` save error → `error` broadcast.
- **Hard context check**: estimated tokens `ceil((instructions+turns)/4)` vs `contextWindow -
  min(COMPACTION_RESERVE_TOKENS=16384, maxTokens)` → **400** "exceed...context window". (§5.3 main check.)

### 5.2 Durable side + main-context delivery ("delivery watermark" contract; `docs/architecture.md`)

**Side answer is durable `ChatRecord.sideChats` independently; NOT automatically a main turn.** Main
requests append **attributed custom `side-question` entries** **without changing earlier native history**;
**raw side exchanges already durable; main input write-ahead; raw exchanges not re-saved.**
`sideConversationEntries(record, after)` (`after` incl. newly appended results adjacency):
- **gather NEW raw exchanges from ALL conversations incl. older steps** at main-turn start + before each
  subsequent internal model call; `recorded learner–helper conversation update`; `Conversation`; `Learner`/
  `Helper`; `quoted`; status suffixes `(continued reply)` suffix-append vs `(updated wording...)`;
  `(reply status update)`; `[still generating...]`, `[stopped...]`, `[failed/interrupted...]`,
  `[now complete]`; user-role reference not tutor replies; not new learner submissions; `nativeInputCause`
  `side-question`→neutral. `revisions`, `exchange_<thread>_update_<n>`, `present`, `append`.
- **ledger from immutable entries**: `sideDeliveryLedger` reads `details.updates ?? details.snapshot`
  `append`; **delivery watermarks stored IN immutable native entries, atomic with text; survive restart
  and compaction; full native history not dropped; unadmitted/failed can't consume.** **no mutable UI-thread
  cutoff**; `contextSnapshot` legacy seeds; `side-question-told` read. `isSideQuestionMarker`; **never
  rewrite published text; non-prefix → updated wording not silent replacement; partial + suffix +
  terminal status never re-adds prefix; restart/save-failure published partial `pending` then marked
  `pending:false error "Reply interrupted before completion"` once.** **sibling questions defer until all
  native results adjacent.**
- **internal updates** via SDK `prepareNextTurnWithContext` + `contextUpdates`; `fitSideContext`; normal
  lifecycle after tool results; first call + admission-recovery `beforeCycle` `contextUpdates` + `steer`
  **no extra provider request; doesn't interrupt active call; no extra teacher; persists with running turn;
  existing settlement/failure**.
- **pre-turn compaction trigger includes prospective side exchanges; summarizes only already-saved history,
  not new exchanges.**
- **final request validation** `validateContext` after prepared references + drained steering on initial +
  internal calls vs model input budget (`output reserve ≤ max output; unknown window → configured budget`);
  **hard admission ≠ compaction trigger.** `fitSideContext`. `tentativeSideIds`, `admittedSideIds`,
  `preparedSideIds`. `rejected` removed from transient loop state only; **no saved prefix/learner
  steer/completed tool/earlier admitted removed; refusal withdraws only unadmitted transient references.**
- **oversized new exchanges stay pending; no watermark; actionable local failed response preserves main
  input + completed tools for Retry/larger model; no internal compaction, no extra teacher call, no silent
  dropping, no summarization; `SIDE_CONTEXT_BUDGET_ERROR`.** **local refusal restores unadmitted automatic
  input without authorization recovery; error visible; settle-time compaction kick skipped; Retry may
  cross only compaction performed by its own preflight gate, not earlier/intervening.** (`sideBudgetRetryDrops`.)
- **`sideContextWindow`**: Claude Code CLI effective budget (`cliContextWindowOf`, latest valid session
  report matching provider:model, **no compaction**, retry local-side-budget filter `isLocalSideBudgetFailure`
  exact shape, zero usage; never catalog placeholder; unknown→undefined→configured); `COMPACTION_RESERVE_TOKENS`.
- **Only admitted entries publish with running turn's settlement; tentative pass final validation +
  subscription dispatch admission; `admittedSideIds`.** `fitSideContext`. `emit`... `record-changed`.
- **"A local refusal restores unadmitted automatic input without authorization recovery..."**
- **COMPACTION + side**: `side-question` `content` kept in summary; `serializeForSummary`
  `[LEARNER–HELPER CONVERSATION]`; `cutMessage`; **compaction history includes admitted side entries;
  unadmitted not pre-published; silent dismissals don't pre-publish; side not treated as new learner
  submission; extraction/continuation logic; `nativeInputCause`; `reconstructRequestCause`.** **Side
  helper settlement never writes main-context entries on its own.** `applyParkedDismissal` comment.

---

### 6. Compaction and accounting

### 6.1 Compaction model (`src/server/compaction.ts`, `src/core/compaction.ts`, `docs/compaction-accounting.md`, `docs/architecture.md`)

**full history always persisted; only MODEL context is cut.** `LhMarkerMessage customType "compaction"`
`CompactionDetails {firstKeptMessageId, tokensBefore, model?, at}`; `newCompactionMarker`
`COMPACTED_HISTORY_HEADER + summary`. `activeCompactionOf` newest; `keptIndexFor`; `toLlmMessages`
projection. **view still shows full transcript + `data-compaction` + `data-compaction-cut`.**
- **topology**: question/problem poses terminate runs → between-runs window. **SETTLE KICK**
  (`kickCompaction`, after `persistTurn`, `NODE_ENV!=test`, `canStart`, not `pendingSideBudgetError`,
  `requestCycle.dispatched`, own model); **TURN-START GATE** `ensureCompacted` (`awaitCompaction`, then
  synchronous `compact` if still over; `canStart`; structural; registry mutex; concurrent join); **OVERFLOW
  RECOVERY** next turn gate. **no mid-run surgery.** `compactionInFlight`, `compaction-changed`.
- `compact()`: `isTurnRunning` no-op; reads fresh; `projectedContextTokens > threshold`; `compactionCutIndex`
  (`KEEP_RECENT_TOKENS=20000`, `COMPACTION_RESERVE`, `model`, `cutMessage`; `previousKept`; walk backward;
  valid user/assistant/custom boundary; `points`; **no-progress `cut<=0||cut>=length` no-op; `cut<=prevKept`
  ANTI-CHURN skip;** `compaction`/`plan-block`/`problem-dismissed` not candidates; empty `side-question`
  not; `start=max(0,prevKept)`); **span** `prevKept→cut` + `priorSummary` + filter `compaction`;
  **`serializeForSummary`** (`[LEARNER]`,`[TUTOR]`,`[RESULT ...]`,`[SYSTEM NOTE]`,`[LEARNER–HELPER
  CONVERSATION]`, `[image]`, truncate `SUMMARY_TOOL_RESULT_TRUNCATE=2000`, citations; thinking skipped;
  plan-block skipped); `buildCompactionPrompt` exact 4 sections + `kind` `teach|practice|probe`; plan tree
  verbatim `planTreeToText`, statuses; **`SUMMARIZER_SYSTEM_PROMPT`**; **session's own conversation model
  writes summary** (`compactionEngine`, `bypassWorkerRequestAdmission`, `runSubagent`, no tools, one turn);
  **`stopReason==="length"` summary → fail; empty summary → no-op; failed compaction leaves record
  untouched, next turn retries; re-read current at write; marker inserted at `end`; no new messages
  dropped; no truncation.** `emit compaction-changed` true/false; `emit record-changed`.
- **money channel**: `appendTurnUsage` summary keyed `marker.id`, `usage`. `COMPACTION...`.
- **thresholds**: `effectiveThresholdTokens(setting, window) = min(setting ?? 150_000, max(window -
  COMPACTION_RESERVE_TOKENS=16_384, 1))`; `DEFAULT_COMPACTION_THRESHOLD_TOKENS=150_000`;
  `COMPACTION_THRESHOLD_FLOOR=32_000` (settings floor); `KEEP_RECENT_TOKENS=20_000`; unknown window →
  setting alone; CLI metadata not trigger; `compaction.thresholdTokens`, `compaction.includeReasoning`
  default **false**. `systemPromptTokens=ceil(composed/4)`. `kind` teach/practice/probe.
- **`projectedContextTokens`** = `estimateContextTokens` + `systemPromptTokens` fallback; `toLlmMessages`
  cut-honored. `estimateContextTokens` **anchor on newest assistant provider usage** `calculateContextTokens`
  `totalTokens || input+output+cacheRead+cacheWrite`; skip `aborted`/`error`/zero; **stop at `compaction`
  marker**; `trailing` `estimateMessageTokens`; `lastUsageIndex`. **`estimateMessageTokens`**: chars/4;
  assistant text+thinking+toolCall name+JSON args; `ESTIMATED_IMAGE_CHARS=4800` (1200 tokens); system
  sections/tools; **OpenAI Responses signed-thinking output floor `max(ceil(chars/4), output)` once;
  `includeReasoning` opt-in; `openai-responses`; `model.api`+provider+id match; `thinkingSignature`;
  valid positive safe integer; not error/aborted; output once; other models unchanged; does not add
  thinking to summarizer; doesn't strip; doesn't change meter.** `estimateTokens`. `keepRecent` overshoot
  not exact. `docs/compaction-accounting.md`.
- **CLI**: `cliContextWindowOf`... `CLAUDE_CODE`; `sideContextWindow`. (§5.3.)
- **SIDE_CONTEXT_BUDGET** + `fitSideContext`. (§5.3.)
- **`/api/...compaction` no manual route**; compaction events; `?...`. `POST /api/chats/[id]...`.
- Compaction port attribution `@earendil-works/pi-coding-agent` 1.4.0 MIT; `findCutPoint`. `LH_UPDATE_FLUSH_MS`.
- Side `awaitCompaction`. `awaitCompaction` for `sideChats`. `applyParkedDismissal` doesn't compact.
- `subagentSummarizer`... `fresh`. `emit`. **settlement skipped... `pendingSideBudgetError`.**

### 6.2 Accounting — `CallUsage`, `TurnUsage`, usage channels (`docs/compaction-accounting.md`, `src/core/prices.ts`, `src/server/pricing.ts`)

**`CallUsage {inputTokens, outputTokens, cacheReadTokens, cacheWriteTokens, cacheWrite1hTokens?,
reasoningTokens}` all `number|undefined`; undefined ≠ 0; fresh input disjoint from cache; reasoning inside
output; not totalTokens.** `TurnUsage {id, messageId, at, model provider:id, steps:CallUsage[]}`.
**append-only `turns`; idempotent by id; `appendTurnUsage`.** turn collector `onUsage`; `steps` per model
call; `reasoning ?? 0` persisted as `reasoningTokens:0` when absent on native captures; `cacheWrite1h??0`;
`usageWasAdmitted`. `model`. `fold`.
- **Cost inferred at READ time, never stored.** `CallPricer`; Pi `calculateCost` + pi catalog `piModels()`
  `getModel`; `callCost`: `model` required, `input`+`output` required, `cacheRead/Write/1h` validate
  non-negative finite, `cacheWrite1h ≤ cacheWrite`, **old records missing `cacheWrite1hTokens` unpriced if
  rate differs `cacheWrite != 2*input` incl tiers**, `totalTokens`, `cost zero` then `calculateCost`,
  null if invalid; **CLAUDE_CODE + CUSTOM_PROVIDER unpriced; `isSubscriptionModel`/`subscriptionLabel`
  `ChatGPT`/native subscriptions; not $0; mixed sum known + label; `unpriced`; `turnCost` null if any
  step null; `sessionCost` `{cost, unpriced, subscription?, subscriptionProviders?, turnCosts}`; `sumSteps`
  `sumIfAny` + `cacheWrite1h` propagation; `turnCost`.** `sessionCacheHitRate` =
  `sum(cacheRead)/sum(input+cacheRead+cacheWrite)`, hide unless cacheRead>0, invalid→null; **not a
  prediction**. `isChatGPTPlan`, `subscriptionLabels`.
- **Session `pricing`**; `GET /api/chats/[id]`; `?view=stats`. `GET /api/graph/costs` `graphCostSummary`
  `StageCost`, `RecentRun` cap 10, `extraction`+`audit`, `subscriptionRuns`, `unpricedRuns`, `totalDollars`,
  `ExtractionRunUsage`, `NOTES`, `null`... `graphCosts`. `ChatRecord.extractions`, `NotesSource`. (Detail 04.)
- **Conversation meter** `measuredContextTokens`: latest qualifying completed assistant `input+output+
  cacheRead+cacheWrite`; `stop stop|length|toolUse`; not error/aborted/pending/incomplete; not all-zero;
  not totalTokens; compaction marker invalidates; **summarizer not counted**; denominator catalog;
  `? / maximum` after compaction. (`docs/compaction-accounting.md`.)
- **Prompt-cache retention**: `cacheRetention` per slot + conversation; `none|short|long|default`; Pi;
  `PI_CACHE_RETENTION`; provider-dependent; no retry; Anthropic short/long 5m/1h 1.25x/2x; not guarantees;
  `retentionForSlot`; summarization conversation; existing loop; no warm-up. `cacheWrite1h`.
- **Job usage** `JobUsage`; `jobCost`; `foldJobCost`; `calls`; `steps`; tiered `cost.tiers`; **not
  reconstruct from aggregates; render — not $0; `null`.** `activityFeed` `jobCost` + `contextLimit`.
- **`CURRENT...`**; `NOT reconstruct`. `CallUsage`.

### 6.3 `docs/tool-content-recovery.md` + `docs/compaction-accounting.md` summary

Display-only recovery `ToolContentResponse`, `repairMathForDisplay`, `answerForPresentation`, streaming
incomplete-Markdown vs completed; **never changes persisted args/grading/identities/snapshots**; schema
conversion before; (detail 06 + 02). Accounting boundary `docs/compaction-accounting.md`. See source.

### 6.4 `commit-positions.ts` (`PUT /api/graph/positions`, graph; included for completeness)

`commitPositions`, `MAX_COORD=1e6`, known ids + `arg_`, finite, `writePositions`, `settleGraphLayout`,
sanitized; `{}` nothing. (Detail 04.) Not turn-related but in area list.

---

### 7. Turn state machine (Mermaid)

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> Admitting : POST /api/chat or wake steers
    Admitting --> Rejected : 400/403/404/409/412/503/500 (no liveness, no durable change)
    Admitting --> Compacting : compaction gate
    Compacting --> Admitting : ensureCompacted done (or join in-flight)
    Admitting --> Preparing : plugin question/problem (claimPreparingTurn)
    Preparing --> Rejected : submission-stale/400/409
    Preparing --> Preparing : async grade/process
    Preparing --> WriteAhead : handoff
    Admitting --> WriteAhead : beginTurn ok (no plugin prep)
    WriteAhead --> Rejected : saveMessages fails (500, inference refused)
    WriteAhead --> SiblingHold : answer leaves sibling dangling
    SiblingHold --> Idle : record-changed + cheap terminal (no turn)
    WriteAhead --> StagedAutomatic : subscription steers (admission-gated persist)
    StagedAutomatic --> Running : commitStaged at beforeDispatch
    StagedAutomatic --> Rejected : noDispatch/403/local reject; restore automatic
    WriteAhead --> Running : registerLiveAgent + runPiTurn
    note right of WriteAhead : write-ahead input durable before inference
    Running --> Running : message_*/tool_execution_*; steering polls; prepareNextTurnWithContext; prepareRequest; (optional internal compaction none)
    Running --> QuestionTerminated : finishTurn end (question/problem/probe_done); dangling question
    QuestionTerminated --> Settling
    Running --> Settling : agent_end
    Running --> Aborted : abortTurn/agent.abort
    Aborted --> Settling : agent_end; persist partial (isAborted)
    Running --> Failed : provider error stopReason=error (persisted); loop-level error event
    Failed --> Settling
    Settling --> Settling : persistTurn -> usage -> extraction -> parked dismissal -> steers -> kickCompaction
    Settling --> Settled : endTurn + unregisterTurn (durable first)
    Settling --> SettleFailed : TurnPersistenceError / bookkeeping; retained turnFailure; onSettleFailure; release
    Settled --> Idle
    Settled --> Compacting : kickCompaction background
    QuestionTerminated --> WaitingLearner : record ends at unanswered call
    WaitingLearner --> WriteAhead : answer/dismiss/thinking/next/text/continue...
    WaitingLearner --> WaitingLearner : silent dismissal (record-changed, no turn); parked dismissal; side exchanges (no main call)
    Failed --> WriteAhead : explicit retry (omit failed tail) / retry-question / new input
    Settled --> Idle
    Idle --> WriteAhead : idle wake steers (job delivery / probe handoff)
```

Key invariants: single writer per chat; `turn-started`/`turn-settled`; `turnFailure` memory; `retry`
doesn't append; `retry-question` appends error result; silent dismissals don't compose turns; side
answers aren't turns; compaction never interleaves with model use; `turn-settled` after durable write;
`unregister` last; parked dismissal before `endTurn`; `rememberTurnFailure` before `unregisterTurn`.

---

### 8. Job-delivery state machine (Mermaid)

```mermaid
stateDiagram-v2
    [*] --> Dispatched
    Dispatched --> Running : spawn (input saved; job created; dedupe toolCallId)
    Dispatched --> Rejected : no engine / key missing -> honest failure result + still deliver
    Running --> Running : activity; usage accumulate (merge patch)
    Running --> Terminal : computation completion
    Terminal --> TerminalDone : status done + activity finished
    Terminal --> TerminalError : status error + activity failed (or refused/failed)
    Running --> Aborted : abortJob (status error "Aborted by learner", activity aborted; fireJobAbort; no result; no result-steer)
    Aborted --> DeliveryPending : delivery kind=abort pending
    TerminalDone --> DeliveryPending : delivery kind=result pending + result
    TerminalError --> DeliveryPending : delivery kind=result pending (failure shape) [or kind=failure]
    DeliveryPending --> Queued : deliverJobResult / restorePendingDeliveries (registry; dedupe id; noteSteersDurable reconcile)
    Queued --> Held : gates closed (turn running; dangling question; endsInDismissal; endsInQuestionRecovery; consent off; deferred; plugin-pending; parked; ...)
    Held --> Queued : gate opens (settlement re-pump; registerLiveAgent; onSubscriptionChange; user send; listJobs; recoverStaleJobs; register... )
    Queued --> LiveSteering : vehicle 1 agent.steer (handedTo; no probe-handoff; automatic allowed)
    LiveSteering --> Held : question-stopper exit before poll; abort; missed poll (handedTo cleared; re-pump)
    LiveSteering --> Delivered : marker in persisted record at run settlement (steerDelivered; settleSteers; noteSteersDurable)
    Queued --> IdleWake : vehicle 2 waitForIdle (POLL 400; GRACE 750; re-fetch; restoreProbeHandoff)
    IdleWake --> Retry : status 409 -> backoff 500/1000/2000/5000 re-loop
    IdleWake --> Held : status 403 consent; deferred (job) ; failed start stays pending
    IdleWake --> Delivered : 200 + marker persisted + settlement reconcile; noteSteersDurable
    Retry --> Queued
    IdleWake --> Held : no turnRunner wired (loud failure; stays pending)
    Held --> ParkedDeferred : deferred=true (job stays pending; no timer; no visible error)
    ParkedDeferred --> Queued : later learner run or process restart (not auto timer)
    Delivered --> DeliveryDelivered : finalizeJob delivery=delivered (bookkeeping failure ignored)
    DeliveryDelivered --> [*]
    Queued --> Recovered : recoverStaleJobs (orphan respawn / pending restore / plugin recover / probe handoff; restart)
    Recovered --> Queued
    Queued --> Discarded : session deletion (discardChatDeliveries; jobs deleted; no wake)
    Running --> Discarded : session deletion after drain; ...
```

---

## Rust design

Pi stays the agent core; **the Rust app drives Pi** and does not replace it (BRIEF + `07-architecture.md`).
**The definitive workspace layout, Pi boundary, and dependency law are `spec/07-architecture.md`
(see `spec/_drafts/07-architecture.md` §3.5 / `spec/07-architecture.md` §3.5); this section maps my
turn/streaming/jobs/side-chat/compaction responsibilities onto those crates; it invents no new crate.**

### Workspace crates (per `spec/07-architecture.md`; no invented names/versions)

- **`lh-core`** (pure; no IO; `serde`; `std::fs`-free): message model `LhMessage`, `LhMarkerMessage`,
  `CustomType`, `QuestionAnswerData`, `QuestionCall`, `QuestionStatus`, `QUESTION_TOOLS`, `toolQuestionKind`,
  `ChatRecord`, `ChatSummary`, `ChatListItem`, `ChatSettings`, `ChatKind`, `CURRENT_CHAT_VERSION=2`,
  `Phase3`; **`toLlmMessages`, `INTERRUPTED_TEXT`, `nativeAnswerContent`, `compactAnswerForModel`,
  `expandCitationsForModel`, `nativeInputCause`, `reconstructRequestCause`, `retryDrops`, `failedTail`,
  `endsIn*`, `probeHandoffOwed`, `needsContinuation`, `dismissalConclusion`, `concludedByDismissalPair`,
  `inputAppends`, `TurnInput`/`ChatInput`/`SteerInput`/`DismissInput`/`UserSteerInput` + `parse*`;
  `projectView`, `LhView*`, `LiveTurnState`; `argument-heal`, `tool-parts` parse-don't-cast; **compaction
  pure half** (`CompactionDetails`, `newCompactionMarker`, `activeCompactionOf`, `keptIndexFor`,
  `compactionCutIndex`, `estimate*`, `calculateContextTokens`, `lastAssistantUsageIndex`,
  `serializeForSummary`, `buildCompactionPrompt`, `planTreeToText`, `KEEP_RECENT_TOKENS=20_000`,
  `COMPACTION_RESERVE_TOKENS=16_384`, `DEFAULT_COMPACTION_THRESHOLD_TOKENS=150_000`, `COMPACTED_HISTORY_HEADER`,
  `COMPACTION_THRESHOLD_FLOOR` in `lh-core` settings); **prices** `CallUsage`, `TurnUsage`, `CallPricer`,
  `sessionCost`, `turnCost`, `jobCost`, `sumSteps`, `sessionCacheHitRate`, `isSubscriptionModel`,
  `subscriptionLabels`, `graphCostSummary`, `measuredContextTokens`; **events** `ServerEvent`,
  `SERVER_EVENT_TYPES`, `emit/subscribe` port; **job contracts** `JobRecord`, `JobStatus`, `JobUsage`,
  `SteerMessage`, `buildSubagentSteer`, `buildAbortSteer`, `buildJobFailureSteer`, `buildProbeHandoffSteer`,
  `steerDelivered`, `isSubagentFailure`, `setSteerUiInverted`, `THE ASYNC PROTOCOL`; **side-chat pure half**;
  `commit-positions`. (`lh-core` = `spec/07`'s `lh-core`.)
- **`lh-pi-protocol`**: serializable JSON-RPC envelopes, Pi `AgentMessage`/`AgentEvent`/`StopReason` DTOs,
  `#[derive(TS)]` (`ts-rs`) exported to `sidecar/pi-host`. `ThinkingLevel`
  `off|minimal|low|medium|high|xhigh|max`. `StopReason stop|length|toolUse|error|aborted` (plus `pending` for streaming/claude-code; `questionCallsOf` maps `pending`→`streaming`). Pure types.
- **`sidecar/pi-host/`** (TS Node; **not Rust**): hosts `@earendil-works/pi-agent-core` + `pi-ai` 1.7.0 over
  stdio NDJSON JSON-RPC; **zero LearnHarness logic**; hooks (`convertToLlm`, `beforeToolCall`,
  `finishTurn`, `prepareNextTurnWithContext`, `prepareRequest`) call back into Rust. **Pi is not reimplemented.**
- **`lh-pi-client`**: spawn/supervise sidecar, NDJSON transport, bidirectional RPC, crash recovery.
- **`lh-agent`** (`src/agent`): agent construction, `convertToLlm`, `toLlmMessages`, `steeringMode:"all"`,
  `finishTurn`, `prepare*`, `guardEmptyLengthStream`, `withArgumentHeal`/`healToolRecord`, `serverExecute`,
  `runWithAbortGuard`, `questionResult`/`problemResult`/`concludeResult`/`invalidInputResult`,
  `TOOL_TIMEOUT_MS=30_000`, `TOOL_ABORT_GRACE_MS=250`, `SubscriptionRequestCycle`, `workerRequestAdmission`
  (`WorkerRequestStream`, FIFO, default 8, `AbortSignal.any`), `runSubagent`, job kinds, `streamSideAnswer`,
  `composeSideChatInstructions`. Storage via traits; **never imports `lh-store`/`lh-server`.**
- **`lh-server`** (composition root; `src/server`): **turn responsibilities** (`handleChatInput`,
  `handleChatRequest`, `TurnPreparation`, `TurnLiveness`, `TurnRuns`, `ParkedDismissal`, `persistTurn`,
  `triggerExtraction`, `applyParkedDismissal`, `retry`, `SubscriptionRequestCycle` wiring, settle);
  **stream responsibilities** (`PiTurnHandle`, `TurnWireEvent`, per-turn log, `updateSlots`,
  coalescing, `settledTurnResponse`, `eventsResponse`, `/api/chats/[id]/stream`, `/api/events`, `emit`);
  **job responsibilities** (`JobRunner`, `WakePipeline`, `pump`, `settleSteers`, `noteSteersDurable`,
  `restorePendingDeliveries`, `recoverStaleJobs`, `abortJob`, `setTurnRunner`, `setJobRespawn`,
  `setPluginJobRecovery`, `registerLiveAgent`, `reconcileUserSteers`, `restoreUncommittedAutomatic`,
  `discardChatDeliveries`); **compaction responsibilities** (`CompactionService`, `ensureCompacted`,
  `kickCompaction`, `awaitCompaction`, `compactionInFlight`, registry, `Summarizer`, `COMPACTION_*`,
  `effectiveThresholdTokens`, `projectedContextTokens`); **side-chat responsibilities**
  (`SideChatService`, `sideConversationEntries`, `sideDeliveryLedger`, `sideContextWindow`, `fitSideContext`,
  `SIDE_CONTEXT_BUDGET_ERROR`, `sideBudgetRetryDrops`, NDJSON wire); **`lh-store` ports**; event bus.
  **Never imports `axum`.**
- **`lh-http`** (`src/server`+`app/api`+`proxy`): thin adapter; **all 54 routes + `proxy.ts`** (Appendix A);
  `desktop-access` + `LH_ALLOWED_HOSTS`; SSE + NDJSON; `force-dynamic`; `OPTIONS`/`HEAD`; proxy matcher;
  `apiRequestRefusal`. Only imports `lh-core` + `lh-server`.
- **`lh-store`**: `ChatStore`, `JobStore`, `GraphStore`, `SettingsStore`, `ThemeStore`,
  `SourceOrganizationStore`, `AuthStore`; `writeFileAtomicSync`, `LH_DATA_DIR`, `LH_AUTH_FILE`, JSON
  tab-indent, version guards, `JSONL skip corrupt`, `getChat null`, `emit` post-write; `not transactional`;
  `single owner`. (`spec/01`.)
- **`lh-app`, `lh-server-bin`, `lh-media`, `lh-browser`, `xtask`, `sidecar/pi-host`.** `lh-app` (GPUI) +
  `lh-server` `SessionModel` equivalent; `lh-server-bin` headless; UI reprojection. (`spec/06`/`07`.)

### Key types (sketch; `serde`; `Option` ≠ `null`; unknown fields preserved; no `deny_unknown_fields`)

```rust
// lh-core
pub struct ChatRecord { id, title, created_at, updated_at, messages: Vec<LhMessage>,
    image_snapshots, kind: Option<ChatKind>, tree, turns, extractions, settings, side_chats, version }
pub enum LhMessage { User(..), Assistant(..), ToolResult(..), Custom(LhMarkerMessage) /* + id, cli_context_window, lh_questions, lh_question_occurrence */ }
pub struct LhMarkerMessage { id, custom_type: CustomType, content, display, details: serde_json::Value, timestamp }
pub enum TurnInput { Text{..}, Answer{..}, Continue, Retry, RetryQuestion{..}, Thinking{..}, Next,
    PluginQuestionAnswer{..}, PluginProblemSubmission{..}, Steers(Vec<LhMessage>) }
pub enum TurnWireEvent { /* verbatim Pi event */, SlimMessageUpdate{..}, Error{error_text}, TurnSettled }
pub struct CallUsage { input_tokens: Option<u64>, output_tokens: Option<u64>, cache_read_tokens: Option<u64>,
    cache_write_tokens: Option<u64>, cache_write_1h_tokens: Option<u64>, reasoning_tokens: Option<u64> }
pub struct TurnUsage { id, message_id, at, model, steps: Vec<CallUsage> }

// lh-server (my responsibilities; `TurnState` is internal to my turn service; Pi owns inside-turn machine)
pub enum TurnState { Idle, Admitting, Compacting, Preparing, WriteAhead, StagedAutomatic, Running,
    QuestionTerminated, SiblingHold, WaitingLearner, Aborted, Failed, Settling, Settled, SettleFailed, Rejected }
pub trait ChatStore { get_chat; save_messages; append_turn_usage; append_extraction_usage; save_settings;
    save_tree; rename; delete; update_side_chats; save_image_snapshot; list; create; }
pub struct TurnPreparation { signal: CancellationToken, is_current, handoff, finish } // claimPreparingTurn
pub struct PiTurnHandle { subscribe() -> Stream, abort() }

// lh-server jobs
pub struct JobRecord { /* §4.1 */ }
pub enum JobStatus { Running, Done, Error }
pub struct Delivery { kind: DeliveryKind, status: DeliveryStatus }
pub struct QueuedSteer { steer, waking, wake_agent, deferred, handed_to, /* oneshot completion */ }
pub enum DeliveryVehicle { LiveSteering, IdleWake }
```

### Pi / UI / storage / events / HTTP

- **Pi** (`spec/07` Pi boundary): `sidecar/pi-host`; identical `convertToLlm`, `steeringMode:"all"`,
  `finishTurn`, `prepareNextTurnWithContext`, `prepareRequest`, `terminate`, `steer`, `abort`, event
  taxonomy, `StopReason`, `convertToLlm` never throws; `toLlmMessages` app-owned; `orphan repair`;
  provider retry stays Pi; app retry explicit; `SubscriptionRequestCycle`; `workerRequestAdmission`.
- **UI**: `SessionModel` (pure; Rust in `lh-core`/`lh-app`); **same SSE wire**; `projectView`; **same
  reattachment/recovery**; `base+tail`; `adoptRecord`; `appendMessages`; canonical tickets. (`spec/06`.)
- **Storage**: `lh-core` ports + `lh-store`; **preserve on-disk formats + version guards; atomic
  temp+rename; not transactional; single owner; `not exactly-once`.** (`spec/01`.)
- **Events**: `ServerEvent` bus → `/api/events`; notify-then-fetch; `SERVER_EVENT_TYPES`.
- **HTTP**: route-for-route `lh-http`; `proxy.ts`; `apiRequestRefusal`; same bodies/statuses; SSE/NDJSON;
  `Content-Disposition`; `Cache-Control`. (Appendix A.)

### Crates (one-line reasons; **no invented versions**; choices in `spec/07-architecture.md`)

`serde`,`serde_json`; `tokio`,`tokio-util` `CancellationToken`,`async-stream`,`tokio-stream`,`futures`;
`async-trait`; `thiserror`,`anyhow`(bin only); `tracing`,`tracing-subscriber`; `uuid`,`time`;
`tempfile`,`atomicwrites`; `axum`,`tower`,`tower-http`; `regex`; `ts-rs`; `cargo-nextest`,`just`;
**Pi stays TS in `sidecar/pi-host`.**

## Risks and hard parts

1. **Pi boundary.** Pi is TypeScript; no Rust Pi. Reimplementing Pi is forbidden. Need a stable
   Pi-event→`TurnWireEvent` adapter and identical `convertToLlm`, steering, `finishTurn`, `prepare*`
   semantics. *(07 decides embedding: Pi-as-service / sidecar / wasm / reimplement façade.)* Subtle
   behaviors: `finishTurn` before steering poll; question `terminate` + mixed-batch stopper; `stopReason`
   mapping; `error/aborted` filtering; `argumentsError`; `unknown shapes pass through`; `orphan repair`;
   `id`-less streaming; `remapSettled`; object-identity tables; `clearSteeringQueue`; `steeringMode all`;
   `agent_end` ordering; `beforeDispatch` no-await. Many observable details are pinned by tests, not docs.
2. **Exactly-once is not promised.** Delivery = registry + durable `steerDelivered` marker +
   `noteSteersDurable` + `delivery delivered`. Failed starts stay pending; `deferred`; `waking`; `handedTo`;
   `resumeForeground`; `commitStaged`; `restoreUncommittedAutomatic`. Port must preserve at-least-once +
   idempotent dedupe, not claim exactly-once.
3. **Reentrancy / single-process ordering.** `globalThis`, `beginTurn` atomic, no await between checks and
   writes, no await in sync block, `emit` snapshots, event ordering laws, `endTurn`/`unregisterTurn`/
   `applyParkedDismissal` order, `cancellation` races, `subscription-stale`, `canonical*` tickets. A Rust
   actor/owner model per chat would help but must keep externally observable ordering.
4. **Compaction exactness.** `compactionCutIndex` (Pi 1.4.0 port), `estimateMessageTokens` chars/4 + image
   + signed-thinking floor, `anchor`, `compaction` stop, `keepRecent` overshoot, `projectedContextTokens`,
   `systemPromptTokens`, `COMPACTION_RESERVE_TOKENS`, `KEEP_RECENT_TOKENS`, `COMPACTED_HISTORY_HEADER`,
   4-section prompt verbatim, `kind`, `priorSummary`, `span`, `no-progress`, `ANTI-CHURN`, `stopReason
   length` fail, `tokensBefore`, `firstKeptMessageId`, `model`, `at`, re-read at write, `atomic` marker
   insert at `end`, `compaction-changed`, `ensureCompacted` mutex, `kickCompaction`. Also **side-context
   budget interaction** (`fitSideContext`, `sideBudgetRetryDrops`, `SIDE_CONTEXT_BUDGET_ERROR`, no
   watermark, `admittedSideIds`, `rejectLocalRequest`, `sideBudgetRetryDrops` crossing only own
   preflight compaction). Must not re-cut or drop.
5. **Side-chat watermark intricacy.** `sideConversationEntries`, `sideDeliveryLedger`, `append`,
   `revision`, `exchange_...`, `pending`, `stopped`, `error`, `non-prefix→updated wording`, suffix,
   `sibling adjacency`, `spoiler rule`, `quoted document`, `compaction not supplied`, `fitSideContext`,
   `subscription admission`, `settle`, no silent publishing, `ChatRecord version 2`, legacy seeds.
6. **Streaming correctness.** Full-partial replace; slot; single in-flight; `id` stamping timing;
   coalescing + flush + ordering; replay `COMPACTION LAW`; `unref`; `attach-then-replay`; cancelled
   view; `settled` race; `uniquifier` + object identity + `remapSettled`; `questions.wire/settled`;
   `requestCycle` `hold`/`release`; SSE exactness; `settledTurnResponse`; `STREAM_DROPPED`; **one
   recovery attachment**; `sawDone`; `STREAM_DROPPED`; `sawEvent`.
7. **`stopReason` `length` + `empty-length` + `malformed` + `argumentsError` + `argument-heal` +
   tool-content recovery** interactions; `retry-question`; `retryDrops`; `failedTail`; `compaction
   boundary`; `INTERRUPTED_TEXT`; `provider filtering`.
8. **Persistence semantics.** JSON formats; `undefined` vs absent; `version` guard; **write-ahead**;
   `persistBaseCount`; `retry` temp filter; `TurnPersistenceError` before terminal; **failed writes not
   empty success**; `rememberTurnFailure`; `applyParkedDismissal`; `appendTurnUsage` idempotent;
   `appendExtractionUsage`; `atomic-write` limits; **not crash-atomic multi-file; no cross-process lock**;
   `getChat null on corrupt`; `listChats` per-record isolation.
9. **`Side question` vs `plugin question` vs `practice`** differences; `lhQuestions`; `lhQuestionOccurrence`;
   occurrence exactness; `pluginQuestionResultMatches`; `readPluginQuestionCancellation`; `terminate`;
   `problemResult` persists; `CONCLUDE_ACK_TEXT`; `problem-dismissed`; `concludedByDismissalPair`;
   `probe`. Plugin recovery. (Detail 05; contract preserved.)
10. **Subscription request cycle.** `chatgpt`, native subscriptions, Claude Code; `stagedAutomatic`;
    `connectionBackgroundAllowed`; `connectionScopeCurrent`; `subscription-stale`; `commitStaged`;
    `restoreUncommittedAutomatic`; `rejectLocalRequest`; `usageWasAdmitted`; `noDispatch`; `resumeForeground`;
    `admission`; 403; `provider` filtering. (Detail 02/07.)
11. **Cancellation propagation.** turn `AbortController`, preparation `signal`, `runWithAbortGuard`
    (30s + 250ms grace + `Operation aborted`), `agent.abort`, `fireJobAbort`, `abortExtraction`,
    `stopAll`, `cancellation` for `claimPreparingTurn`, `signal` threading, **cooperative; can't force
    network; `Operation aborted`; partial results; hard reject.**
12. **Provider error masking** `onError`, `nativeSubscriptionError`, `chatGPTStreamError`, `console.error`;
    **stream-level verbatim; `stopReason error` verbatim; `errorMessage`**; `tool-input` not masked;
    `reportedErrorText`; `onSettleError`. `UNADMITTED usage`.
13. **Abort partial semantics.** `sawAbort`, `stopReason aborted`, `persist partial`, `isAborted`,
    `INTERRUPTED_TEXT`, `aborted not retryable`, **not exactly-once**, **not rollback**, `append-only`.
14. **`applyParkedDismissal`, `record-changed`, `turn-settled` ordering; `submission-stale` rechecks;
    `reconcilePluginQuestionCompatibility`.**
15. **Accounting.** `undefined` propagation; no invented `$0`; `unpriced`; `subscription`; `cacheWrite1h`;
    `totalTokens`; **read-time pricing; `calculateCost` not safe to mutate; re-fetch; `callCost` null
    cases; old-record unpriced; `not reconstruct`; `CLAUDE_CODE`/`CUSTOM`; `cost.summary`.** (Detail
    `docs/compaction-accounting.md`.)
16. **HTTP parity.** Appendix A; **exact statuses/bodies; `submission-stale` 412; `models_not_configured`
    503; `provider_key_missing` 503; `bad_mode`; `code`s; proxy auth; `force-dynamic`; `OPTIONS`; proxy
    matcher; `Response.json`; `Content-Disposition`; `dynamic`.** No route invented. **`POST /api/settings/
    defaults` legacy alias comment has no route** *(verify)*.

---

## Open questions for the owner

Decisions not derivable from code; not guessed.

1. **Pi embedding** in Rust (sidecar TS Pi process / in-process Node / WASM / reimplement only the Pi
   *facade* while keeping Pi semantics) — recommended `07`. Not decided here.
2. **Sync→async store.** Reference uses synchronous fs + event-loop serialization. Rust async needs a
   per-chat ordered actor/mutex while preserving observable order. Not decided.
3. **HTTP or in-process.** Keep `lh-http` route-for-route (Appendix A) or expose equivalent in-process
   API? Brief allows; parity target unclear.
4. **"legacy `/api/settings/defaults` alias"** in `app/api/settings/route.ts` comment — no route exists;
   section `defaults` would 404. Confirm intent *(verify)*.
5. **`side-question-told`** — readable + neutral but never emitted. Keep reader support; confirm no
   writer. *(verify)*
6. **`commit-positions.ts`** scope — included as graph route; which layer owns in Rust. *(not turn
   critical)*
7. **`LH_UPDATE_FLUSH_MS`, `NODE_ENV=test` skips, `LH_PROVIDER_EVENTS`, `LH_DATA_DIR`, `LH_AUTH_FILE`,
   `LH_DESKTOP_*`, `LH_ALLOWED_HOSTS`, `PI_CACHE_RETENTION`, `NODE_ENV`, `test`** — preserve as config
   or intentionally drop test-only behavior? *(verify production reliance)*
8. **`subscription-*` `Claude Code`, `ChatGPT`, native subscription** specifics — in 02; confirm
   `stagedAutomatic` subscription providers list. *(verify)*
9. **`retry-question` `retryDrops` interaction, `stopReason==="pending"`, `argumentsError`** exact pi
   shapes. *(verify against Pi 1.7.0 docs/tests.)*
10. **Side-chat `NDJSON`** vs SSE choice; preserve. *(probably preserve.)*
11. **`activityFeed` `pluginWorkers`, `plugin-message`, `plugins-changed`** — 05; confirm not in scope
    here.
12. **`UNKNOWN window`** `sideContextWindow` vs `catalog` vs `COMPACTION...`; `maxTokens`. *(verify
    Pi model fields.)*
13. **`practice` kind `orphan graph`, `no extraction`, `PRACTICE`** details in 02/04; confirm scope.
14. **`models-not-configured`/`provider_key_missing` exact `missing`/`slots` lists** in all contexts;
    `ROLE_SLOT`. *(verify)*
15. **Plugin question/premium...** `retry` exclusion; `claimPreparingTurn` plugin-only; `freshSubmission`
    excludes `plugin-*`. confirm.

---

## Parity tests (existing `tests/` + new black-box)

### 12.1 Existing tests covering this area (reference `learnharness/tests/`, 467 files; representative)

Turns / liveness / recovery / retry / steering / streaming:
`chat-flow.test.ts`, `session-core.test.ts`, `turn-recovery.test.ts`, `turn-liveness.test.ts`,
`turn-preparation.test.ts`, `retry-failed-turn.test.ts`, `malformed-question-recovery.test.ts`,
`background-turn-limits.test.ts`, `stream-activity.test.ts`, `render-abort-turn-dialog.test.tsx`,
`render-streaming-math.test.tsx`, `render-queued-steers.test.tsx`, `opening-delivery.test.ts`,
`chat-markdown-streaming.test.tsx`, `subscription-stream.test.ts`, `chatgpt-stream.test.ts`,
`claude-code-stream.test.ts`, `golden-fixtures.test.ts`, `native-messages*`, `prompt-overrides.test.ts`,
`phase*`, `practice-flow.test.ts`, `dismissal-park.test.ts`, `plugin-question-*`, `plugin-problem-*`,
`plugin-question-dismiss-route.test.ts`, `plugin-question-presentation-recovery.test.tsx`,
`plugin-side-compaction.test.ts`, `submission-stale*`, `unconfirmed-*`, `question-*`, `pending*`,
`tool-parts*`, `content-recovery.test.ts`, `escaped-code-recovery.test.tsx`,
`tool-content-presentation.test.tsx`, `tool-content-interaction.test.tsx`,
`render-compaction-divider.test.tsx`, `session-context.test.tsx`, `session-core.test.ts`.
Jobs / delivery / wake: `jobs.test.ts`, `job-delivery-recovery.test.ts`, `job-write-integration.test.ts`,
`job-*`, `opening-delivery.test.ts`, `dismissal-park.test.ts`, `practice-flow`, `subagent-*`,
`plugin-background-*`, `worker-request-admission*`, `job-delivery-recovery`.
Side chats: `side-chat.test.ts`, `side-chat-delivery.test.ts`, `side-conversation-context.test.ts`,
`side-context-budget.test.ts`, `side-chat-cli-budget.test.ts`, `side-plugin-assessments.test.ts`,
`side-thread-*`, `side-thread-stream.test.tsx`, `side-thread-float.test.ts`, `side-thread-input.test.tsx`,
`use-side-thread.test.ts`, `render-sidebar*`, `citation*`, `side-*`, `plugin-side-*`.
Compaction / accounting: `compaction.test.ts`, `compaction-service.test.ts`,
`compaction-native-parity.test.ts`, `compaction-reasoning.test.ts`, `compaction-*`,
`render-compaction-divider.test.tsx`, `context-usage.test.ts`, `cost-summary.test.ts`,
`pricing-native-parity.test.ts`, `pricing-transport.test.ts`, `usage.test.ts`, `session-cache-hit-rate`,
`subscription-usage.test.tsx`, `chatgpt-usage.test.ts`, `claude-code-usage.test.tsx`,
`claude-code-context-*`, `graph-pricing.test.tsx`, `session-context*`. (Exact test inventory in 08;
verify no missing.)
HTTP API: route-level tests under `tests/` (`*route*`, `notes-import-route`, `chat-*`, `settings-*`,
`keys-*`, `themes-*`, `plugins-*`, `plugin-catalog-*`, `graph-*`, `activity*`, `jobs*`, `dismiss*`,
`steer*`, `stream*`, `events*`, `chat-route*`, `golden-fixtures`, `proxy*`, `desktop-access*`) plus
`@/src/server` unit tests. (08.)

### 12.2 New black-box tests the port needs

- **HTTP conformance suite** from Appendix A: one test per route+method; assert method(s), path, body,
  query, response shape, status codes incl. 400/403/404/409/412/413/500/502/503/202/201; `proxy`
  matcher + `x-learnharness-desktop` + browser-only `Host`/`Sec-Fetch-Site`/`Origin`; `OPTIONS`/`HEAD`;
  `force-dynamic`; `Content-Disposition`; NDJSON vs SSE. Capture existing fixtures; **no route dropped.**
- **Turn golden tests**: `POST /api/chat` each `ChatInput`; assert appends; write-ahead ordering; 409;
  412; `retry`; `retry-question`; `probe_done`→handoff; `probeHandoffOwed` recovery; practice;
  dismissal + park; parallel-question sibling hold; `plugin-*`; `submission-stale`; no-liveness on
  refusal; `turn-started/settled`; `record-changed`; `rememberTurnFailure`; `settledTurnResponse`;
  `turnInFlight`. Use scripted faux engine (Pi `createFauxCore`-equivalent in Rust or Pi sidecar).
- **Stream golden tests**: replay `COMPACTION LAW`; coalescing 100ms; slim `message_update`; `[DONE]`;
  `turn-settled`; `error`; `agent_end`; `stopReason`s; `INTERRUPTED_TEXT`; **tool-call id uniquifier**
  (`call_0`→`call_0~n`, pairs, `remapSettled`, legacy); `requestCycle` `hold/release`; **one recovery
  attachment**; `sawDone`; `STREAM_DROPPED`; `readRecord` canonical tickets; `absorbed`; `append-only`.
- **`toLlmMessages` golden**: markers, `plan-block` filter, `problem-dismissed`, `compaction` cut,
  `firstKeptMessageId`, `COMPACTED_HISTORY_HEADER`, `system` first, `orphan` + not-for-error/aborted,
  `pluginQuestionResultMatches`, `expandCitations`, `id` strip. `projectView` golden. `argument-heal`.
- **Job delivery**: `deliverJobResult`; pump vehicles; `POLL_MS=400`; `GRACE_MS=750`;
  `RETRY_BACKOFF_MS`; `deferred`; `waking`; `handedTo`; `noteSteersDurable`; `settleSteers`;
  `steerDelivered`; `recoverStaleJobs` 30s; orphan respawn; pending restore; legacy not replayed; plugin;
  probe handoff; `probeHandoffOwed`; abort; `Aborted by learner`; `usage`; `finalizeJob`; session delete;
  consent; `endsInDismissal`. `build*Steer` golden `content`. **No exactly-once test; test at-least-once
  + idempotent.**
- **Side-chat**: durable thread; `ask`; `watch`; `stop`; NDJSON; spoiler; quoted doc; `sideChatModelTurns`;
  `sideConversationEntries` watermarks; `append`; `pending`; `stopped`; `error`; `non-prefix`;
  `sibling adjacency`; `fitSideContext`; `SIDE_CONTEXT_BUDGET_ERROR`; `sideBudgetRetryDrops`;
  `sideContextWindow`; `requestId`; `quotes`/`quoteCitations`; `working`; retry; 409/400/404/503;
  usage; `side-chats-changed`; `awaitCompaction`. **delivery watermark survives restart + compaction.**
- **Compaction**: `compactionCutIndex` native parity fixtures; `estimate*`; `anchor`; `compaction` stop;
  `keepRecent`; `COMPACTION_RESERVE`; `KEEP_RECENT`; `threshold` + floor + `includeReasoning`;
  `projectedContextTokens`; `buildCompactionPrompt` exact; `serializeForSummary`; `planTreeToText`;
  `stopReason length` fail; empty fail; no-progress; ANTI-CHURN; `kind`; `tokensBefore`;
  `firstKeptMessageId`; `COMPACTED_HISTORY_HEADER`; `compaction-changed`; `ensureCompacted`; `kick`;
  `awaitCompaction`; `compactionInFlight`; **`retryDrops` compaction boundary**; `sideBudgetRetryDrops`;
  `measuredContextTokens`; usage `appendTurnUsage` for summary. **existing `compaction-native-parity`
  fixtures reused.**
- **Accounting**: `CallUsage` `undefined`; `sumSteps`; `sessionCost`; `callCost` null cases; `unpriced`;
  `subscription`; `cacheWrite1h`; `sessionCacheHitRate`; `graphCostSummary`; `jobCost`; **old records
  unpriced; not reconstruct; read-time; `calculateCost` mutation; catalog update reprices**; `TurnUsage`
  idempotent; **dollar never stored.** `pricing-native-parity`.
- **Events**: `SERVER_EVENT_TYPES` exactly; payloads; `emit` isolation; `/api/events` ping 25s; cancel;
  `record-changed`; `chats-changed` silence; `jobs-changed`; `compaction-changed`; `side-chats-changed`;
  `turn-*`; no replay.
- **Persistence**: `CURRENT_CHAT_VERSION=2`; version refusal; **existing data dirs load unchanged**;
  write-ahead failure; `persistTurn`; `TurnPersistenceError`; `append*` idempotent; `atomic`;
  `globalThis` single-process. **(01 + 08.)**
- **`commit-positions`.** **(04.)**

---

## Appendix A — Complete HTTP API inventory

**Global.** Framework Next.js 16 App Router; one Node server; **`proxy.ts` runs first** (`apiRequestRefusal`,
`403 {error} Cache-Control:no-store`, matcher `["/api","/api/((?!plugins/[^/]+/documents/markdown/?$).*)"]`,
`/api` itself covered; exempt **only** exact `POST /api/plugins/[id]/documents/markdown`; **no public
callback/worker bypass; no CORS; no forwarded-origin trust**). `apiRequestRefusal`: `browserOnlyMode`
(`LH_DESKTOP_SERVER!=="1" && !LH_DESKTOP_API_SECRET`)→`browserAPIRefusal`; else
`desktopAPIAuthorized` `LH_DESKTOP_API_SECRET` len≥64 `x-learnharness-desktop` `timingSafeEqual`.
`browserAPIRefusal`: `browserHostAllowed` (`localhost`,`*.localhost`,IP,`LH_ALLOWED_HOSTS`;
no host→false); read methods `GET/HEAD/OPTIONS` pass; else `Sec-Fetch-Site==="same-origin"` +
`Origin===subscriptionRequestOrigin`. `403 {"error":...}`. **Body JSON parse failure→400 `"Invalid
JSON body"` (where shown); `req.json().catch(()=>null)`→null defaults.** All `app/api/**` routes below
are `POST/GET/PUT/PATCH/DELETE` handlers in `app/api/**/route.ts`; `dynamic="force-dynamic"` on many;
`runtime="nodejs"` on plugin routes. `@/src/server` barrel. **`Response.json`.** Routes listed
`path` + method; request; response; status; server fn. (No route omitted.)

| Method | Path | Request | Response | Status | Server fn |
|---|---|---|---|---|---|
| POST | `/api/chat` | `{chatId:string, input:ChatInput}` | `{ok:true}`; or SSE `settledTurnResponse` (parallel-question); graded exception keeps open... ; `{ok:true}` on post-accept; `{ok:true,...}`... `settledTurnResponse`; SSE same dialect `/stream` | 200; 400 `Invalid JSON body`/`Unknown input type`/`ChatInputError`/`Problem unavailable`/`Question unavailable`; 403 background off / automatic deferred; 404 `Unknown chat`; 409 `A turn is already running for this session`/compaction/`submission...`; 412 `submission-stale`; 500 `Your input could not be saved. Please try again.`/`Failed to start the turn`; 503 `models_not_configured`/`provider_key_missing`/`model catalog`/`The selected model is unavailable.` | `handleChatRequest`→`handleChatInput`; `parseChatInput`; `inputAppends`; `preparePlugin*`; `persistTurn`; `runPiTurn`; `rememberTurnFailure`; `settledTurnResponse` |
| GET | `/api/chats` | query none; POST below | `{chats: ChatListItem[]}` `busy`,`compacting`,`phase`,`pendingQuestion`,`pendingProblem`,`messageCount`,`kind`,`settings`,... | 200 | `listChats`,`isTurnRunning`,`compactionInFlight`,`titleFromPrompt` |
| POST | `/api/chats` | `{title?, kind?("practice"), graphContext?:{propositions:[{id,name,statement}]}}` (≤64 picks) | `{id,title}`; stamps `settings` from `models.strong`; inserts `graph-context` marker | 200 (no explicit error) | `createChat`,`titleFromPrompt`,`chainsForSelection`,`formatChainLine`,`newGraphContextMessage`,`saveSettings`,`saveMessages` |
| GET | `/api/chats/[id]` | `?view=stats` optional | `{...ChatRecord(no imageSnapshots), messages, pluginQuestionAvailability, pluginProblemAvailability, pricing, turnInFlight, turnError, compacting, coverage}`; `?view=stats` `{turns, pricing}`; 404 `Not found` | 200/404 | `getChat`,`reconcilePluginQuestionCompatibility`,`pluginQuestionAvailabilityOf`,`pluginProblemAvailabilityOf`,`sessionCost`,`isTurnRunning`,`turnFailure`,`compactionInFlight`,`sessionCoverage`,`pendingPluginQuestionOf`,`activeProblemOf`,`getPluginQuestionTypeResolver`,`getPluginHost` |
| PUT | `/api/chats/[id]` | `{title}` non-empty trim | `{title}`; `updatedAt` NOT bumped | 400/404 | `renameChat`,`getChat` |
| DELETE | `/api/chats/[id]` | query `mode=preserve-graph\|delete-nodes` **required**; 400 `bad_mode` | `{ok:true,mode,stats,jobsRemoved,graphRevision}`; `{error,code,jobIds?}` | 400/404 `not_found`/409 `turn_in_flight`/`jobs_running`/503 `extraction_winding_down` | `deleteChatSession`,`deleteChatTraces`,`runningWorkBlocker`,`abortExtraction`,`discardChatDeliveries`,`clearTurnFailure`,`sideChats.stopAll`,`graphRevision`,`WIND_DOWN_TIMEOUT_MS=10_000`,`WIND_DOWN_POLL_MS=50` |
| POST | `/api/chats/[id]/dismiss` | `{input: DismissInput}` | `{ok:true}`; `{ok:true,parked:true}` 202; `record-changed` | 400 `ChatInputError`; 404; 202; 200 | `parseDismissInput`,`assertPluginQuestionInputAllowed`,`preparePluginQuestionDismissal`,`dismissAppends`,`reconcilePluginQuestionCompatibility`,`isTurnRunning`,`parkDismissal`,`abortTurn`,`saveMessages`,`emit` |
| POST | `/api/chats/[id]/artifact-ui` | `{input:{messageId,inverted:boolean}}` | `{ok:true}`; no turn/no SSE | 400/404 | `setSteerUiInverted`,`saveMessages`,`getChat`,`SteerDetails` |
| POST | `/api/chats/[id]/steer` | `{input:{type:"steer",id,text,images?}}` | `{ok:true}`; `{code:"submission-stale",error}` 412; `{error:"no live turn to steer"}` 409; `unknown chat` 404; `ChatInputError` 400 | 200/400/404/409/412 | `parseUserSteerInput`,`prepareAndSteerChat`,`steerLiveChat`,`prepareSubmissionImages`,`submissionImagePolicyKey` |
| GET | `/api/chats/[id]/stream` | none | SSE `TurnWireEvent` replay+live; `[DONE]`; `turn-settled`; optional `error` | 200/404 | `getChat`,`runningTurn`,`piTurnResponse`,`settledTurnResponse` |
| GET | `/api/chats/[id]/images/[snapshotId]` | `snapshotId` `/^[a-f0-9]{64}$/` | `ImageSnapshot`; `Cache-Control: private, no-store`; `Not found` | 200/404 | `getChat`,`imageSnapshots` |
| GET | `/api/chats/[id]/markdown` | none | `text/markdown`; `Content-Disposition attachment filename="<slug>.md"`; 404 | 200/404 | `sessionMarkdown`,`getChat`,`slugify` |
| PUT | `/api/chats/[id]/settings` | full `ChatSettings` `{model?,thinkingLevel?}` replace-whole `{}` clears; `parseSettingsBody` | `{settings}`; `{error,supported}` | 400/404 | `parseSettingsBody`,`validateChatSettings`,`clampChatLevel`,`saveSettings`,`effectiveSettings` |
| GET | `/api/chats/[id]/side-chats` | none | `{threads, answering}` | 200/404 | `sideChats.list` |
| POST | `/api/chats/[id]/side-chats` | `{threadId?|anchor,text,quotes?,quoteCitations?,retry?,requestId?,working?}` `SideAskInput`; `parseSideAskInput` | NDJSON `application/x-ndjson` `SideStreamEvent`; refusals JSON | 200; 400 `SideChatInputError`/other; 404; 409 `still being answered`; 503 `models_not_configured`/`provider_key_missing`/`model unavailable`; `requestId` dedupe | `sideChats.ask`,`parseSideAskInput`,`sideChatLessonDocument`,`sideChatModelTurns`,`streamSideAnswer`,`awaitCompaction` |
| PATCH | `/api/chats/[id]/side-chats/[threadId]` | `{open:boolean}` `parseSideOpenInput` | `{thread}`; `unknown chat`/`unknown thread` | 400/404 | `sideChats.setOpen` |
| GET | `/api/chats/[id]/side-chats/[threadId]` | none | NDJSON attach `{thread}`,`{text}`,`{done}`,`{error}`; `Cache-Control` | 200/404 | `sideChats.watch` |
| POST | `/api/chats/[id]/side-chats/[threadId]/stop` | none | `{ok:true}`; `No side answer is running` | 200/409 | `sideChats.stop` |
| POST | `/api/activity/abort` | `{kind:"job"\|"plugin-worker"\|"extraction"\|"turn", id}` id regex `^[A-Za-z0-9:_-]+$` | `{ok:true}`; `{ok:false,reason}`; 400 | 200;400;404 `not_found`;409 `not_running`; extraction always 200 | `abortJob`,`abortPluginWorkerActivity`,`abortTurn`,`abortExtraction` |
| GET | `/api/activity` | none | `{jobs,pluginWorkers,extractions,graphRevision}`; `dynamic` | 200 | `activityFeed`,`jobCost`,`catalogContextLimits`,`extractionStatuses`,`pluginWorkerActivities`,`graphRevision` |
| GET | `/api/jobs` | `?chatId=...` `/^[A-Za-z0-9_-]+$/` | `{jobs, turnInFlight}`; 400; `dynamic` | 200/400 | `listJobs`,`isTurnRunning`,`recoverStaleJobs`,`restoreProbeHandoff`,`restorePendingDeliveries`,`pump` |
| GET | `/api/events` | none | SSE `event:<type>\ndata:{payload}`; `: ping` 25s; `dynamic` | 200 | `eventsResponse`,`subscribe`,`SERVER_EVENT_TYPES` |
| GET | `/api/graph` | none | `graphView()` `{nodes,edges,sessions,observations...}` `dynamic` | 200 | `graphView` |
| GET | `/api/graph/costs` | none | `GraphCostSummary` `dynamic` | 200 | `graphCosts`,`graphCostSummary`,`callCost` |
| POST | `/api/graph/coverage/extract` | `{chatId:string}` | `{started:true}`202; `{started:false}`200; `{error...}`; `ModelsNotConfigured`/`ProviderKeyMissing` envelope 503; `model_unavailable` 503; `Practice...`400; `already...`409 | 200;202;400;404;409;503 | `extraction.startExtraction`,`ExtractionStageUnavailableError`,`formatExtractionError`,`getChat`,`abortExtraction`,`ModelsNotConfiguredError`,`ProviderKeyMissingError` |
| POST | `/api/graph/import` | multipart `files`, optional `paths`; bounded body `MAX_IMPORT_BODY_BYTES`, `MAX_IMPORT_BYTES=25MiB`, 3-wide; extensions `IMPORT_EXTENSIONS`; PDF `%PDF-`, `MAX_PDF_PAGES=1000`, no OCR; `validNotesPath` | `{results: ImportResult[]}`; `ImportResult {requestIndex,outcome completed|failed|partial|aborted|busy,filePath,ok,stats?,error?,code?,missing?,provider?,slots?,notice?}`; `sources-changed`; 400;413;500-ish per-file | 200;400;413 | `readBoundedFormData`,`FormBodyLimitError`,`convertPdf`,`joinPages`,`extraction.importNotes`,`sourceDirectory.registerImport`,`NotesImportError`,`ModelsNotConfiguredError`,`ProviderKeyMissingError`,`PROVIDER_KEY_MISSING_CODE`,`emit`; `UNSUPPORTED_TYPE_MESSAGE`; `validNotesPath`; `sourceDirectory`; `MAX_IMPORT...`; (`lib/notes-import-limits`,`lib/bounded-form-data`) |
| DELETE | `/api/graph/nodes/[id]` | none | `{stats,graphRevision}`; `{error,code}` | 200;400;404;409 | `deleteGraphNode`,`deleteNodeTraces`,`graphRevision` |
| PUT | `/api/graph/positions` | `Record<id,{x,y}>`; `MAX_COORD=1e6`; known ids + `arg_`; finite | `{positions}` sanitized; 400 invalid JSON | 200/400 | `commitPositions`,`deriveView`,`getGraph`,`settleGraphLayout`,`writePositions`,`MAX_COORD`,`dynamic` |
| GET | `/api/graph/render-settings` | none | bare `GraphRenderSettings` or bare `null` first boot `dynamic` (verified 10 Dec 2026: route returns `readRenderSettings()` directly — the route doc's `{settings}` is wrong; file is `<data>/graph/render-settings.json`, `config.ts:93`) | 200 | `readRenderSettings` |
| PUT | `/api/graph/render-settings` | body → `sanitizeRenderSettings` | bare sanitized `GraphRenderSettings` `dynamic` | 200/400 invalid JSON | `writeRenderSettings`,`sanitizeRenderSettings` |
| GET | `/api/graph/sources` | none | `sourceDirectory.read()`; 500 | 200/500 | `sourceDirectory.read` |
| POST | `/api/graph/sources` | `readOrganizationAction` body | `sourceDirectory.change(...)`; `SourceOrganizationInputError`400 (verified 10 Dec 2026: route has no `emit` finally — emits come from inside `change()`/store writes, `route.ts:22-28`) | 200/400/500 | `sourceDirectory.change`,`readOrganizationAction`,`SourceOrganizationInputError` |
| DELETE | `/api/graph/sources` | `readOrganizationAction` | `deleteSources(...)`; `SourceDeletionError`; `SourceOrganizationInputError`400; emits | 200/400/500; `SourceDeletionError.status`; `emit` finally | `deleteSources`,`readOrganizationAction`,`SourceDeletionError`,`emit`,`settleChatsForDeletion`,`deleteIdleChatRecord` |
| DELETE | `/api/graph/sources/folders/[id]` | `?mode=preserve-graph\|delete-nodes` + reviewed scope body `readOrganizationAction` | `{ok:true,...}`; `SourceDeletionError`; `bad_folder_scope`400; `error`500; emits | 200;400;`SourceDeletionError.status`;500; `emit` finally | `deleteFolderWithSessions`,`readOrganizationAction`,`settleChatsForDeletion`,`emit` |
| GET | `/api/graph/status` | none | `{runs:[{id,chatId,title,phase,startedAt,usage,part?}]}` `dynamic` | 200 | `extractionStatuses`,`chatStore`,`ExtractionPhase` |
| GET | `/api/keys` | none | `{keys,providers}` masked last4+length; `shadowedByEnv`; `source`; no plaintext | 200 `dynamic` | `keyStatuses`,`providerKeyList`,`AUTH_PROVIDER_KEYS`,`CURATED...` |
| PUT | `/api/keys/[id]` | `{value:string}` shape-only; `id` writable `isWritableAuthKey` | `{status}`; `unknown key`404; `AuthStorageError`500 `No changes were saved` | 400/404/500 `dynamic` | `saveKey`,`isWritableAuthKey`,`AuthStorageError`,`STORAGE_ERROR` |
| DELETE | `/api/keys/[id]` | `id` | `{status}` idempotent; `unknown key`404; `AuthStorageError`500 | 200/404/500 `dynamic` | `deleteKey`,`isWritableAuthKey`,`AuthStorageError` |
| GET | `/api/models` | none | `modelCatalogHttp()`; `Cache-Control:no-store`; `dynamic` | 200 | `refreshConnectionCatalog`,`modelCatalogHttp`,`refreshModelCatalog` |
| POST | `/api/models` | none | `{outcome,catalog}` `ModelCatalogHttpRefreshResponse`; `Model catalog refresh failed`502 | 200/502; `Cache-Control`; `dynamic` | `refreshModelCatalog`,`modelCatalogHttp`; **only explicit pi.dev refresh; proxy-guarded** |
| GET | `/api/settings` | none | `{settings}` sanitized delta or `null`; `fileAccessError?` `dynamic` | 200 | `settingsStore.readSettings`,`fileAccessConfigurationError` |
| PUT | `/api/settings/[section]` | complete section body; `section∈general,chat,agent,appearance,graph,compaction,models,dictation,claudeCode`; strict | `{settings,fileAccessError?}`; `unknown settings section`404 `supported`; `ChatInput...`400; catalog 400; `unknown theme`400; orphan-heal; clamp-on-write | 400/404 `dynamic` | `SETTINGS_SECTIONS`,`validateChatSettings`,`validateModelsSettings`,`isBuiltinThemeId`,`themeStore`,`promptOverrides`,`clampChatLevel`,`clampModelsLevels`,`writeSettingsRecord`,`refreshWorkerRequestAdmission`,`fileAccessConfigurationError`,`allSegmentPaths`,`readSettingsRecord`,`emit`... |
| GET | `/api/settings/prompts` | none | `{prober,teacher,practice: SegmentInfo[]}` `{path,sourceText,overrideText,enabled,shared}` `dynamic` | 200 | `effectivePromptSegments`,`readSettingsRecord`,`allSegmentPaths` |
| PUT | `/api/settings/prompts/[...segment]` | `{text:string}`; current source segment `allSegmentPaths`; `isValidSegmentPath` | `{path,text}`; `invalid segment path`400; `not a current source segment` `supported`400 | 200/400 `dynamic` | `promptOverrides.writeOverride`,`allSegmentPaths`,`isValidSegmentPath`,`decodeURIComponent`,`segmentPathFrom` |
| DELETE | `/api/settings/prompts/[...segment]` | `[...segment]` | `{path,deleted:true,switchCleared}`; clear switch first then unlink; idempotent; `invalid segment path`400 | 200/400 `dynamic` | `promptOverrides.deleteOverride`,`readSettingsRecord`,`writeSettingsRecord`,`isValidSegmentPath` |
| GET | `/api/stt/token` | none | `{token}`; `message` | 503 no key; 502 `Deepgram...`/unreachable; `POST`-less GET; **Deepgram `/auth/grant` ttl_seconds=300; Member** | 200/502/503 | `keyValue("DEEPGRAM_API_KEY")`,`formatTokenGrantError`,`fetch`,`POST https://api.deepgram.com/v1/auth/grant` |
| GET\|PUT\|DELETE | `/api/stt/custom-key` | PUT `{baseUrl,key}` (32KiB bounded JSON, `application/json` only); baseUrl must normalize-equal the saved dictation URL; key `^[!-~]{1,8192}$` | `{keyPresent}`; `{message}`; `Cache-Control:no-store`; in-handler `apiRequestRefusal` (403) | 200;400 `Invalid credential request.`/`Invalid JSON.`/`Enter a valid non-empty API key.`;403;409 `Save the custom transcription URL first…`;413;415 `Expected JSON.`;499 cancelled;500 | `customSttKeyGet`,`customSttKeyMutation`,`customSttKey`,`writeCustomSttAuth`,`readBoundedJson` |
| GET | `/api/stt/local` | none | `LocalSttStatus {model:{…status,id,label}}`; `Cache-Control:no-store` | 200 | `localSttStatusResponse`,`createLocalSttModel` (`PARAKEET_V3`) |
| POST\|DELETE | `/api/stt/local/model` | none | POST: status (download fire-and-forget, errors surface in status); DELETE: status after removal; `{error}`; `Cache-Control:no-store` | 200;409 `Model removal is in progress`;500 `Could not remove the on-device speech model` | `localSttDownloadResponse`,`localSttRemoveResponse` |
| POST | `/api/stt/transcribe/[engine]` | `application/octet-stream` s16le mono PCM (≤10 min); recording-config header snapshot must still be current; engine ∈ dictation ids ≠ deepgram | `{text}`; `{message}` (`failure()` envelope) | 200;400 invalid/stale config;403 guard;404 `Unknown batch dictation engine.`;413;415 `Expected PCM audio.`;499;502 upstream;503 `…needs an API key in Settings.`/custom unconfigured;504 timeout | `batchTranscriptionPost`,`transcribeParakeet`,`customSttKey`,`keyValue` |
| GET | `/api/claude-code` | request (host checks) | `claudeCodeInstallationResponse`; installation/version only; no auth/model | 200; `claude-code.ts` | `claudeCodeInstallationResponse`,`src/server/claude-code` |
| GET\|POST | `/api/subscriptions` | method+body provider-specific; `subscriptionControlsResponse`; `runtime=nodejs`,`dynamic` | provider-specific; `subscriptions-changed` | `subscriptionControlsResponse` (02) |
| GET\|POST | `/api/subscriptions/browser` | `subscriptionBrowserResponse` | provider-specific; `runtime`,`dynamic` | `subscriptionBrowserResponse` (02) |
| GET\|POST\|PATCH\|DELETE | `/api/custom-provider` | `customProviderGet`/`customProviderMutation`; `dynamic`; `syncCustomProvider` | provider-specific; `custom-provider*` | `customProviderGet`,`customProviderMutation`,`syncCustomProvider` (02) |
| GET | `/api/search` | none | `{available,engine,reason}`; no secrets `dynamic` | 200 | `searchStatus` |
| GET | `/api/themes` | none | `{themes:[BUILTIN_THEMES,...customs]}` `dynamic` | 200 | `themeStore`,`BUILTIN_THEMES`,`isBuiltinThemeId`,`isThemeId` |
| POST | `/api/themes` | `ThemeFile{name,mode,colors}` `parseThemeFile`; id slug + `-2/-3`; reserved builtins | `{theme}`201; 400; `name must produce...`; `body must be JSON` | 201/400 `dynamic` | `parseThemeFile`,`themeIdFromName`,`themeStore`,`isThemeId`,`isBuiltinThemeId`,`writeTheme` |
| DELETE | `/api/themes/[id]` | `id`; builtin→400; unknown→404 | `{theme}`; reset active→`default`; keep overrides | 200/400/404 `dynamic` | `themeStore`,`isBuiltinThemeId`,`readSettingsRecord`,`writeSettingsRecord` |
| GET | `/api/plugin-catalog` | request; `communityPluginCatalog.list`; `runtime`,`dynamic` | catalog provider-specific |
| GET | `/api/plugin-catalog/[id]` | `id`; `communityPluginCatalog.readme` | provider-specific |
| POST | `/api/plugin-catalog/[id]` | `communityPluginCatalog.install` | provider-specific |
| DELETE | `/api/plugin-catalog/[id]` | `communityPluginCatalog.uninstall` | provider-specific |
| GET | `/api/plugin-catalog/[id]/image` | `id`; `readmeImage` | provider-specific `runtime`,`dynamic` |
| GET | `/api/plugins` | none | `pluginTransport.list()` `runtime`,`dynamic` |
| POST | `/api/plugins` | `pluginTransport.refresh` | provider-specific |
| PUT | `/api/plugins` | `pluginTransport.setCommunityEnabled` | provider-specific |
| PUT | `/api/plugins/[id]` | `pluginTransport.setEnabled` | provider-specific |
| POST | `/api/plugins/[id]/call` | `pluginTransport.call` | provider-specific `runtime`,`dynamic` |
| GET | `/api/plugins/[id]/assets/[...file]` | `id`,`file[]`; `pluginTransport.asset`; allowlisted; no private data | provider-specific `runtime`,`dynamic` |
| POST | `/api/plugins/[id]/documents/markdown` | provider-specific `createPluginDocumentRoute` | provider-specific | `runtime`,`dynamic`; **proxy-bypass exact route** (still desktop-auth via handler `apiRequestRefusal`) |
| OPTIONS | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| GET | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| HEAD | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| PUT | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| PATCH | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| DELETE | `/api/plugins/[id]/documents/markdown` | `createPluginDocumentRoute` | provider-specific |
| `proxy` | `/api`, `/api/*` (matcher; exempt exact `POST /api/plugins/[id]/documents/markdown`) | `apiRequestRefusal` | `403 {error} no-store` | 403; `proxy.ts` | `apiRequestRefusal`,`desktopAPIAuthorized`,`browserAPIRefusal`,`browserOnlyMode`,`browserHostAllowed`,`LH_*`,`NextResponse.next` |

**Route count.** 54 `route.ts` files under `app/api/**` (verified `find app/api -name route.ts | wc -l` = 54; the dictation wave added
`stt/custom-key`, `stt/local`, `stt/local/model`, `stt/transcribe/[engine]` to the earlier 50) + `proxy.ts`. All `app/api/**` routes in
`learnharness/` included. `POST /api/settings/defaults` legacy alias in a comment has no route *(verify)*.
Plugin routes' exact response shapes/statuses live in `docs/plugin-*` + `src/server/plugin-transport.ts`;
**05-plugins-and-themes** pins those; the route file binds method→server fn, preserved here *(verify
exact plugin bodies against 05)*. `POST /api/plugins/[id]/documents/markdown`... `OPTIONS` etc.
(See `docs/plugin-architecture.md`, `docs/plugin-api/*`.)

### A.1 `ChatInput` reference (for `POST /api/chat`)

```jsonc
{ "type":"text", "text": "...", "images": [ImageContent...] }
{ "type":"answer", "toolCallId":"...", "answer": QuestionAnswerData, "occurrence": {messageId,contentIndex,toolCallId,toolName} }
{ "type":"continue" }
{ "type":"retry" }
{ "type":"retry-question", "messageId":"...", "contentIndex":0, "toolCallId":"..." }
{ "type":"thinking", "problemCallId":"...", "text":"...", "images":[...], "occurrence":{...} }
{ "type":"next" }
{ "type":"plugin-question-answer", "questionId":"...", "occurrence":{...}, "answer": <JSON>, "thinking"?, "readingThinking"?, "images"?:PluginSubmissionImages }
{ "type":"plugin-problem-submission", "problemId":"...", "occurrence":{...}, "submission": <JSON>, "thinking"?, "images"?:PluginProblemSubmissionImages }
// server-only: { "type":"steers", "steers": LhMessage[] }
```

### A.2 `DismissInput`, `UserSteerInput`, `SteerMessage`, `ServerEvent`, `SideStreamEvent`. See §3/§4/§5/§2 + `src/core/*`.

### A.3 Non-`app/api` HTTP. `proxy.ts`; Electron/`src/server/desktop-access`; (`POST /api/...` only `app/api`; plugin host routes listed; no other `app/**` route handlers in `app/api`). (Electron in 07.)

---

## Sources consulted

Reference repo `learnharness/` (read-only): `docs/architecture.md`, `docs/README.md`, `README.md`,
`docs/compaction-accounting.md`, `docs/tool-content-recovery.md`, `docs/plugin-api/native-messages.md`,
`docs/plugin-*`, `src/server/*`, `src/server/pi/*`, `src/core/*`, `src/agent/*`, `src/store/*`,
`src/core/contracts/*`, `app/api/**`, `proxy.ts`, `config.ts`, `instrumentation.ts`, `tests/` (names).
Pi packages `@earendil-works/pi-agent-core`, `@earendil-works/pi-ai` 1.7.0 (per `package.json` + brief;
not vendored). `@earendil-works/pi-coding-agent` 1.4.0 MIT attribution in `docs/compaction-accounting.md`.
Everything not directly read is marked *(verify)*.
