# Subscription-cycle design brief (the D14 family)

Status: **design spike — read-only**. No code, spec, or tracker changes accompany
this document. Oracle: `learnharness/` @ `f3622a82` (clean tree). Rust tree:
working tree with one pre-existing unrelated modification (`PORT-PLAN.md`,
+16 lines, not from this task).

Scope: the family of deviations that exist because Rust has no port of the TS
subscription request cycle — G1 remainder (`usageWasAdmitted` gate), D14
(compaction summarizer), D31/D88 (extraction admission engine leg),
D57 (wake-budget refusal scope), D70 (plugin inference consent),
D74 (catalog gate/refresh), D77 (subscription routes). Every behavioral claim
below carries an oracle or Rust `file:line`.

---

## 1. What the TS subscription cycle IS, mechanically

### 1.1 The pieces (all in-process in TS; one Node process)

| Piece | File | Role |
|---|---|---|
| `SubscriptionRequestCycle` | `src/agent/subscription-request-cycle.ts` (151 lines) | Per-turn admission state machine: event hold/release, staged-input commit, denial classification, foreground resume |
| `ChatGPTRequestCycle` | `src/agent/chatgpt-request-cycle.ts:1-4` | Pure alias of the above |
| Bridges | `src/agent/chatgpt-bridge.ts`, `src/agent/subscription-bridge.ts` | Connection state (status/catalog/scope), leases, per-request abort controllers, change listeners |
| Streams | `src/agent/chatgpt-stream.ts`, `src/agent/subscription-stream.ts` | `StreamFunction` wrappers: scope capture → lease → gated fetch |
| Connections facade | `src/agent/subscription-connections.ts:5-23` | `isSubscriptionProvider`, `connectionBackgroundAllowed`, `connectionScopeCurrent`, `onSubscriptionChange` |
| Owners | `electron/chatgpt.cjs`, `electron/subscriptions.cjs` (+ `*-ipc.cjs`, `subscription-store.cjs`) | Durable credentials, OAuth login, token refresh, catalog fetch; reached over Electron IPC (`process.send`) in desktop mode, in-process in web mode (`src/server/web-subscriptions.ts`) |
| Worker pool | `src/agent/worker-request-admission.ts` | Process-global FIFO (default 8); marks never-invoked usage unadmitted |

Engine choice is centralized: `piEngineForSpec` picks `chatGPTStream` for
`provider === "chatgpt"`, `nativeSubscriptionStream` for the two native logical
ids, else `models.streamSimple` (`src/agent/models.ts:221,273`). Subscription
providers are exactly `chatgpt` + `github-copilot-subscription` +
`xai-subscription` (`src/core/contracts/subscriptions.ts:4-10`,
`subscription-connections.ts:5`). Claude Code is **not** a subscription
provider (see §3.6).

### 1.2 One model request, step by step

1. **Purpose classification.** `prepareRequest` fires before every provider
   request. The teacher agent classifies unseen message ids with
   `nativeInputCause` (learner/automatic/neutral); any automatic input flips
   the shared `callPurpose.background` to `true`, a learner input flips it
   back (`src/agent/teacher-agent.ts:407-422`). The cycle's own `prepare()`
   runs alongside (`teacher-agent.ts:423`): it snapshots the request messages,
   collects the automatic ids, and computes `foregroundOwed ||= learner ||
   (!inheritedBackground && needsContinuation(retained))`
   (`subscription-request-cycle.ts:69-82`). `inheritedBackground` is the
   purpose at cycle construction; a missing/unrecognized id never grants
   foreground (`teacher-agent.ts:418`).
2. **Scope capture.** The subscription stream builds the admission scope and
   calls `lifecycle.captured(scope)` before leasing
   (`chatgpt-stream.ts:102-104`, `subscription-stream.ts:47`).
   `AdmissionScope = {accountId, epoch, authorityRevision, selectedModelId}`
   (`subscription-request-cycle.ts:5`). ChatGPT scope requires connected +
   catalog account == active account + model in catalog
   (`chatgpt-bridge.ts:89-93`); native scope requires `connectionId` +
   connected + model in snapshot (`subscription-bridge.ts:105-110`). The
   cycle stores a copy plus `originalScope`; a resumed cycle whose scope
   changed throws `"Subscription recovery scope changed"` (cycle `:95-99`).
3. **Lease.** `chatGPTLease` / `subscriptionLease` re-check scope currency,
   ask the owner for credentials, then re-check scope + returned stamp/scope
   equality (`chatgpt-bridge.ts:98-103`, `subscription-bridge.ts:121-126`).
   The owner enforces the same checks server-side (ChatGPT:
   `electron/chatgpt.cjs:368-375,425-428`; native:
   `electron/subscriptions.cjs:130-131,226-234`, including the background
   consent check at `:229,232`). No API-key fallback exists anywhere: ChatGPT
   dispatches via a synthetic `openai` transport carrying only the leased
   token (`chatgpt-stream.ts:106-114`), native via the provider's own
   `streamSimple` with leased auth (`subscription-stream.ts:55-56`); both set
   `maxRetries: 0` (`chatgpt-stream.ts:113`, `subscription-stream.ts:56`).
4. **Dispatch gate (the commit point).** The transport's `fetch` is wrapped:
   before delegating, it re-checks abort/scope/background, calls
   `lifecycle.beforeDispatch(scope)`, and only then performs the real fetch
   (`chatgpt-stream.ts:115-121`, `subscription-stream.ts:57-60`). A second
   fetch after commit throws (`"ChatGPT does not retry admitted requests"`,
   `chatgpt-stream.ts:117`). `beforeDispatch` throws
   `"Subscription admission cancelled"` if aborted, already denied/committed,
   scope mismatch, or `!scopeCurrent(scope)` (cycle `:100-101`).
5. **Event hold/release.** The turn runner subscribes to the agent through
   `cycle.hold(event)` (`src/server/pi/ui-stream.ts:273-276`). `agent_start`
   passes once; `turn_start` and everything while uncommitted is held;
   `agent_end` is always held (settle only after Pi clears the run)
   (cycle `:83-94`). On commit, staged automatic input is durably saved
   **synchronously before visibility and fetch** (cycle `:102-108`), staged
   `message_start/end` events are spliced after `turn_start`, and the held
   queue is released to subscribers in order (cycle `:109-115`). The handler
   wires `commitStaged` to `saveMessages` + `noteSteersDurable`
   (`src/server/chat-handler.ts:684-688`).
6. **Denial classification.** If the stream fails before commit, it calls
   `lifecycle.noDispatch(kind)` with the result of `chatGPTDenial` /
   `subscriptionDenial` (`chatgpt-stream.ts:150`,
   `subscription-stream.ts:84`). Kinds are `"background" | "all" | "other"`
   (cycle `:6`): caller abort or controller reason `"all"` → `all`; missing/
   stale scope → `other`; controller reason `"background"` → `background`;
   non-background request → `other`; otherwise a fresh status read decides
   (`chatgpt-bridge.ts:105-114`, `subscription-bridge.ts:131-139`). Bridges
   abort in-flight controllers on status change: full invalidation aborts
   all, consent revocation aborts only background-flagged controllers
   (`chatgpt-bridge.ts:36-39`, `subscription-bridge.ts:37-41`). This is how
   consent revocation mid-turn works: the foreground request survives, the
   background one is denied at its next fetch gate.
7. **Finish / foreground resume.** After `agent.continue()` returns, the
   runner calls `finishNativeCycle` in a `do…while(!sawAbort)` loop
   (`ui-stream.ts:280-292`). Outcomes (cycle `:119-150`):
   - **Local rejection** (`rejectLocalRequest`, side-context budget):
     automatic + rejected ids are restored to the wake queue, retained
     messages settle, **no** foreground retry (cycle `:120-132`; wired at
     `teacher-agent.ts:424-428`, `chat-handler.ts:703-711`).
   - **No denial:** settle (cycle `:133`).
   - **Denied:** automatic ids restored via `restoreAutomatic`, admission
     promise resolves `false` (cycle `:134-138`); retry iff
     `denied === "background" && !userAborted && !resumed && foregroundOwed
     && scopeCurrent(scope)` — then `purpose.background = false`,
     `seen = retainedIds`, **staged input is dropped, never resurrected**,
     and the runner loops `agent.continue()` on the retained messages
     (cycle `:139-147`, `ui-stream.ts:282-292`). Full invalidation (`all`)
     never retries under a new authority (test:
     `tests/chatgpt-request-cycle.test.ts:139`).
8. **Staged automatic (steers turns).** For subscription providers,
   `steers` input is *not* write-ahead: it rides in the agent messages but
   `persistBaseCount` stays at the pre-steer length
   (`chat-handler.ts:618-619,621-624`). It becomes durable only at
   `beforeDispatch` (step 5). If admission resolves `false`, the POST
   answers 403 `"Automatic follow-up remains deferred in its queue."`
   (`chat-handler.ts:986`). BYOK steers write-ahead normally
   (`chat-handler.ts:621-622`).

### 1.3 `usageWasAdmitted` — object identity, and why it breaks at the seam

```ts
const USAGE_KEY = Symbol.for("lh.subscription.unadmittedUsage");
const unadmittedUsage = globalThis[USAGE_KEY] ??= new WeakSet<object>();
export function markUnadmittedUsage(usage: object): void { unadmittedUsage.add(usage); }
export function usageWasAdmitted(usage: object): boolean { return !unadmittedUsage.has(usage); }
```
(`subscription-request-cycle.ts:7-12`; comment `:10`: *"Transient identity
only: no new provenance field enters saved native messages."*)

Semantics: **admitted unless positively marked**. Marking happens at exactly
three sites, always for a request that never reached the provider:

- worker-pool stream cancelled before the transport was invoked
  (`worker-request-admission.ts:130`, `if (!this.invoked)`);
- native subscription stream error before commit, and provider-mismatch
  (`subscription-stream.ts:84`, `:32`);
- plugin inference finalize when its per-call lifecycle never saw
  `beforeDispatch` (`plugin-inference.ts:143-145`).

ChatGPT's stream does **not** mark; instead the turn collector also requires
`cycle.acceptsUsage(message)` ≡ cycle committed
(`subscription-request-cycle.ts:117`, `teacher-agent.ts:437`). Net effect is
identical, achieved by two mechanisms. Consumers (all gate money on it):
teacher collector (`teacher-agent.ts:437`, plus aborted check), shared runner
(`pi-run.ts:136` — unadmitted error sets `errorMessage` and skips
`onUsage`/`onAssistantMessage`/step), side chat (`side-chat.ts:213`), plugin
workers (`plugin-workers.ts:212`), plugin agents (`plugin-agents.ts:221`),
plugin inference (`plugin-inference.ts:108,210`).

**Why identity:** the `usage` object is created by the provider stream and
flows **by reference** through Pi events to subscribers in the same process.
Membership in a `WeakSet` is the only provenance, deliberately: *"no new
provenance field enters saved native messages"* (cycle `:10`), and
*"no credentials, persisted provenance or wire protocol"* (cycle `:28`).

**What breaks across the JSON seam:** in Rust the sidecar serializes each
`message_end` event to NDJSON (`sidecar/pi-host/src/main.mjs:292-294,35`).
Rust receives a fresh object; `WeakSet` membership is unknowable. Any port
must therefore replace identity with an explicit transient wire annotation
(§4, DD-2) that is stripped before persistence. A second, subtler break:
TS subscribers see the *same* message object Pi holds, so `partial` copies in
streams (`{...message, provider}`) share the usage reference; over JSON each
event is an independent snapshot, so admission must be stamped per event at
the sidecar, not inferred host-side from message ids.

### 1.4 D10 precedent — does `prepareArguments` apply here? No (with one caveat)

D10 (`spec/parity-deviations.md:35`): Pi 1.7 calls `prepareArguments`
**synchronously, without await, then clones** — a host round-trip there fails
every tool call (`#<Promise> could not be cloned`, verified). Hence the
sanctioned JS mirror `sidecar/pi-host/src/heal.mjs`.

The subscription seams are different in kind:

- Pi's `prepareRequest` hook **is** awaited by Pi. TS uses it async
  (`pi-run.ts:98-101`); the current Rust sidecar already round-trips it to
  the host for `validateContext` and it works (`main.mjs:279-288`, with the
  empirical note at `:277-278`).
- The fetch wrapper is sidecar/transport code, not a Pi hook: it can `await`
  a host callback **before** calling the real `fetch` and still be
  synchronous with respect to dispatch (nothing reaches the provider until
  the await resolves). TS's own wrapper is sync only because the save is
  in-process (`chat-handler.ts:684-688`).

So no synchronicity forcing exists for cycle callbacks, and D10's mirror
justification does not transfer. **Caveat:** one race survives any design —
between a host "commit" answer and the real fetch, the connection can change.
TS mitigates with a bridge-owned `AbortController` composed into the request
signal (`chatgpt-stream.ts:89-90`, `subscription-stream.ts:36-37`); that
controller must live wherever the lease lives (sidecar, §4), regardless of
where cycle state sits.

### 1.5 Where can cycle state live? Two topologies

**Option A — sidecar-resident cycle + bridges (recommended, DD-1).**
`SubscriptionRequestCycle`, both bridges, both streams, and both owners
(ported from `electron/*.cjs`, which are already dependency-injected plain
Node) live in `sidecar/pi-host/`. This reproduces the TS topology exactly:
in TS all of it sits in the agent layer; the Rust split puts the agent layer
in the sidecar (`spec/07-architecture.md:143` assigns hooks/policy to Rust
via "thin TS hook adapters" — the cycle is precisely such an adapter-shaped
mechanism, but its durable effects need host callbacks). Rust keeps only
callbacks: `commitStaged` (save messages — awaited in the fetch wrapper
before the real fetch, so durability-before-visibility is preserved),
`restoreAutomatic` (wake registry), and change notifications
(re-pump / un-hand steers). `usageWasAdmitted` works natively sidecar-side
(same `WeakSet` trick); the sidecar stamps a transient admitted flag on
outgoing `message_end` notifications for Rust consumers (DD-2).
Cost: a second rule-6 exception (expanding D10), JS-side cycle logic needing
pinned tests, `jose` dependency for ChatGPT JWKS verification
(`electron/chatgpt.cjs:237`).

**Option B — Rust-resident cycle, sidecar bridges/streams.**
Cycle state machine in `lh-server`; sidecar keeps bridges+owners+streams and
calls `hook.beforeDispatch(scope)` (awaited) / reports `noDispatch(kind)` in
its response. Costs: the denial-kind tables (`chatgpt-bridge.ts:105-114`,
`subscription-bridge.ts:131-139`) must be split across the seam (sidecar
knows controller reasons; Rust knows foregroundOwed); event hold/release
moves to Rust (held events must not enter the turn log until release —
ordering against NDJSON notifications must be re-proven); `resumeForeground`
needs a new sidecar continue loop driven by a host `cycleFinish` hook anyway.
Cleaner rule-6 posture, materially more invention risk.

Recommendation: **A**, because the mechanism's load-bearing properties
(hold/release ordering, commit-before-fetch, resume loop, denial tables) are
all process-local in TS and Option A preserves them byte-for-byte, while
Option B re-derives each across a wire. Either way the deviation must be
recorded and owner-approved; Option A needs a D10-style exception line.

### 1.6 Current Rust sidecar surface (what exists to build on)

- Worker FIFO pool already ported (`sidecar/pi-host/src/admission.mjs`,
  wired at `main.mjs:207-210`), but its header records the deliberate
  omission: *"TS also marks never-invoked usage unadmitted… no such consumer
  in the sidecar"* (`admission.mjs:23-28`). Under Option A this omission is
  closed by the cycle's own `WeakSet`.
- `resolveEngine` knows only faux + builtin catalog + custom
  (`main.mjs:159-178`); `subscription` providers `chatgpt` /
  `github-copilot-subscription` / `xai-subscription` are absent from the
  builtin catalog (builtin ids are `github-copilot`/`xai`), so today they
  throw `` `${provider} catalog has no model ${id}` `` (`main.mjs:162-163`).
- `models.list` returns builtin (+custom) rows with `keyPresent` from
  `checkAuth` (`main.mjs:322-351`) — no subscription rows exist to return.
- Protocol: `AgentRunParams` has `worker_concurrency` /
  `bypass_worker_admission` but **no background/purpose field**
  (`crates/lh-pi-protocol/src/lib.rs:220-248`); `ModelSpec` has no
  subscription fields (`lib.rs:89-105`). Both are additive wire changes (S1).
- No Claude continuation handoff in the sidecar pool (documented
  simplification, `admission.mjs:4-21`) — out of scope here (§3.6).

## 2. Background consent (`canStart`) — exact predicate

### 2.1 TS

Compaction eligibility at both call sites is the same two-factor predicate:

```ts
canStart: () => !isTurnRunning(chatId) && connectionBackgroundAllowed(provider)
```
(gate: `chat-handler.ts:407`; kick builder: `chat-handler.ts:946,955`).

`chat-handler`'s local `connectionBackgroundAllowed` (`chat-handler.ts:100-104`)
= `subscriptionBackgroundAllowed(provider) && (provider !== CLAUDE_CODE_PROVIDER
|| providerKeyPresent(provider))`, where the subscription half
(`subscription-connections.ts:11-15`) is: ChatGPT →
`chatGPTBackgroundAllowed()` = connected && `allowBackgroundUse`
(`chatgpt-bridge.ts:84-85`); native logical id →
`nativeSubscriptionBackgroundAllowed` = connected && `allowBackgroundUse`
(`subscription-bridge.ts:101`); **every other provider → `true`** (ordinary
API connections have no gate). Compaction consults `canStart` only for
**new** runs (`compaction.ts:322` ensure, `:352` kick); in-flight runs are
structurally awaited regardless (`compaction.ts:313-321`). `compact()` itself
re-checks only `isTurnRunning` (`compaction.ts:191`).

**No job-kind state enters the predicate.** The complete state needed is:
(1) turn liveness for the chat (`isTurnRunning`); (2) per-subscription-provider
connection state `{connected, allowBackgroundUse}`; (3) for Claude Code only,
CLI availability. Note compaction's engine is built with
`background=true` and **no lifecycle** (`chat-handler.ts:357,948`), so the
cycle object never gates summaries — admission for the summarizer is
stream-internal (lease + scope + consent re-checks,
`subscription-stream.ts:41-44,74`) plus `canStart` plus pi-run's
`usageWasAdmitted` filter. Any consent revocation mid-summary surfaces as a
stream error → logged, record untouched, next gate retries
(`compaction.ts:292-296`).

`allowBackgroundUse` is **not a settings key**. It lives in the credential
files: ChatGPT state `allowBackgroundUse !== false` plus a runtime intent
(`electron/chatgpt.cjs:139,485-498`); native per-provider state default
`true`, persisted on consent toggle (`electron/subscriptions.cjs:53,133-137`).
No settings migration is needed; the files already exist in user data dirs
and are already denylisted by the Rust fs guard
(`crates/lh-server/src/jobs.rs:4162-4164`).

### 2.2 Rust now (two different narrowings, opposite directions)

- **Compaction:** `can_start: !app.is_running(chat_id)` only — consent half
  missing (self-documented, `crates/lh-server/src/compaction.rs:712-716`).
  A subscription-model chat would compact via the plain run (which in fact
  catalog-misses in the sidecar today, §1.6, and is swallowed as a logged
  failure — record untouched, coincidentally TS-shaped).
- **Wake/jobs:** `background_allowed()` returns **false for every
  subscription provider unconditionally** (`jobs.rs:243-274`, delegated D2
  default), and `provider_key_present` likewise returns `false` for
  subscription providers (`jobs.rs:454-456`). So wakes refuse even when the
  user granted consent, while compaction would run regardless.

### 2.3 Faithful port needs

A connection registry (in the sidecar under Option A; mirrored as a
read-model in Rust) holding per provider: `statuses`/`stamp`
(epoch/authorityRevision/revision), `allowBackgroundUse`, catalog models,
`connectionId`/`catalogAccount` — i.e. the bridge state
(`chatgpt-bridge.ts:11-15`, `subscription-bridge.ts:7-14`) and the owner
snapshots that feed it (`electron/chatgpt.cjs:187-212`,
`electron/subscriptions.cjs:58-71`). Rust needs a provider-parameterized
`connection_background_allowed(provider)` replacing/companion to
`jobs.rs:266-274`, plus `onSubscriptionChange` re-pump semantics (§3.3).
`is_running` already exists (`crates/lh-server/src/app.rs:762`).

## 3. BYOK vs subscription matrix (per path)

Effort scale: S ≤ ~1 day, M ≤ ~1 week, L = multi-week batch. All effort
figures assume the §4 batching (shared S1/S2 substrate counted once, in S2).

### 3.1 Conversation turns (prober/teacher/practice) — the cycle itself

- **TS:** full cycle (§1.2): staged steers, side-context admission deferred
  to `beforeDispatch` (`chat-handler.ts:348-352,712`), local-rejection
  restore, foreground resume, extraction trigger and settle-kick compaction
  gated on `requestCycle.dispatched` (`chat-handler.ts:904,942`), usage gated
  on committed + admitted (`teacher-agent.ts:437`). Key gate refreshes the
  connection catalog first and refuses subscription **steers** with 403 when
  consent is off (`chat-handler.ts:321-325`).
- **Rust now:** no cycle; write-ahead always; side entries admitted at
  `validate_context` (BYOK branch, self-noted `crates/lh-server/src/turn.rs:1871-1901`);
  every reported usage admitted by construction (`turn.rs:2192-2227`);
  `start_wake_turn` write-aheads steers before spawn (`turn.rs:2459-2478`).
- **Port shape:** Option A sidecar cycle; Rust callbacks `commitStaged`
  (chat lock + save + `note_steers_durable` — today inline in
  `start_wake_turn`, `turn.rs:2466-2471`), `restoreAutomatic` (wake registry
  `automatic_deferred`, `jobs.rs:276-290`), and dispatched-gating of
  extraction/kick at settlement. Sidecar continue-loop for resume (§1.6).
- **Effort:** L (this is S2). **Risk:** highest — event ordering, staged
  durability, resume semantics. Mitigated by direct test translation (§5).

### 3.2 Compaction summarizer (D14)

- **TS:** `canStart` consent (§2.1); engine = chat's own spec with
  `background=true`, lifecycle `undefined` (`chat-handler.ts:357,948`);
  `runSubagent` with `bypassWorkerRequestAdmission: true`
  (`compaction.ts:84`, `pi-run.ts:85`); usage via pi-run's admitted filter,
  throw-on-unadmitted-error (`pi-run.ts:136,171`).
- **Rust now:** plain tool-less `PiSummarizer`
  (`compaction.rs:90-110,264-307`), usage read from final transcript
  (`compaction.rs:210-262`); `can_start` missing consent half
  (`compaction.rs:712-716`); subscription providers catalog-miss sidecar-side.
- **Port shape:** consent half in `build_compaction_deps` (S1, §2.3);
  subscription routing arrives free with S2 streams (summarizer run params
  gain `background: true` + subscription stream selection sidecar-side).
  No cycle instance, no staged input — D14's TS column overstates the cycle's
  role (see §6 suggested rewording).
- **Effort:** S on top of S1+S2. **Risk:** low.

### 3.3 Job dispatch + wake budget (D57) and consent revocation

- **TS:** pump holds on `!automaticFollowUpAllowed` = consent
  (`jobs.ts:271,599`); a 403 parks, 409 backs off, **any other status
  (incl. the prospective-oversized 400) defers/rejects the entry**
  (`jobs.ts:617-640`). The oversized refusal itself is subscription-scoped:
  `sideContextBlocked && isSubscriptionProvider && steers → 400` before any
  persist (`chat-handler.ts:605-608`); BYOK oversized instead goes through
  the local `validateContext` rejection (§1.2 step 7). On consent change,
  unconsumed handed steers are pulled back from live agents
  (`clearSteeringQueue`) and queues re-pump (`jobs.ts:656-671`).
- **Rust now:** prospective oversized refusal applies **uniformly** to all
  wake batches (`turn.rs:2426-2449`, self-noted at `:2429-2431`), returning
  `WakeStatus::Failed` → `defer_or_reject` (`jobs.rs:3956-3962`) — same pump
  outcome as TS's 400 path, wrong scope for BYOK. Consent is the blanket
  `false` (`jobs.rs:266-274`); no change-listener exists.
- **Port shape:** scope the pre-claim refusal to
  `is_subscription_provider(spec.provider)` (predicate exists,
  `jobs.rs:249-254`) — S1-sized; BYOK oversized then flows into
  `validate_context`'s local rejection (`turn.rs:1877-1903`), the TS shape.
  Revocation handling arrives with Option A controllers + a Rust
  `onSubscriptionChange` callback (un-hand + re-pump) in S2.
- **Effort:** S (scope) + M (listener, in S2). **Risk:** low–medium.

### 3.4 Extraction admission (D31/D88) — engine leg only; usage rides §3.1

- **TS:** three-leg admission (`extraction.ts:927-993`): (1) config,
  (2) key presence — for subscription providers `providerKeyPresent` ≡
  `subscriptionConnected` (`keys.ts:204`), checked **before** engine
  construction; (3) engine/catalog resolution → typed
  `ExtractionStageUnavailableError(role, provider)` (`extraction.ts:953-966`,
  class at `:724-739`). Subscription catalogs are hydrated first via
  `prepareStages` → `refreshConnectionCatalog` (`chat-handler.ts:139-149`).
  The manual route maps the typed error to
  `503 {error, code:"model_unavailable"}` (`app/api/graph/coverage/extract/route.ts:67-69`);
  admission failures are also recorded as the chat's sanitized `lastError`
  (envelope refusals excluded, `extraction.ts:1422-1430`).
- **Rust now:** config+key legs only (`crates/lh-server/src/extraction.rs:778-810`);
  engine leg deferred to first stage call (`extraction.rs:812-846`) →
  error-classifier → stored batch failure. `AdmissionError` has no
  unavailable variant (`extraction.rs:143-156`). Worse, for subscription
  providers the **key leg itself refuses** (`provider_key_present` false,
  `jobs.rs:454-456`) with a `provider_key_missing` envelope — TS would say
  `model_unavailable` for a connected-but-catalog-missing model (pinned:
  `tests/extraction-triggers-and-routes.test.ts:111`). The `prepare_stages`
  seam exists and is awaited under a queued row (`extraction.rs:70-72,2059-2080`)
  but production wiring is `None` (`app.rs:85,116`).
- **Port shape:** registry-backed key leg (connected ⇒ present, S1/S3);
  typed `AdmissionError::ModelUnavailable{role, provider, error}` thrown
  from admission after per-stage resolution attempts for **both** stages in
  `[extractor, auditor]` order (`extraction.ts:954-966`); route mapping to
  503/`model_unavailable`; production `prepare_stages` wired to connection
  refresh. Needs no cycle and no lease — catalog/scope checks only.
- **Effort:** S–M once the registry exists (S3). **Risk:** low.

### 3.5 Plugin inference (D70), plugin agents/workers, side chats

- **TS:** `purpose` (`user`|`background`) is validated exactly, then passed
  to `engineForSpec(spec, background, lifecycle)` (`plugin-inference.ts:119-125,158`).
  Per-call admitted flag: BYOK starts admitted; subscription only on
  `beforeDispatch`; finalize marks unadmitted otherwise (`:137-145`) —
  **no background→user retry** (`:74-77` comment is normative). Usage rows
  append only when admitted and non-aborted (`:108,210`). Managed plugin
  agents/workers gate usage identically (`plugin-agents.ts:221`,
  `plugin-workers.ts:212`). Side-chat usage requires admitted **and**
  `engine.sideUsageAdmitted?.() !== false` (`side-chat.ts:213`), with a
  catalog refresh for subscription specs (`side-chat.ts:270`).
- **Rust now:** model/purpose validated exactly (`plugin_host.rs:756-775`),
  purpose then unused for consent; catalog+key resolved via
  `resolve_plugin_model` (`plugin_host.rs:810-861`) — subscription providers
  die at the key leg; usage appended for any non-aborted terminal
  (`plugin_host.rs:1058-1068`). Side chat reads usage from the final message
  with no admission concept (`side_chat.rs:357-402,1340-1343`).
- **Port shape:** `background` wire field (S1) + sidecar admitted annotation
  (DD-2) consumed at the existing append sites; registry-backed key/catalog
  legs (S3). Plugin agents/workers already compute an `admitted` bool
  (`plugin_agents.rs:1490-1493`, `plugin_host.rs:2630-2642`) — fold the
  annotation in there.
- **Effort:** M (rides S2 annotation). **Risk:** medium-low.

### 3.6 Catalog gate / DTO / refresh (D74) and Claude Code adjacency

- **TS:** `connectionModel` routes `chatgpt`/native to bridge catalogs,
  Claude Code to availability-gated aliases, else pi-ai
  (`model-catalog.ts:36-39`); provider set = pi providers + `chatgpt` +
  native logicals (`:40`). Settings-write validation uses that gate, with a
  same-slot unchanged-pin passthrough (`:263-316`). DTO appends
  bridge models (`:230`); provider rows report `keyPresent = connected`
  (`:159-161`); context-limit index includes bridge models (`:205-216`).
  `GET /api/models` refreshes connection catalogs first
  (`app/api/models/route.ts` GET); `POST` is **only** the pi.dev shard
  import (`remote-model-catalog.ts:221-259`) — a pre-existing separate gap,
  not subscription work.
- **Rust now:** provider rows for `chatgpt`/native always
  `keyPresent: false` (`app.rs:3407-3415` via `jobs.rs:454-456`); models
  filtered to keyed builtin rows (`app.rs:3433-3440`); refresh re-lists the
  static catalog → `unchanged`/`no-providers` (`app.rs:3517-3536`);
  compaction window lookup reads the price catalog only
  (`compaction.rs:688-689`), so subscription windows are absent.
- **Port shape:** registry catalogs merged into DTO models + context limits;
  gate resolver consults registry for the three logical ids; GET refreshes
  connections via sidecar RPC. Claude Code stays as-is (enable-switch
  approximation, `jobs.rs:443-452`) — it is not a cycle provider, and its
  worker-continuation handoff is a separately documented sidecar omission
  (`admission.mjs:4-21`), not part of this family.
- **Effort:** M. **Risk:** low–medium (DTO byte parity).

### 3.7 Subscription routes + owners (D77)

- **TS:** enabled iff `webSubscriptionsEnabled()` = non-desktop env +
  configured runtime request (`subscription-runtime.ts:15-17`). Desktop:
  Electron main owns credentials; the server child reaches it over
  `process.send` IPC (`chatgpt-bridge.ts:50-58`,
  `subscription-bridge.ts:54-64`; 45 s timeouts). Web: the server process
  itself hosts the owner (`web-subscriptions.ts:96-121`) and publishes
  packets the bridges `accept()` — note the comment at `web-subscriptions.ts:1-3`:
  *"a broken desktop IPC channel cannot fall back to these files."* HTTP:
  same-origin + `x-learnharness-subscriptions: 1` + fetch-site law
  (`web-subscription-http.ts:10-16`), 16 KiB bounded POST, per-provider op
  allowlists (`:43-45`), one-use origin-bound browser actions → 303
  (`:52-61`, `web-subscriptions.ts:73-92`).
- **Rust now:** both routes always return the desktop-owned 404 shapes with
  TS headers (`crates/lh-http/src/routes/subscriptions.rs:26-82`,
  delegated default noted `:10-17`).
- **Port shape:** there is no Electron main in Rust. Under Option A the
  sidecar owner collapses the desktop/web distinction: leases never leave
  the sidecar, GPUI/lh-http control ops are forwarded over the existing
  NDJSON RPC, and `lh-http` gains the authorized enabled branch (the
  origin helper already exists, `crates/lh-http/src/guard.rs:163-196`).
  Desktop-mode 404 is retained only for an owner-disabled config (test
  seam). Browser-action redirects matter only for headless `lh-server-bin`
  web mode; GPUI sign-in opens the OS browser via the app layer (later UI
  batch, OD-3).
- **Effort:** L, dominated by the owners: ChatGPT OAuth loopback+PKCE+JWKS+
  refresh rotation+revocation is `electron/chatgpt.cjs` (570 lines, stdlib +
  `jose` only — portable verbatim); native login rides pi-ai SDK providers
  with an ESM-condition import trick (`electron/subscriptions.cjs:23-38`)
  that the ESM sidecar may simplify but must spike-verify. **Risk:** medium
  (auth correctness), mitigated by the owners' existing injectable
  store/transport design (`chatgpt.cjs:102`, `subscriptions.cjs:49`).

### 3.8 Settings keys — none

No `settings.json` keys are involved (§2.1). Subscription-adjacent settings
surface is only the model slots/pins themselves, which already round-trip.
Credential-file provenance stays in `chatgpt-credentials.json` /
`github-copilot-credentials.json` / `xai-credentials.json` beside
`LH_AUTH_FILE`, mode 0600 (TS web owner: `web-subscriptions.ts:100`;
ChatGPT store: `chatgpt.cjs:58-93`).

## 4. Sequencing — batches, dependencies, parity tests

### S1 — types + seams, no BYOK behavior change (M)

- `lh-pi-protocol`: `background: bool` (default false) + subscription
  descriptor on `AgentRunParams`/`ModelSpec` (additive, serde-defaulted);
  wire-annotation field name reserved (DD-2). Pure types in `lh-core`:
  `AdmissionScope`, `NoDispatchKind`, connection status/snapshot shapes
  mirroring `contracts/subscriptions.ts:29-56` and `contracts/chatgpt.ts`.
- `lh-server`: provider-parameterized `connection_background_allowed`
  (registry-backed but owner-disabled ⇒ current narrowings preserved:
  subscription → false/false); compaction `can_start` gains the consent
  half (§3.2, still false for subscription until S3 flips the registry);
  D57 scope narrowing (§3.3) with its BYOK local-rejection test.
- Sidecar: annotation strip point only (no-op while absent).
- **Tests:** protocol round-trip (existing suite `lib.rs:500-543` pattern);
  BYOK regression full non-app suite; D57 wake tests (oversized BYOK batch
  now reaches local rejection instead of pre-claim `Failed`).

### S2 — dispatch core (L; split S2a ChatGPT, S2b native, S2c consumers)

- Sidecar (Option A): bridges (status/catalog/scope/controllers/listeners),
  streams with fetch gate, `SubscriptionRequestCycle` port, worker-pool
  unadmitted marking unified into the cycle `WeakSet`, owner **read paths**
  (snapshot/models/lease/status from existing credential files; login
  controls land in S3 but lease must work against pre-existing files).
  Host callbacks: `commitStaged`, `restoreAutomatic`, change notifications.
  Resume loop: sidecar continue-loop driven by cycle finish (§1.5).
- Rust consumers (S2c): annotation-gated usage at turn collector
  (`turn.rs:2205-2227`), jobs money channel, extraction stage capture,
  compaction extractor, plugin inference/agents/workers, side chat
  (§3.5); dispatched-gating of extraction trigger + settle kick (§3.1);
  consent-change re-pump/un-hand (§3.3).
- **Tests (translated, all offline with fake owner/transport per AGENTS
  rule 7):**
  - `tests/chatgpt-request-cycle.test.ts` (15 tests: denial→resumeForeground,
    staged commit-once, no-replay, local rejection, side-admission timing,
    cause reconstruction `:126-227`) → sidecar `node --test` +
    `lh-server` callback tests.
  - `tests/subscription-background.test.ts` (consent-off queue retention,
    probe handoff recovery) → `lh-server` wake-pump tests.
  - `tests/chatgpt-stream.test.ts` (16) + `tests/subscription-stream.test.ts`
    (10) → sidecar stream tests with scripted fetch (payload/history laws
    `chatgpt-stream.ts:26-81` included).
  - `tests/worker-request-admission.test.ts` +
    `worker-admission-integration.test.ts` — pool already ported; re-run to
    pin the marking unification.
  - BYOK regression: full suite must stay green with cycle absent.

### S3 — owners' control plane + catalog + routes (L)

- Login/cancel/consent/select/disconnect/logout/retry/respond/open for both
  owners in the sidecar (ChatGPT OAuth verbatim port; native via pi-ai SDK
  login), credential-file writes 0600 atomic.
- Catalog: DTO/gate/context-limit merge (§3.6); `refreshConnectionCatalog`
  on GET /api/models + turn/compaction/extraction prepare paths; pi.dev
  shard import **out of scope** (pre-existing D74 residual).
- Extraction engine leg + typed `model_unavailable` (§3.4); production
  `prepare_stages` wiring.
- `lh-http` subscriptions enabled branch + browser action (§3.7);
  registry flips from disabled to live (compaction consent and wake consent
  become real).
- **Tests:** `tests/extraction-triggers-and-routes.test.ts:82,111` →
  `lh-server` extraction + `lh-http` route tests (503 body byte-parity);
  `tests/model-catalog.test.ts` subscription cases → `app.rs` catalog tests;
  `tests/web-subscriptions.test.ts` (5: lease privacy, consent abort,
  HTTP authorization, browser-action one-use, launch replacement) →
  `lh-http` route tests + sidecar owner tests; `tests/chatgpt-auth.test.ts` /
  `subscription-auth.test.ts` (17) → sidecar owner tests with injected
  store/transport; `tests/plugin-inference.test.ts` (26) gains
  consent/admitted cases → `plugin_host.rs` tests.

Dependency order: S1 → S2a/S2b (parallelizable, disjoint sidecar modules)
→ S2c → S3. S3's extraction leg and catalog merge depend only on S1's
registry shapes, so they may be pulled ahead of S2b if scheduling demands,
but the registry flip must wait for S2 leases (admitting a model whose
streams cannot dispatch would be worse than today's honest refusal).

## 5. Delegated defaults (taken under PORT-PLAN delegation) and owner decisions

### Delegated defaults

- **DD-1 (topology):** Option A — cycle+bridges+owners sidecar-resident,
  Rust callbacks for durable/wake effects. Rationale: §1.4–1.5 (no sync-seam
  forcing; process-local invariants preserved verbatim). Needs a D10-style
  rule-6 exception line (deviation approval itself is the owner's, §6).
- **DD-2 (usage provenance):** transient wire annotation on `message_end`
  notifications (e.g. `lhUsageAdmitted`), stamped sidecar-side, **stripped
  at Rust ingestion, never persisted** — the `lhQuestions` strip pattern.
  Replaces `WeakSet` identity (§1.3); absent annotation ⇒ admitted (BYOK).
- **DD-3 (credential files):** sidecar reads/writes the sibling
  `*-credentials.json` files (TS web-owner precedent,
  `web-subscriptions.ts:100`); Rust store keeps only the fs denylist.
  Lease material never crosses to Rust.
- **DD-4 (desktop/web collapse):** owner always present in sidecar ⇒ the
  `lh-http` enabled branch is the normal path, guarded by the existing
  `GuardConfig` + TS `authorized()` same-origin/header law; desktop-owned
  404 retained only for owner-disabled test configs. Rationale: no Electron
  main exists to be "desktop-owned" (§3.7).
- **DD-5 (compaction failure surface):** unchanged — consent-off ⇒ silent
  skip via `canStart`; mid-summary denial ⇒ logged failure, record
  untouched, next gate retries (`compaction.ts:292-296`). No new user
  surface, no timeout added.
- **DD-6 (extraction admission):** new typed variant maps to TS's exact
  503 `{error, code:"model_unavailable"}` and participates in the stored
  `lastError` law like TS (recorded; envelope refusals excluded).
- **DD-7 (scope guard):** cycle created only for `chatgpt` + the two native
  logical ids; Claude Code and faux untouched (§3.6).
- **DD-8 (test seam):** cycle parity tests drive fake owners/transports
  (the `chatgpt.cjs:102` injection design) — never the network (AGENTS
  rule 7).

### Owner decisions (not delegated; do not resolve here)

- **OD-1 (rule-6 exception):** expanding the D10 sidecar-logic exception to
  the cycle+owners. This is a deviation approval, inherently the owner's.
- **OD-2 (credential custody):** sidecar file ownership (DD-3) vs
  `spec/07-architecture.md:139`'s "Rust owns credential files + sends leases"
  recommendation. DD-3 follows the TS web-owner precedent; choosing Rust
  custody instead is an architecture change the owner must ratify.
- **OD-3 (sign-in UX):** GPUI Providers surfaces for login/consent and OS
  browser opening (`lh-app` batch); the headless browser-action branch is
  only needed for `lh-server-bin` web mode.
- **OD-4 (OAuth fidelity):** ChatGPT owner ported **verbatim** (endpoints,
  scopes `chatgpt.cjs:10-15`, dynamic-client behavior). Any change to
  scopes/registration is an owner decision, not an implementation detail.

**Pedagogy/prompt flag:** none. The cycle touches admission, durability
timing, and usage accounting only — no prompt text, summarizer prompt
(`compaction.ts:56-57`), tool contracts, or teaching behavior changes. If
implementation discovers a prompt-adjacent seam (e.g. error strings shown to
the model via steers), it must stop and escalate per AGENTS rule 2.

## 6. Suggested deviation-line updates (for central application; not applied here)

- **G1** (`parity-deviations.md:12`): on S2c landing, discharge the
  `usageWasAdmitted` remainder (annotation consumers in place). Until then,
  keep — but narrow the reason text: object identity cannot cross the seam;
  the port uses a transient stripped wire annotation (DD-2).
- **D14** (`:39`): **reword now.** TS compaction does not run through a
  `SubscriptionRequestCycle`: lifecycle is `undefined` at both engine builds
  (`chat-handler.ts:357,948`). Accurate delta: "`canStart` lacks the
  `connectionBackgroundAllowed` half; subscription engines have no sidecar
  stream (catalog-miss), so summaries currently fail logged-and-untouched."
  Discharge on S1(consent)+S2(streams).
- **D31** (`:56`) / **D88** (`:114`): merge-shaped. Reword D31 to note the
  key leg also mis-refuses subscription providers today
  (`provider_key_missing` where TS says `model_unavailable` when connected).
  Discharge both on S3 (§3.4); keep D88's route-shape sentence as the
  acceptance test.
- **D57** (`:82`): discharge the scope half on S1 (gate on
  `is_subscription_provider`); the staged-automatic half folds into the
  S2/G1 discharge.
- **D70** (`:95`): narrow on S2c (purpose→background wire field; admitted
  usage gating); discharge fully on S3 (registry-backed catalog).
- **D74** (`:90`): **split.** Subscription-bridge items (gate admits
  chatgpt/native models; refresh imports connection catalogs) discharge on
  S3. Residuals that are *not* subscription work — pi.dev shard import,
  custom-provider etag, env-presence snapshot — should become their own line
  so D74 doesn't linger misleadingly.
- **D77** (`:103`): discharge the enabled-branch on S3; the desktop-owned
  404 shapes remain the correct answer for owner-disabled configs and their
  tests stay.

## 7. Blockers and risks

1. **Native SDK login import trick** (`subscriptions.cjs:23-38`
   `registerHooks` ESM-conditions hack) inside the ESM sidecar — needs a
   Codespace spike before S3 estimates firm up. No local build attempted
   this wave (RAM/disk constraint).
2. **`jose` dependency** for ChatGPT JWKS verification (`chatgpt.cjs:237`)
   is absent from `sidecar/pi-host/package.json` (only pi-agent-core/pi-ai).
   Adding it is an S3 task; offline mirror must be vendored for Codespace.
3. **Resume-loop protocol**: sidecar `agentRun` currently does one
   prompt/continue + `waitForIdle` (`main.mjs:296-306`). The cycle's
   `resumeForeground` loop must be added sidecar-side (Option A keeps this
   local); retained-messages replacement (`ui-stream.ts:287`) must be proven
   against Pi's `agent.state.messages` mutability.
4. **Event-hold vs Rust TurnLog**: under Option A holds stay sidecar-local;
   verify held events never reach Rust subscribers or the log before release
   (replay-law test from `chatgpt-request-cycle.test.ts:119-120`).
5. **GPUI control surface** (OD-3) gates end-to-end sign-in testing on
   desktop; headless sidecar tests cover the owner meanwhile.
6. **Claude Code adjacency** is deliberately out: if the owner later wants
   the continuation handoff (`admission.mjs:4-21` omission), that's a
   separate spike, not a rider on this family.

## Appendix — evidence index (primary citations)

- Cycle: `subscription-request-cycle.ts:5-12,69-151`;
  wiring `chat-handler.ts:321-359,407,605-624,678-712,904,942-955,986`;
  runner `pi/ui-stream.ts:273-292`; collector `teacher-agent.ts:407-441`.
- Streams/bridges: `chatgpt-stream.ts:85-157`, `subscription-stream.ts:27-91`,
  `chatgpt-bridge.ts:84-148`, `subscription-bridge.ts:96-139`,
  `subscription-connections.ts:5-23`, engine choice `models.ts:218-282`.
- Consent: `chat-handler.ts:100-104`, `keys.ts:199-207`.
- Compaction: `compaction.ts:62-96,185-361`.
- Extraction: `extraction.ts:724-775,927-993,1381-1437`,
  `app/api/graph/coverage/extract/route.ts:60-72`.
- Plugins/side: `plugin-inference.ts:95-226`, `side-chat.ts:213,270`.
- Catalog/routes: `model-catalog.ts:29-40,152-250,263-316`,
  `web-subscription-http.ts:9-61`, `web-subscriptions.ts:39-127`,
  `subscription-runtime.ts:1-30`, `remote-model-catalog.ts:221-259`.
- Owners: `electron/chatgpt.cjs` (570 lines; key seams `:139,187-216,368-428,430-498`),
  `electron/subscriptions.cjs:49-251`.
- Rust seams: `compaction.rs:90-110,264-307,712-716`,
  `jobs.rs:243-290,439-471`, `extraction.rs:143-156,778-846,2059-2080`,
  `turn.rs:1871-1903,2192-2227,2426-2478`, `plugin_host.rs:756-861,1058-1068`,
  `app.rs:85,3377-3536`, `subscriptions.rs:1-82` (lh-http),
  `main.mjs:159-178,207-210,279-306,322-351`, `admission.mjs:1-29`,
  `lh-pi-protocol/src/lib.rs:89-248`.
