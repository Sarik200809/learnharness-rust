# 04. Knowledge graph and imports (draft)

Status: draft for owner review. Not final. Reviewed 06 Dec 2026 by Tinsel Alpha Free — corrections applied in place, see Review log at the end.
Source: `learnharness/` (read only). Line numbers are from the working tree as read on 06 Dec 2026. The reference folder is not a git checkout, so I could not pin a commit. Items marked *(verify)* were not checked in code or in a live run. Crate names and versions were not checked against crates.io in this pass.

---

## 1. Scope

**In this section**

- The extraction pipeline: coverage ledger, automatic trigger, batching, extractor, identity auditor, merger, simplification, the serialized audit lock, the single-flight rules, manual extraction, status, and failure reporting.
- The graph store (JSONL ledgers, JSON side files, format stamp) and the read model (`getGraph`, `deriveView`, `graphSnapshot`, birth-session clusters, chains, session index).
- Deletion of sessions, sources, folders, and single nodes or arguments.
- Source organization (folders and placements).
- The import route, the client queue, PDF conversion limits, and per-file outcomes.
- The agent graph tools and their gates.
- Layout data: the positions ledger, the settle step, render-settings data, and device-local camera state.
- The read-only `skills/learnharness/` reader.

**Left to other sections**

- Canvas drawing and interaction: 06.
- Pi internals and the agent loop: 02 and 07. This section only states what the Pi seam must do for extraction.
- Chat/session file format, settings file format in general: 01.
- Turn lifecycle, the full HTTP inventory outside graph routes: 03.
- The plan DAG layout (`components/plan-layout.ts`, which uses `dagre-d3-es`): 06 and 07.
- Agent PDF tools (`pdf_extract`, `pdf_search`) beyond the import contract: 02.

---

## 2. Current behavior inventory

### 2.1 Coverage: what counts as "covered"

| Rule | Behavior | Source |
|---|---|---|
| Unit | Only assistant teacher prose counts. `userFacingTextOf` (`native-messages.ts:169-180`): string content yields `[content]` when `trim()` is non-empty; array content iterates blocks in order — a `text` block's `text`, or a `send_to_user` toolCall's `arguments.message` (string with non-empty `trim()`, `sendToUserText` :157-164). Whitespace-only blocks are dropped at selection. `messageViewLines` returns lines only for `role === "assistant"` (`coverage.ts:38-49`). | `src/core/coverage.ts:38-49`, `src/core/native-messages.ts:150-197` |
| Invisible | Learner messages, user messages, thinking, quiz blocks, other tool calls and results, and markers produce no lines. They never open or join a batch. `coverageOf` skips every `tokens === 0` slot even if its fingerprint is in the ledger (`coverage.ts:134`). | `coverage.ts:44, 115-150`, tests `coverage.test.ts` |
| Failed output calls | A `send_to_user` call is dropped if its tool result is `isError`, or if its assistant message has `stopReason` `error` or `aborted`. Only `toolCall` blocks are dropped. A `text` block in such a message still counts. | `native-messages.ts:185-197` |
| Line format | `TEACHER [<messageId>] <text.trim()>` (JS `String.trim`). The message id is part of the hashed input, so the same prose in two messages is two slots. | `coverage.ts:46, 77-81` |
| Fingerprint | Lowercase hex `sha256` of the UTF-8 bytes of the exact ECMA `JSON.stringify([role, viewLines])` string — no spaces, e.g. `["assistant",["TEACHER [m1] hi"]]` (`coverage.ts:77-81`, hash `update` with no encoding = UTF-8). A missing/`undefined` role serializes as `null` (only matters for invisible slots, which are never ledgered). JS escapes only `"`, `\`, and control chars (`\b \f \n \r \t`, else `\u00XX`); non-ASCII is emitted raw. The Rust port must reproduce this byte stream exactly — do not assume a JSON serializer matches without golden tests (R1). | `coverage.ts:77-81` |
| Tokens | `ceil(joinedLines.join("\n").length / 4)` — UTF-16 code units of the joined *view lines*, so the `TEACHER [id] ` prefixes and join newlines count. Empty lines → `0`. | `coverage.ts:68-70` |
| Ledger | `coverage.jsonl`, one row per covered message: `{chatId, fp, tokens, foldedAt}`. Append-only. | `src/store/graph.ts` (`appendCoverage`), `src/core/contracts/graph.ts:148-156` |
| Uncovered | Derived on read: fingerprint every message now (`coverageSlots` computes fp+tokens for *every* message, `coverage.ts:92-99`), diff against the ledger rows for that chat. Counts: `coveredCount = visible(tokens>0) − uncovered.length` (`:141-149`). No second store. | `coverage.ts:115-150` |
| Batching | Greedy, oldest first, consecutive. Flush before a slot only when the run is non-empty and `currentTokens + slot.tokens > budget` (strictly greater — an exact fit stays). A message is never split. A message over budget becomes its own run. Budget `<= 0` or no uncovered → no runs. | `coverage.ts:159-177` |
| `batchTag` | Exported, used only by tests. Its doc describes an observation prefix that no longer exists. Candidate for deletion. | `coverage.ts:188-192` |
| `teacherProseBlocks`, `transcriptView` | Used only by tests. | `extraction.ts:124`, `coverage.ts:57` |

### 2.2 Automatic trigger

- Runs after each turn is persisted. Conditions (all must hold): `(!requestCycle || requestCycle.dispatched)`, `record.kind !== "practice"`, and `extractionEnabled(effective.graph)` (which is just `graph.enabled`, `settings-resolution.ts:276-278`). *(`src/server/chat-handler.ts:903-909`)*
- `triggerExtraction` returns at once when `NODE_ENV === "test"`; otherwise it re-reads the chat, recomputes coverage, and returns while `uncoveredTokens < chunkTokens` — i.e. it fires at `>=`. `chunkTokens` is the same setting as the batch budget (`effective.graph.extractionChunkTokens`). *(`src/server/turn-service.ts:109-135`)*
- It calls `runExtraction` fire-and-forget (`turn-service.ts:121`). `runExtraction` over `startExtraction`: `already_running` / `nothing_uncovered` / `cancelled` return `{nodes:0, chains:0}` silently; `not_found` throws `Chat not found: <id>` (`extraction.ts:1440-1449`). In the trigger's catch, `ModelsNotConfiguredError` and `ProviderKeyMissingError` are logged as "skipped" (info) and leave coverage untouched; *every other* error — including `ExtractionStageUnavailableError` — is `console.error`. The next trigger or manual run retries.
- Extraction model requests also pass the shared worker-request admission gate (default 8 concurrent request *streams*, FIFO, permit released at stream end): extractor/auditor/notes calls share it with other background workers (`docs/architecture.md` "Shared worker-request admission"; `src/agent/worker-request-admission.ts`, wired in `src/server/stores.ts:43`). The job phase stays `extracting`/`auditing` while queued for a permit — there is no extra phase for it.

### 2.3 Settings (graph section)

| Key | Type and rule | Default | Source |
|---|---|---|---|
| `graph.enabled` | boolean. Master switch for automatic extraction and graph tools. | `true` | `src/core/settings.ts:609`, `settings-body.ts` |
| `graph.rendering` | boolean. Display only: canvas vs chains view. Never gates data. | `true` | `settings.ts:609`, `settings-resolution.ts:285-287` (`renderingEnabled`) |
| `graph.extractionChunkTokens` | number. Floored and integer. Used as the trigger threshold and the batch budget. No ceiling. | `4096` | `settings.ts:498-512` (doc), `settings.ts:609` |
| Floor | `EXTRACTION_CHUNK_TOKENS_FLOOR = 500` (`settings.ts:616`). Disk sanitizer (`sanitizeGraph`, `settings.ts:900-903`): a finite number `> 0` stores `max(500, floor(v))`; `<= 0`, non-finite, or non-number values are *dropped* (resolution then defaults to 4096 — they are not clamped to 500). PUT via `PUT /api/settings/graph`: `parseGraphSettingsBody` floors first, then rejects `< 500` — 400 `{"error":"extractionChunkTokens must be at least 500 (smaller batches waste the per-run graph overhead)"}`; non-number/non-finite → 400 `"extractionChunkTokens must be a number"` (`settings-body.ts:389-403`, mapped to 400 in `app/api/settings/[section]/route.ts`). `499.9` floors to 499 → rejected; `500.9` stores 500. | `500` | `settings.ts:613-616`, `settings.ts:889-904`, `settings-body.ts:389-403` |
| `agent.graphTools.enabled` | boolean. Absent means on. | on | `settings-body.ts:214-220`, `settings-resolution.ts:296-301` |
| Stale keys | Old embedding and rung keys are never read. A PUT of the graph section replaces the whole section. | | `settings-resolution.ts:240-257`, `settings-body.ts:377-381` |

### 2.4 Manual extraction: `POST /api/graph/coverage/extract`

Request body: `{"chatId": string}`, non-empty.

| Case | Status | Body | Source |
|---|---|---|---|
| Invalid JSON | 400 | `{"error":"Invalid JSON body"}` | `app/api/graph/coverage/extract/route.ts:23-28` |
| Not an object, or `chatId` missing or empty | 400 | `{"error":"Body must be {chatId: string}"}` | same, `:29-35` |
| Unknown chat | 404 | `{"error":"Unknown chat"}` | same, `:36-39` |
| Practice session | 400 | `{"error":"Practice sessions do not extract into the knowledge graph."}` | same, `:40-42` |
| Already running (single-flight) | 409 | `{"error":"An extraction run is already in flight for this session"}` | same, `:45-47` |
| Not found at admission | 404 | `{"error":"Unknown chat"}` | same, `:48-50` |
| Nothing uncovered, or cancelled while preparing | 200 | `{"started":false}` | same, `:51-53` |
| Admitted | 202 | `{"started":true}` | same, `:54-59`. The run continues after the response. |
| Model slot not configured | 503 | the `ModelsNotConfiguredError` envelope | same, `:61-63` |
| Provider key missing | 503 | the `ProviderKeyMissingError` envelope | same, `:64-66` |
| Stage engine unavailable | 503 | `{"error": <message>, "code":"model_unavailable"}` | same, `:67-69` |
| Any other error at admission | 503 | `{"error": formatExtractionError(err)}` | same, `:70-71` |

- The manual route does not check `graph.enabled`. The arch doc says this and the code agrees.

### 2.5 Admission and single-flight (`startExtraction`)

Source: `src/agent/subagents/extraction.ts:1368-1433`.

1. If `inFlight` has the chat id, return `already_running`. `inFlight` is a process-wide `Set` on `globalThis`. *(extraction.ts:1369; registry at 664-683)*
2. Add the chat id to `inFlight`.
3. Load the chat. Missing gives `not_found`.
4. Clear the previous extraction error for this chat. *(`clearExtractionError`, line ~1376)*
5. Compute coverage. No uncovered slots gives `nothing_uncovered`.
6. If the deps have `prepareStages` (subscription catalog hydration), set a `queued` row for the chat and await it. The row can be aborted. An abort returns `cancelled`. After the await, reload the chat and recompute coverage.
7. `refuseIfStagesUnready()` (`extraction.ts:927-993`). Two branches with *different* orders:
   - With `stageProvider` (production): (a) configuration — a stage whose provider is unset (a direct test engine counts as its provider) goes into a Set of slot tiers (`ROLE_SLOT`: extractor and auditor are both `"cheap"`, `settings.ts:329-339`); non-empty Set throws `ModelsNotConfiguredError` — envelope `{error:"No model configured — set up your models first", code:"models_not_configured", missing:[...]}` (`settings.ts:111-125`). (b) Key presence per stage in [extractor, auditor] order; first refusal throws `ProviderKeyMissingError` — envelope `{error, code:"provider_key_missing", provider, slots:[tier]}`. (c) Engine resolution per stage (direct overrides skip): a throw or `undefined` gives `ExtractionStageUnavailableError(role, provider)`.
   - Without `stageProvider`: engines resolve first for both stages (a throw gives `ExtractionStageUnavailableError(role, undefined)`), then configuration, then key presence (`extraction.ts:969-992`).
8. Batch the uncovered slots with the chunk budget. Zero batches gives `nothing_uncovered`.
9. Hand off: multi-batch runs use job key `chatId#1` for the first row. Return `{status:"started", done}`. The `inFlight` claim now lives until the whole multi-batch run ends.

If any step before handoff exits, the `finally` removes the claim and the chat's registry rows.

### 2.6 Batch execution (`executeChatBatches`)

Source: `extraction.ts:1269-1366`.

- Batches of one source run strictly in order (`for` loop with `await`). Parallelism exists only across sources.
- Per batch, `runJob` does this in order:
  1. Build the view: `# <title>` (if any), then `TEACHER [id] text` lines, joined by blank lines.
  2. Build `batchIds`: ids of batch messages that have at least one view line. These are the only legal session anchors.
  3. Phase `extracting`. Run `extract` (digest and extractor).
  4. Enter `withAuditLock` (see 2.8).
  5. Phase `auditing`. Run `audit`.
  6. Phase `merging`. If the chat record is gone, throw `AbortError` "chat deleted mid-run". Otherwise run `mergeFindings` with coverage rows for each slot with `tokens > 0` (all rows share one `foldedAt` minted at merge time, `extraction.ts:1316-1322`). Then `settleGraphLayout`, still inside the lock. Asymmetry: if settle throws *after* the merge checkpointed coverage, the chat batch is still counted failed (its coverage rows exist, so it will not re-run) — while the notes door captures `mergedStats` before settle (see 2.11).
- A job that fails for a non-abort reason is isolated. The loop goes on. Earlier merges and their coverage stay. The failed batch stays uncovered.
- An `AbortError` stops the loop. No later batch starts.
- After the loop: if some batches failed and some succeeded, the stored error is `Partial extraction: <failed> of <total> batches failed. <reason>`. If all failed, it is the reason alone.
- `finally`: release `inFlight`, clear the chat's registry rows, emit `activity-changed`.
- Usage: `persistRunUsage` writes one `ExtractionRunUsage` per job to the chat record (`chatStore.appendExtractionUsage`) — on success with `stats`, on failure with `stats` absent. Entry: `{startedAt, at: ISO, durationMs, stats?, stages:{extractor, auditor}}`, a stage with no steps defaulting to `{model:"unknown", steps:[]}` (`extraction.ts:1185-1208`). A chat deleted mid-run skips the write (`extraction.ts:1195`). The aggregate `done` promise resolves with summed stats even when some batches failed (partial failures surface only via the stored error, 2.12).

### 2.7 Extractor

Source: `extraction.ts` lines 147-240 (schemas), 374-461 (prompts), 473-493 (digest), 495-530 (runner), 1093-1130 (stage).

**Wire schema (session door):** `submit_findings` with required top-level fields `propositions` and `chains`.

- `propositions[]`: `id` (local, e.g. `p1`), `name`, `statement`, `aliases?` (filled to `[]`), `messageId` (required).
- `chains[]`: `premises` (min 1, local or existing ids), `conclusion`.

**Wire schema (notes door):** same shape, no `messageId`. A stray `messageId` is stripped at the fill seam (`extraction.ts:295-310`).

**Prompt (exact template, `extraction.ts:433-461`):** `` `${preamble}\n\n${goal}\n${entailment}\n\n${knowledge}\n\n${selection} ${standalone}\n\n${continuation}\n\n${submission}` `` — note `standalone` is appended to the *selection* text with a single space, and `goal`→`entailment` joins with one `\n`. Session then appends `\n\n` + "For each new proposition, copy the message ID of the passage that most directly states or explains it into messageId." Prompt bytes are pinned by tests; port the strings verbatim.

**User prompt:** the digest (if any) + `"\n\n"` + the view; bare view when the digest is empty (`extraction.ts:1109`, notes `:1496`).

**Digest (`sourceDigest`, `extraction.ts:473-489`):** lists nodes and chains whose provenance includes this source (any point). Empty string when the source has none. Otherwise, lines joined `\n`:
- Header: `THE GRAPH SO FAR — everything already extracted from this source (reference these ids verbatim):`
- Per node (graph order): `  <nodeId> | <name> | <statement with /\s+/g collapsed to single spaces, not trimmed>`
- If any chains: header `DERIVATIONS ALREADY RECORDED (build on these; do not re-derive them):`, then per chain (stored premise order): `  [<p1> + <p2> ⇒ <c>]  <name1> ∧ <name2> ⇒ <cname>` (unknown names fall back to the raw id; two spaces after `]`).

**Submit seam validation (error back to the model, no merge):**

| Law | Rule | Source |
|---|---|---|
| Anchor (checked first) | `messageId.trim()` must be non-empty, and the *untrimmed* `messageId` must be one of the current batch ids. An id from another batch or another chat is refused. Session validation order: anchors, then chain laws (`extraction.ts:517`). | `validateSessionAnchors`, `extraction.ts:340-350` |
| Chain endpoints | Each premise and conclusion must be a submitted local id or an existing graph node id. The first offending id in `[...premises, conclusion]` order is named in the error. | `validateFindingsChains`, `extraction.ts:315-330` |
| No self-premise | A conclusion may not be its own premise — checked *after* endpoint resolution, so an unknown id errors first. | same `:325-327` |
| Non-empty premises | Enforced by the schema (`minItems: 1`) and by the validator. | `extraction.ts:150-200` |
| Duplicate chains | Silently fine. They dedupe at merge. | `validateFindingsChains` comment, test "identical chains dedupe SILENTLY" |

- Weak-model heal: `healStringifiedArrays` parses only the `propositions`/`chains` keys when they arrive as one JSON string (`submit-agent.ts:32-44`) — a stringified `links` is *not* healed there. Then the standard `healEncodedArguments` composes after it (`submit-agent.ts`, submit tool `prepareArguments`). The auditor's extra tools are wrapped in `healToolRecord` instead.
- Stop: the loop ends on the first successful `submit_findings` (`submit-agent.ts`, `shouldStop`).
- **No turn cap.** `runExtractor` and `runAuditor` do not pass `maxTurns`. A test pins this: six rejected submits, then accept (`tests/extraction.test.ts:2192`). Only abort ends a stuck loop.
- Usage: each assistant step records `callUsage` (input, output, cacheRead, cacheWrite, cacheWrite1h, reasoning). Stored per stage on the run's registry row. *(`extraction.ts:901-911`)*
- Model string stamp: `provider:model`. *(`submit-agent.ts:~100-110`)*

### 2.8 Auditor (identity only)

Source: `extraction.ts:251-270` (schema), `:562-615` (prompt and runner), `:1132-1170` (stage), `src/agent/tools/graph.ts:118-209`, `src/core/proposition-candidates.ts`.

**Input:** the fixed prompt prefix `Review these proposed findings against the supplied existing records. matches points from finding ids to candidateIds; candidates contains those records:\n\n` + `JSON.stringify({propositions:[{id,name,statement,aliases}…], ...initialCandidates}, null, 2)` (`extraction.ts:1152-1165`). `initialCandidates` = `{matches:[{propositionId, candidateIds, nextCursor}], candidates:[…]}` computed in code for the deduped finding ids (first occurrence of a repeated id wins, `proposition-candidates.ts:135-138`). It never sees the source text, chains, `messageId`s, or the graph in bulk.

**Output:** `submit_review` with required `links: [{id, linkTo}]`. An absent link means create a new node. `links: []` means create all.

**Tools (no turn cap, see 2.7):**

| Tool | Input | Behavior |
|---|---|---|
| `find_candidates` | `propositions: [{id, hints?, cursor?}]`, min 1, `additionalProperties: false` | Ranked lexical lookup. Each id once per call. `cursor` and `hints` cannot be combined. Unknown id, repeated id, or unknown cursor is an error. |
| `list_sessions` | none | Birth sessions: name, kind, count, id. No timestamps. |
| `list_propositions` | `session` | Full statements of propositions born in a session. |

**Candidate scoring (`proposition-candidates.ts`):**

- Documents: one text per node (`${name} ${statement}`), plus one per distinct alias that differs from the statement (`${name} ${alias}`), in that order (`:76-83`). Duplicate aliases collapse (Set). A text's `length` is its filtered token count (repeats included).
- Tokens: NFKC, lowercase, `[\p{L}\p{N}]+`, minus the fixed English stop-word list (`:40-50` — the exact 50-word set in source; negation/domain words are kept).
- BM25 `k1 = 1.2`, `b = 0.75`: score per text = Σ over query terms of `idf · tf·2.2 / (tf + 1.2·(0.25 + 0.75·len/avgLen))` (`:111`), where `avgLen` = mean length over *all texts* (not nodes, `:96`), `idf = ln(1 + (N − df + 0.5)/(df + 0.5))` with `N` = node count and `df` = nodes containing the term in any text (union per node, `:84-95`).
- Query = union (Set) of terms from finding name+statement+aliases+hints joined with spaces. Not a phrase. Not an AND.
- Node score = best text score, strict `>` while scanning texts in order — on an exact tie the *earlier* text (canonical before aliases) keeps the slot, which decides `matchedAlias`. Hits require score `> 0`. Sort: score desc, then node id ascending (JS string `<` = UTF-16 code-unit order). `matchedAliases` includes an alias only if that alias's own filtered words intersect the query (`:117`).
- `CANDIDATE_PAGE_SIZE = 5` (`:35`). Batch candidates are deduped by node id in first-seen order; each carries `{id, name, statement, matchedAliases, sessions}` where `sessions` = distinct provenance chatIds in node order (`:154-157`).
- Continuation tokens: `randomUUID` per `(id, hints ?? [], offset)` JSON key, stable within one audit; the token→query map is per-audit (`tools/graph.ts:133-158`). A cursor used with a different finding id is rejected. The search index is built lazily once from the graph at the first lookup (inside the audit lock, via `prepareAuditorReview` initial candidates) and never refreshed mid-audit.

**Merger reaction to `linkTo`:** a link to an id that exists in the ledger appends a link line (see 2.9). An unknown id silently becomes a create.

### 2.9 Merger (`mergeFindings`)

Source: `src/core/graph.ts:149-297`. Pure apart from the ports.

**Setup (exact, `graph.ts:166-169`):** `existingIds` = Set of ids from a fresh `readNodes()` (raw lines). `linkOf` = `Map` built from `verdicts.links` — on duplicate link ids the **last** entry wins. One `now` ISO timestamp is minted for the whole merge; every node/chain line appended below carries that same `createdAt`.

**Propositions** (in findings order, `graph.ts:173-212`):

- Job-local map from submitted id to graph node id. A duplicate submitted id is skipped *entirely* (no append) — first resolution stands.
- Valid `linkTo` (present in `existingIds`): append a link line `{id: linkTo, name, statement, aliases: [...], createdAt: now, provenance: [{chatId, messageId: p.messageId ?? ""}]}`. Does not count in `stats.nodes`.
- Otherwise (no link, or unknown link id — silently a create): append a new node, id `n_` + 12 lowercase hex chars (6 random bytes), same fields. `stats.nodes++`, and the new id is added to `existingIds` immediately.
- Record `mapping[submittedId] = graphNodeId` either way.

**Chains** (`graph.ts:225-256`): first a pre-pass over a fresh `readChains()`: `idOfKey` = key → first line's `arg_` id (first wins); `assertedByChat` = keys with any provenance point whose `chatId` equals this source (messageId ignored). Then per submitted chain, in order:

- Resolve conclusion: `mapping.get(id)` else pass-through iff in `existingIds` else skip chain silently. Same resolution per premise.
- Premises: `[...new Set(resolvedPremises)]` (first-occurrence order preserved; `undefined` collapses to one entry then filters out), drop any equal to the resolved conclusion. **The appended line keeps this resolved order — premises are not sorted in storage.** Empty → skip (a chain is an argument; bare propositions ride the node ledger).
- Key: `[...premises].sort().join("+") + ">" + conclusion` (`graph.ts:92-94`; JS default sort = UTF-16 code-unit order — minted ids are ASCII, so byte order matches).
- Key in `assertedByChat` (including chains appended earlier in this same merge) → skip. Known key from another chat → reuse its `arg_` id and append a new line `{id, premises, conclusion, createdAt: now, provenance: [{chatId, messageId: ""}]}` — chain provenance is chat-level only, and reuse appends still count in `stats.chains++`. New key → mint `arg_` + 12 hex. After append: `idOfKey`/`assertedByChat` updated.

**Simplification (`simplifyChains`, `graph.ts:301-383`)** — runs over a *fresh* `readChains()` (including this merge's appends) on every merge (`graph.ts:271-276`):

1. Fewer than 2 lines → returned unchanged.
2. Group lines by key (Map insertion order = first key appearance; lines keep ledger order). Ancestry is computed over the *full pre-simplification* set: `premisesOf[conclusion]` = one premises array per *line*. `ancestry(id)`: memoized recursion — union of premises of every line concluding `id`, plus their ancestries; a `visiting` set returns empty on a cycle (and that partial result is not memoized for the cycle member).
3. Per conclusion, one candidate per key-group, represented by the group's **first line** (its `premises` as stored, its `createdAt`). Sort: `(premises.length asc, createdAt.localeCompare, key.localeCompare)` — JS `localeCompare` with the runtime default locale, stable sort (Q6).
4. Greedy keep in that order. Candidate is redundant if *any* already-kept chain `k` for the same conclusion satisfies: Rule 1 — every `k.premises` ∈ `Set(candidate.premises)` (subset; equal sets are the same key so this is strict in effect after the length sort); or Rule 2 — every candidate premise is in `Set(k.premises) ∪ ⋃ ancestry(p)` for `p ∈ k.premises` (ancestry called with a fresh visiting set per premise, shared memo).
5. If any keys dropped: keep = original lines filtered by key (original order preserved; *all* provenance lines of dropped keys die); `rewriteLedgers({chains: kept})`; `stats.droppedChains = allLines − keptLines` (**line count, not key count**). No drops → no rewrite. The filter ignores provenance — a redundant chain asserted by another chat can be dropped too. *(Intended by the doc; surprising. See risks.)*

**Checkpoint (last step, only after appends + simplification succeed, `graph.ts:284-288`):**

- Chat path (`source.coverage` present): one `coverage.jsonl` append per supplied entry, in order.
- Notes path: one `sessions.jsonl` row `{chatId: sourceId, foldedAt: source.foldedAt}` — `foldedAt` is the import's `importedAt`, not the merge time.
- Write order is observable and must be preserved by the Rust port: node appends → chain appends → optional chains rewrite → coverage/checkpoint appends. The writes are not atomic across files. A crash between the node append and the coverage append leaves nodes that will be re-created on the next run.

### 2.10 Serialized audit lock (`withAuditLock`)

Source: `extraction.ts:1062-1091`.

- Process-wide FIFO: a promise chain on `globalThis.__lhAuditLock` (`:664-683`).
- A job waiting for the lock shows phase `waiting`.
- Abort while waiting: the `prev`-vs-abort race rejects with `AbortError` "extraction aborted while waiting for the audit gate" (`:1071-1083`). Release is deferred — `void prev.then(release, release)` in the `finally` — so an aborted waiter still holds its queue slot until its predecessor finishes; successors never hang and FIFO order is the order of `withAuditLock` entry.
- Held across audit, the deleted-chat check, merge, and settle for chat batches. Notes chunks hold it across audit, merge, and settle too (`extraction.ts:1569`).
- Extractor calls are not locked. Several extractors run at once across sources.

### 2.11 Notes import door (`importNotes`, `runNotesExtraction`)

Source: `extraction.ts:1520-1670`.

- **Identity:** `src_` + first 12 hex of `sha256(filePath)`, UTF-8 of the string as given. `filePath` is the folder-relative path when the client sends one, otherwise the basename. Renaming a source in the UI does not change identity (it sets a placement name). *(`extraction.ts:1635`; same formula in `src/server/source-organization.ts:57`)*
- **Busy:** if `inFlight` has the id, throw `NotesImportError("busy")` with "This file is already being imported. Try again when it finishes." *(`:1637`)*
- **Order before any write:** claim `inFlight`. If `prepareStages` exists, set a `queued` row and await it (abort gives `aborted`, "Notes import cancelled before admission.", no writes). Then `refuseIfStagesUnready()`. Only then: `onAdmitted()` (which calls `sourceDirectory.registerImport`), then `graphStore.upsertSource({id, filePath, importedAt})`.
- **Chunking (`chunkNotes`, `:1465-1480`):** whitespace-only / empty text (`text.trim()` empty) gives zero chunks — but admission and the source upsert have already happened, so the import still completes and records the source. Otherwise split on `"\n"` (`\r` is retained at line ends) and greedily join with `"\n"`: flush current when it is non-empty and `ceil(candidate.length / 4) > budget` (UTF-16 length); a single over-budget line rides alone (current starts as that line). The tail is pushed only if `current.trim()` is non-empty — trailing whitespace-only lines are dropped, and leading blank lines are lost (current stays `""` while they pass). Port this loop literally, not a generic chunker.
- **Notes view:** `SOURCE (the author's personal notes): <filePath>` plus ` (part i/n)` when chunked, then a blank line, then the text. The digest goes before it.
- **Per chunk:** same lifecycle as chat batches: extract, lock, audit, merge (no coverage, whole-file checkpoint stamped with `importedAt`), settle, usage to the source record (`appendSourceUsage`, idempotent per `startedAt`). `mergedStats` accumulates nodes/chains/droppedChains *before* settle runs, so a settle failure still reports the merged counts in `partialStats` (unlike the chat door).
- Chunks run strictly in order. An `AbortError` stops the loop. A non-abort failure is recorded and the loop goes on. Notes-only: if the chunk's signal is aborted but cleanup replaced the rejection with a non-abort error, the failure is wrapped as an `AbortError` ("Notes import aborted; job cleanup failed: …", cause preserved, `:1593-1602`) — no later chunk starts.
- Preparation failure (catalog hydration throws, not via abort) is wrapped as `NotesImportError("failed", {0,0}, formatExtractionError(err))` before any write (`:1652-1655`).
- **Outcome:**

| Result | Condition |
|---|---|
| `completed` | No rejected chunk. Zero findings and an empty file are valid. |
| `aborted` | At least one chunk rejected with `AbortError`. |
| `partial` | Some chunk fulfilled, some rejected. |
| `failed` | All chunks rejected (or the run threw before chunking). |
| `busy` | Overlap on the same `src_` id, refused before any write. |

- `NotesImportError` carries `partialStats` (what merged). Earlier merges and billed usage are kept.
- Readiness refusals (`ModelsNotConfigured`, `ProviderKeyMissing`) are rethrown as-is. No source record is written.

### 2.12 Status and failure reporting

**Registry (`extraction.ts:617-662`, `:664-683`):** `globalThis.__lhExtractionRuns` with `running: Map<key, RunningExtraction>`, `inFlight: Set<string>`, `lastStartedAt`. Keys are the chat id, the notes `src_` id, or `<id>#<i>` for chunk jobs.

**`RunningExtraction`:** `chatId` (source id), `part?` (`{i, n}`), `kind` (`chat` | `notes`), `label?` (file path for notes), `phase`, `startedAt` (monotonic ms), `usage` (`extractor?` and `auditor?`, each a model plus per-step `CallUsage`), `controller` (`AbortController`).

**Phases:** `queued`, `extracting`, `waiting`, `auditing`, `merging`.

**`GET /api/graph/status`** (`app/api/graph/status/route.ts:14-35`): `{runs: [{id, chatId, title, phase, startedAt, usage}]}`, oldest first. `id` is `chatId` or `chatId#i`. `title` is the label, else the chat title, else the chat id. A part adds ` · i/n`.

**Events:** every phase change and every finish emits `activity-changed` (`setPhase`, `finishExtraction`, `startExtraction` finally, `executeChatBatches` finally).

**Abort:** `abortExtraction(chatId)` aborts every registry row for that source. Returns `false` when there is nothing to abort (idempotent).

**Failure messages (`formatExtractionError`, `extraction.ts:745-782`).** Matched by regex on the raw error text. In order:

| Match | User message |
|---|---|
| Models not configured / provider key missing | the envelope text |
| `background use (is off|disabled)` | "Extraction requires background use. Enable it for the selected connection in Providers." |
| `never submitted findings` | "The extractor did not submit findings. Try running extraction again." |
| `never submitted a review` | "The auditor did not submit a review. Try running extraction again." |
| `429`, `rate limit`, `quota`, `usage limit` | "Extraction was rate-limited by the provider. Try again later." |
| `401`, `403`, `unauthorized`, `forbidden`, `authentication`, `invalid.?api.?key`, `expired`, `permission is missing`, `authorization could not be refreshed` | "Extraction authentication failed. Check your provider credentials in Settings." |
| `timeout`, `timed out`, `ETIMEDOUT`, `ECONNRESET`, `ECONNREFUSED`, `ENOTFOUND`, `network`, `fetch failed` | "Extraction failed due to a network or provider timeout. Try again." |
| `context.?length`, `maximum context`, `too many tokens` | "Extraction exceeded the model's context limit. Try lowering the extraction chunk size." |
| `model.*not found`, `unknown model`, `catalog`, `unavailable` | "The selected extraction model is unavailable. Check your model settings." |
| anything else | "Extraction failed. Check the server logs for details." |

(All regexes case-insensitive, tested in the order above against `err.message` — non-Error values use the string itself, other types `""`; `ModelsNotConfiguredError`/`ProviderKeyMissingError` envelopes and `ExtractionStageUnavailableError.message` short-circuit before the regexes, `extraction.ts:745-775`.)

**Stored error (`setExtractionError`, `:691-700`):** in memory only, on `globalThis`, capped at 200 chats (oldest evicted; rewriting refreshes position). Chat runs only. Notes errors go into each file's import result. Writers: the partial/all-failed summary after the batch loop, the outer batch catch (non-abort only), and the admission catch for non-Models/Key errors (including stage-unavailable). A new run for the chat clears it at admission. An `AbortError` never sets it. A `not_found` admission does not set it.

**Coverage read surface (missing from the draft):** `sessionCoverage(chatId)` (`src/server/chats.ts:216-240`), served inside `GET /api/chats/[id]` as `coverage`: `{totalMessages: slots.length (ALL messages, invisible included), coveredCount, uncoveredCount, coveredTokens, uncoveredTokens, running, lastFoldedAt, lastError}`. `running` = `isChatExtractionRunning` — `inFlight` has the chat OR any registry row with kind `chat` and that chatId (`extraction.ts:713-720`). `lastFoldedAt` = lexicographic max (`string >`) `foldedAt` over the chat's coverage rows, else `null`. `lastError` = the stored error above, else `null`.

### 2.13 Graph store (`src/store/graph.ts`, `graph-format.ts`)

**Files** (`config.ts:31`, `:66-100`, all under `DATA_ROOT/graph/`):

| File | Format | Role |
|---|---|---|
| `nodes.jsonl` | JSONL of `GraphNode` lines | Propositions. Repeated ids are link appends. |
| `chains.jsonl` | JSONL of `GraphChain` lines | Chain assertions. Same key may repeat. |
| `sessions.jsonl` | JSONL `{chatId, foldedAt}` | Legacy and notes whole-file checkpoints. |
| `coverage.jsonl` | JSONL `CoverageEntry` | Per-message coverage. |
| `sources.json` | JSON object keyed by source id, `NotesSource` values | Imported-file records and usage log. |
| `positions.json` | `{"positions": {id: {x, y}}, "updatedAt"}`, tab-indented | Resting layout. Rebuildable. |
| `render-settings.json` | sanitized render settings | Server-persisted view settings. |
| `format.json` | `{"version": 1}` | Format stamp for the family. |
| `source-organization.json` | see 2.17 | Folders and placements. |

**JSONL reads (`store/graph.ts:60-91`):** blank lines are skipped. Malformed JSON lines are skipped silently. Lines that fail the shape guard are skipped silently. A missing file gives no rows.

**Shape guards:**

- Node: `id`, `name`, `statement`, `createdAt` strings; `aliases` array of strings; `provenance` array of `{chatId, messageId}` strings.
- Chain: `id`, `conclusion`, `createdAt` strings; `premises` non-empty array of strings; `provenance` as above.
- Checkpoint: `chatId`, `foldedAt` strings.
- Coverage: `chatId`, `fp`, `foldedAt` strings; `tokens` number.

**Writes:**

- `appendLine`: `mkdir -p`, `ensureGraphFormat()`, `appendFileSync(JSON + "\n")`. No fsync.
- `rewriteLedgers`: iterates the caller's object entries **in literal order** (insertion order is observable in crash semantics: preserve-graph rewrites coverage→checkpoints; delete-nodes nodes→chains→coverage→checkpoints; simplify/delete-node write chains/nodes only). Per file: `mkdir -p`, body = lines joined `"\n"` + trailing `"\n"` when non-empty (empty array → empty file), atomic write (temp beside target, fsync temp, rename; folder not fsynced), then `removeLeftoverTemps(file)` after *each* file (`atomic-write.ts:41-83`, `store/graph.ts:212-233`). `rewriteLedgers` itself neither asserts nor ensures the format stamp.
- `sources.json`: read-modify-write via `writeSourceMap` (asserts on read, ensures stamp on write, atomic with in-place fallback allowed, tab-indented, no trailing newline). `positions.json`: `writePositionMap` (no format assert/ensure — positions are exempt from the stamp family; atomic without fallback, tab-indented `{positions, updatedAt}`, no trailing newline).

**Format stamp (`graph-format.ts`):**

- `stampedVersion()`: missing file, corrupt JSON, non-object, or a `version` that is not an *integer* number → `null` = version 1. An integer `<= 1` (including 0 or negative) also passes as understood.
- `ensureGraphFormat()` writes the stamp only when `stampedVersion()` is `null`: content is exactly `JSON.stringify({version:1}, null, "\t") + "\n"` (tab-indented pretty JSON plus newline — not compact `{"version":1}`), atomic with fallback. It is called from `appendLine`, `writeSourceMap`, render-settings write, and source-organization write — *not* from `rewriteLedgers` or `writePositionMap` (callers there have just read, which asserts).
- An integer version `> 1` makes every asserting read throw: "Graph data is stamped with format version N, but this build understands only 1. The app is older than its data — upgrade the app before touching the knowledge map." (`:45-53`). Asserting reads: all four JSONL ledgers, `sources.json`, `render-settings.json`, `source-organization.json`. `positions.json` reads/writes never assert.
- Reads never write the stamp (`ensureGraphFormat` is write-side only).

**Adapter startup purge:** deletes `edges.jsonl` and `events.jsonl` if present (end of `store/graph.ts`).

**`sources.json` details:**

- `upsertSource` keeps the existing `extractions` log.
- `deleteSources`: empty id set or no matching entries → returns 0 and writes nothing (mtime untouched); otherwise deletes, atomic-writes (no in-place fallback on this path), removes leftover temps (`store/graph.ts:178-187`).
- `appendSourceUsage` is idempotent by `startedAt`. Unknown id: no-op.
- A `NotesSource` has `id`, `filePath`, `importedAt`, optional `extractions`. An optional `contentFp` exists in the contract and is documented as ignored (`contracts/graph.ts:80-91`).
- Corrupt JSON reads as `{}` (`readSourceMap`, `store/graph.ts:271-289`). An invalid entry is dropped silently. The next write persists only what was read. *(See risks.)*

**`positions.json` details:**

- Missing or corrupt file: `{}`. Invalid entries are dropped.
- `writePositions` replaces the whole map.

**Graph version stamp (`graphRevision`, `server/graph.ts:57-73`):** max `mtime` over `nodes`, `chains`, `sessions`, `coverage`, `positions`. Used as the "graph changed" signal.

### 2.14 Read model (`src/core/graph.ts`)

**`getGraph` (`:406-450`):**

- Nodes: first line defines `name`, `statement`, `createdAt`, and its `aliases`/`provenance` are taken as-is (duplicates within the first line survive). Later lines add `[statement, ...aliases]` as phrasings (only non-empty strings not already in `aliases`) and union provenance by exact `(chatId, messageId)` point. Order is first appearance.
- Chains: merged by key. The first line's `id`, `premises`, `createdAt` stand. Provenance unions.

**`deriveView` (`:457-508`):**

- A chain with a missing member is dropped.
- One premise: a direct arrow premise to conclusion. No node.
- Two or more premises: an implication node with id = chain `arg_` id, name `⟹`, statement = `formatChainLine` (premise names sorted by id, joined with `, `, then ` → ` and the conclusion name; `(no premises)` form for none). Edges: each premise to the node, the node to the conclusion.
- `logicalEdges`: every chain contracted to premise to conclusion, deduplicated on `from\0to`. This is what the layout depth pass uses.
- `impLinks`: `{id, premises, conclusion}` per multi-premise chain.

**`graphSnapshot` (`:510-612`), the `GET /api/graph` payload:**

| Field | Content |
|---|---|
| `nodes` | propositions plus implication nodes |
| `propositions` | propositions only |
| `edges`, `logicalEdges`, `impLinks` | from `deriveView` |
| `chains` | stored chain lines, merged |
| `sessions` | chat id to title (chats that still exist) |
| `fileSources` | source id to file path (notes records that exist) |
| `nodeSessions` | node id to known source ids (chat or file) |
| `clusters` | birth-session groups with at least `MIN_CLUSTER_SIZE = 3` members. Members sorted. Label: chat title, or the file's display name, or `sourceFileLabel(path)`. Implication nodes attached after the size filter. |
| `positions` | only when non-empty |

- Birth session of a node = `provenance[0].chatId` (`session-clusters.ts:50-52`). Nodes with no provenance are unclustered.
- Implication node's cluster = majority among its premises' birth sessions (counted per premise occurrence). On a tie the chain's own first provenance chat is returned *unconditionally* — even if it is not among the tied winners; only when it is also missing does the alphabetically-first winner win (`session-clusters.ts:85-104`). Attachment then requires a filtered community with that id to exist.
- Deleted chats keep their members but lose their label (unlabeled).

**`graphSessionIndex` (`:638-678`):** birth sessions with `kind` (`chat` or `file`), `propositions` count, `createdAt`, `updatedAt`. Sort is `(b.updatedAt ?? "").localeCompare(a.updatedAt ?? "")`, then createdAt likewise, then id asc (`:669-674`) — undatable sessions (deleted chat with no source record: kind `file`, name = id, both dates `null`) sink. Files use `importedAt` for both dates. Communities sort in `birthSessionPartition`: size desc, then session id asc (`session-clusters.ts:73-75`).

**`graphSessionPropositions` (`:688-694`):** nodes born in a session, sorted by node id.

**`chains.ts`:**

- `chainsForSelection`: chain included only when its conclusion and all premises are selected. Unchained selected nodes become singleton chains (`premises: []`). Sorted by id.
- `formatChainLine`: names sorted by id. *(`chains.ts:84-93`)*
- `resolveTargetId`: strip model-value debris (surrounding whitespace/colons/quotes/backticks) from the target; empty after strip → `null`. Exact id match on the stripped value first, then case-insensitive trimmed name (node names are debris-stripped too; first match in list order). Null when nothing matches. *(`chains.ts:70-82`, `value-debris.ts`)*

### 2.15 Deletion

**Modes (`src/core/graph-deletion.ts`):**

- `preserve-graph`: remove coverage and checkpoint rows for the source. Nothing else. Nodes and chains stay byte-identical. The snapshot stops resolving the dead chat id to a title.
- `delete-nodes`: full purge of the source's contributions:
  - A node survives only if some provenance point names a source that is not being deleted. Untouched nodes (no point from the deleted set) always survive.
  - A dead node loses all lines.
  - A surviving create line keeps name, statement, and `createdAt`, but loses its aliases and the deleted sources' provenance points. Link lines of the deleted source die.
  - A chain dies if any member died in this deletion, or if this deletion emptied its provenance. Chains with no provenance from the start are foreign data and stay.
  - Positions prune: keep an entry iff `(live.has(id) || !knownNodeIds.has(id)) && !deadChainIds.has(id)`, written only when the count changes (`graph-deletion.ts:231-240`). Dead chain ids are computed by **id set**: `liveChainIds` holds the ids of surviving chain lines and `deadChainIds` the chain-line ids absent from that set (`graph-deletion.ts:226-231`) — so a **surviving** chain whose provenance was stripped by this deletion keeps its `arg_` position (its id is live). Pinned by `tests/graph.test.ts:882-943` (a shared-id chain surviving via another session's line and a mixed-provenance stripped chain both keep their positions; only the fully-dead chain loses its).
  - Stats are line counts: `nodesRemoved` = distinct dead node ids; `chainsRemoved` = chain *lines* removed (`:212-213`).
  - One `rewriteLedgers({nodes, chains, coverage, checkpoints})` for the batch in the touched path (`:215-220`); mtimes move even if content is unchanged. Untouched path (no node/chain provenance from the sources) rewrites only coverage/checkpoints when rows were removed, and `preserve-graph` rewrites nothing when both counts are zero. `deleteSourcesTraces` `(graph-deletion.ts:101-243)`.

**Node or argument full death (`deleteNodeTraces`, `:297-...`):**

- An `arg_` id removes its chain lines and its position. Members survive.
- A node id removes every node line, every chain that names it as premise or conclusion, and the positions of the node and dead chains. Notes records stay.
- Unknown id: `null`, which the route maps to 404.

**Routes and guards:**

| Route | Guard | Success | Errors |
|---|---|---|---|
| `DELETE /api/graph/nodes/[id]` (`server/graph.ts:106-122`) | 409 if **any** extraction run is registered (`extractionStatuses().length > 0`). Run not aborted. | `{stats, graphRevision}` | 404 `not_found`, 409 `extraction_running` |
| `DELETE /api/graph/sources` (`server/source-deletion.ts:30-69`, `route.ts:11-20`) | Body parse: 400. 409 `extraction_running` if targets and any run. For chat targets with `deleteSessions: true`, `runningWorkBlocker` (turn, jobs). | the directory plus `graphRevision` | 400 bad input, 409, 500 "Could not finish source deletion. Some entries may already have been removed; refresh or retry." |
| `DELETE /api/graph/sources/folders/[id]?mode=` (`server/source-deletion.ts:116-157`) | `mode` must be `preserve-graph` or `delete-nodes` (400 `bad_mode`). Reviewed scope must match (409 `folder_scope_changed`, 404 `not_found`). `settleChatsForDeletion` waits for the sessions' runs (503 if still winding down). Per-chat blockers 409 (`turn_in_flight`, `jobs_running`). | `{ok, ...directory, graphRevision, deletedChatIds}` | 400 `bad_folder_scope`, 500 |

**Chains-view source deletion order (`server/source-deletion.ts:30-69`):**

1. Parse; read directory.
2. 409 if extraction is running and any target exists.
3. If `deleteSessions`, check each chat target for running work.
4. **Graph purge in `delete-nodes` mode, always** (line 41). This is true even when `deleteSessions` is false. Coverage and checkpoint rows for these chats are cleared too, so unchanged messages can be re-extracted.
5. Remove notes records from `sources.json`.
6. If `deleteSessions`, delete the idle chat records. An error here comes after the graph rewrite. *(See risks.)*
7. Remove placements for removed ids. Remove selected empty folders bottom-up (fixed point).

**Folder deletion:** the folder, its subfolders, and every session inside go (practice sessions too). Notes inside move to the folder's parent. Session graph handling follows the `mode` the user chose for every session.

### 2.16 Import route and client

**Accepted extensions** (`lib/notes-import-limits.ts:6-8`): `txt`, `md`, `markdown`, `rst`, `org`, `adoc`, `tex`, `pdf`. Case-insensitive, must end the name. The same list drives the picker `accept`.

**Limits:**

| Limit | Value | Where |
|---|---|---|
| Per file (client) | 25 MiB (`MAX_IMPORT_BYTES`). Message "Too big. Max 25 MB." (wording says MB, value is MiB) | `notes-import-queue.ts:80` |
| Per request, file bytes (server) | sum of file sizes `<= 25 MiB` | `import/route.ts:95-97` |
| Per request, body (server) | 26 MiB (`MAX_IMPORT_BODY_BYTES`), checked on `Content-Length` and on bytes read | `lib/notes-import-limits.ts:2-3`, `lib/bounded-form-data.ts:6-43` |
| Path | at most 1024 characters; no `\`, no `:`, no control characters (0x00-0x1f, 0x7f); no empty, `.` or `..` segment; last segment equals the file name | `lib/notes-import-limits.ts:13-18` |
| PDF pages | 1000 (`MAX_PDF_PAGES`) | `import/route.ts:55` |
| In flight (client) | 3 | `notes-import-queue.ts:44` |
| Worker pool (server route) | `min(3, files.length)` | `import/route.ts:114` |

**Client queue (`components/notes-import-queue.ts`):**

- One `POST /api/graph/import` per file (`notes-import.tsx:50-65`, field `files` plus `paths`; the queue always calls `post([file])`, so each HTTP request carries exactly one file even though the transport accepts many).
- Classification order per file (`notes-import-queue.ts:74-84`): hidden-in-folder first (only when `webkitRelativePath` is set: any segment after the root starts with `.` — silently skipped, the chosen root itself stays importable), then unsafe path, then unsupported extension (`extensionLabel`: last dot must be `> 0` and `< len−1`, else `"no extension"`), then size `> 25 MiB` fails locally per file. Unsafe and unsupported each collapse to one summary line per pick, seated at the first offending file's index (`:14-17`).
- Never retry an ambiguous response (`:56-57`).
- A `completion` counter increments only when the queue fully drains; failures/notices are index-ordered maps shown per file (`:36-38`, `:43-64`). A new pick while idle clears prior failures/notices and resets the sequence (`:71`).

**Server flow (`app/api/graph/import/route.ts`):**

1. Read the body bounded to 26 MiB. Too large: 413 `{"results": [], "error": "Import request is too large. Select fewer files."}`. Other read or parse failure: 400 "Could not read the upload. It may be incomplete; please select the files again." *(`:84-93`)*
2. Sum of file sizes over 25 MiB: 413 `"Too big. Max 25 MB."` *(`:95-97`)*
3. No files: 400 `"no files"` *(`:98-100`)*
4. `paths` field: if present, must have one string per file. Otherwise 400 `"Invalid import paths"`. If absent, basenames are used. *(`:104-108`)*
5. Any invalid path: 400 `"Import contains an unsafe or mismatched relative path"`. Checked before any conversion or write. *(`:109-111`)*
6. Per file, in a pool of three (`:112-142`):
   - Extension check (`IMPORT_EXTENSIONS`). Refused: `failed` with "This file type isn't supported. Use text, Markdown, or PDF."
   - Read bytes. If they start with `%PDF-` at byte 0 (`PDF_MAGIC`, `:56`), the file is a PDF regardless of its name.
   - Non-PDF: if the first 8192 bytes contain `0x00`, refused as "This file isn't plain text." Else decode with `TextDecoder()` defaults (UTF-8, `fatal:false`: WHATWG recovery emits U+FFFD per maximal subpart). Rust `String::from_utf8_lossy` recovery grouping and BOM handling differ from the WHATWG decoder *(verify BOM: `TextDecoder` default BOM handling vs lossy keeping U+FEFF)* — see R12.
   - PDF: `convertPdf(bytes, 1000)` (see below). Outcomes: unreadable: "Could not open this PDF."; too many pages: "Too long. Max 1,000 pages."; no text pages: "OCR not supported yet."; otherwise page-marked Markdown (`--- Page N ---` headers from `joinPages`).
   - PDF notice: always "Scanned pages may have errors." Plus, when there are image-only pages: " Skipped N image-only page(s); OCR is not supported."
   - Refused files never call `registerImport` or the pipeline. No folders or source records are created.
   - Accepted: `extraction.importNotes({filePath, text}, () => sourceDirectory.registerImport(filePath))`.
7. Result per file (`:119-139`): `completed` (`ok: true`, `stats`, optional `notice`); `failed` for refusals and unknown errors; `ModelsNotConfigured` gives `code: "models_not_configured"` with `missing`; `ProviderKeyMissing` gives `code: "provider_key_missing"` with `provider`, `slots`; `NotesImportError` gives its own `outcome` (`partial`, `aborted`, `busy`, `failed`) and `stats: partialStats`. `ExtractionStageUnavailableError` falls into the generic branch: `outcome:"failed"`, `error` = its sanitized message, no `code`, no `stats`.
8. Always 200 `{results: [...]}` for per-file outcomes; results are in *completion* order (workers push as they finish; the client keys on `requestIndex`). `emit("sources-changed")` fires per file in each worker's `finally`. Note the pool is `min(3, files.length)` per request, but the app's client sends one file per request — the 3-wide parallelism is three concurrent HTTP requests, each with a 1-wide server pool.

**Response validation (client, `notes-import.tsx:31-48`):** `results` length equals files length; each `requestIndex` an integer, unique, in range; `filePath` equals the client's `notesPath` (`webkitRelativePath || name`); `outcome` in the five-value set; `ok` boolean and `ok === (outcome === "completed")`; `stats.nodes` finite `>= 0` (and `chains`, when present, finite `>= 0`); `ok` requires `stats`; `!ok` requires string `error`; `error`/`code`/`provider`/`notice` strings when present; `missing`/`slots` string arrays when present. Any violation throws "Invalid import response. Check the graph before retrying." A non-2xx HTTP response instead throws `Import request failed (HTTP <status>)… Check the graph before retrying.` with the body's `error` appended when it is a string (`:60-63`).

**PDF conversion (`src/agent/subagents/pdf-ops.ts:206-246`, `pdf-markdown.ts`):**

- Engine: `pdfjs-dist` 6.x (`package.json`), legacy build. Markdown is built from text items with font-size tiers (headings) and block assembly (`pdf-markdown.ts`). No OCR.
- Results: `unreadable`, `too-long` (page count over the cap, checked before reading pages), `converted` with per-page `text` or `image-only` kinds.
- Cancellation is cooperative only. The import route passes no abort signal. *(verify: no import cancel in UI)*

### 2.17 Source organization

**File:** `graph/source-organization.json`.

```
{ "version": 1,
  "folders": [{ "id", "name", "parentId", "createdAt", "importPath"? }],
  "placements": { "<sourceId>": { "folderId": string|null, "name"?: string } } }
```

- Validation (`core/source-organization.ts:71-90`): `version` must be `1`; folder ids unique non-empty; names non-blank (`trim()`); every folder's parent chain via `canMoveFolder` must exist and be acyclic (a dangling or empty-string parent fails); every placement `folderId` is `null` or an existing folder and `name` is absent or non-blank. Otherwise the read fails with "Could not read source organization. Its data is invalid or newer than this app."
- Store (`src/store/source-organization.ts`): read asserts the format stamp, missing file (`ENOENT`) → empty organization, any other read/parse failure throws; write asserts, re-validates via `parseSourceOrganization`, ensures the stamp, writes tab-indented JSON + trailing `"\n"` atomically (no fallback), removes leftover temps, and emits `sources-changed`. The write path refuses invalid state, so it never overwrites corrupt organization data.
- Folder ids: `folder_<uuid>`.
- Operations (`applyOrganizationAction`): `create-folder`, `rename-folder`, `rename-source`, `move` (source or folder; folder cycle check), `delete-folder` (empty folders only; children moved to root). Server validates all of them. Body limit 64 KiB (`server/source-organization.ts:76-105`).
- `rename-source`: chat rename goes to the chat store. Notes rename sets the placement `name` while preserving the existing `folderId` (the server builds `{folderId: null, ...existingPlacement, name}` — spread order keeps a placed file in its folder). Action names are trimmed at parse (`parseOrganizationAction`). A `move` of a source is validated against directory source ids, which include `missing` entries.
- Directory read (`server/source-organization.ts:15-28`): chats (kind `chat`, with `chatKind`), notes (kind `notes`, label = placement name or `sourceFileLabel`), and `missing` entries for graph provenance whose chat record is gone (label null). Missing entries are not resurrected as chats. `sourceFileLabel(path)` = basename split on `/` or `\` with the final extension removed (`src/core/source-label.ts`) — display only.
- Import placement (`registerImport`, `server/source-organization.ts:56-68`; `core/source-organization.ts:139-159`): if a placement exists, keep it. A legacy notes source with no placement goes to root. Otherwise rebuild folders from the path's directory segments: reuse the deepest existing folder whose `importPath` matches, create the rest. A file that is refused never reaches this.
- Chains view and practice picker hide practice-session rows (projection only): `chainSourceDirectory` (`core/source-organization.ts:38-40`).

### 2.18 Agent graph tools and gates

| Agent | Gate | Tools | Source |
|---|---|---|---|
| Prober | `graphToolsEnabled(effective)`: `graph.enabled && (agent.graphTools.enabled ?? true)` | `list_sessions` (numbered lines: name, kind, born count, `born <createdAt>` + optional `, last active <updatedAt>`, id — dates included), `list_propositions` (names only, no statements) | `tools.ts:272-279`, `:336-340`, `chat-handler.ts:803-805`, `tools/graph.ts:43-81` |
| Practice | same gate, `ctx.graph` | same two tools | `chat-handler.ts:773`, `tools/practice.ts:217` |
| Teacher | none. No graph reader in the registry. | none | `teacher-agent.ts`, teaching branch in `chat-handler.ts` |
| Auditor | not a player-facing gate. Runs only inside extraction. | `find_candidates`, `list_sessions` (no timestamps), `list_propositions` (full statements) | `tools/graph.ts:118-209` |

- Practice pose validation reads the raw node *lines* (`graphNodes: () => stores.graphStore.readNodes()`, `chat-handler.ts:762`) — not `getGraph`-merged nodes. In the `problem` tool's `prepareArguments`, string targets are normalized via `resolveTargetId(t, lines) ?? t` (unresolvable strings pass through unchanged for `execute` to reject); an absent/empty target list is healed to `target: undefined` (`tools/practice.ts:90-117`). `admitPracticeProblem` then rejects any target resolving to `null` against the same raw lines, listing the unknowns (`:123-133`). Targets validate against every node line, not only the session's picks.
- Target resolution: `resolveTargetId` (see 2.14) — debris strip first (`stripModelValueDebris`: surrounding whitespace/`:`/quotes/backticks, `src/core/value-debris.ts`).
- Explicit practice graph picks at session creation are a separate context path (architecture: "a separate context path, not automatic semantic top-K injection"): `newGraphContextMessage` (`native-messages.ts:322-351`) renders picked `id — name: statement` lines plus `formatChainLine` chains as a marker message. Data contract only; UI in 06.
- Each prober tool result is a text list. `list_propositions` is names only, no statement text, per the owner ruling; `list_sessions` carries dates/counts. The auditor variants share the tool names but differ (no timestamps; full statements).

### 2.19 Layout and positions (data)

**Positions commit (`PUT /api/graph/positions`, `server/commit-positions.ts:34-72`):**

- Known ids: the nodes of `deriveView` (propositions plus `arg_` implication nodes).
- Keep only known ids with finite `x` and `y`. Clamp to `±1e6`.
- Empty result: nothing written, returns `{}`.
- Otherwise `writePositions(positions)` **replaces** the whole map with the payload subset.
- If any known id is missing from the payload (graph grew mid-drag), run `settleGraphLayout` once.
- Invalid JSON: 400 `{"error":"invalid JSON body"}` (`app/api/graph/positions/route.ts`).

**Settle (`core/layout-settle.ts:26-54`):** called after every merge (inside the audit lock) and by the positions commit. Empty graph: returns without writing. Otherwise: `getGraph`, `deriveView`, the birth-session partition for propositions with imp nodes attached, then `incrementalLayout(nodes, edges, previous, {clusters, logicalEdges, impLinks})`. Writes every node position.

**Engine (`core/layout.ts`):** d3-force (`package.json`: `d3-force ^3.0.0`). The same force set runs on the server settle and in the live client sim.

| Constant | Value | Source |
|---|---|---|
| Settle ticks | 300 | `layout.ts` `incrementalLayout` (`options.ticks ?? 300`) |
| `alpha` start / target | 1 / 0 (d3 defaults; the manual tick loop never checks `alphaMin`) | d3-force 3 defaults |
| `alphaDecay` | literal `0.0228` passed by `createGraphSimulation` (not the `1 − 0.001^(1/300)` formula) | `layout.ts:297` |
| `velocityDecay` | `0.4` passed to the d3 setter, which stores `1 − value` — effective per-tick velocity retention is **0.6** (`node.x += node.vx *= 0.6`) | `layout.ts:298`; d3-force `simulation.js` `velocityDecay` setter/integrate |
| Anchor re-blend retention | 0.85 per tick, position space (after each `sim.tick()`) | `layout.ts` `ANCHOR_RETENTION` |
| Link rest length | 40 (option `linkDistance`); half for links touching an `arg_` node | `LINK_DISTANCE`, `IMP_ID_PREFIX` |
| Link strength | `linkStrength(1) / min(degree(source), degree(target))`, degree counted over the drawn `edges` (self-loop counts twice); `iterations = 1` (d3 default, unset) | `layout.ts:263-294`; d3-force `link.js` |
| Charge | −240 constant per node | `CHARGE_STRENGTH` |
| Many-body | d3 defaults, unset in code: `theta = 0.9` (compared as `theta² = 0.81`), `distanceMin = 1`, `distanceMax = ∞`, Barnes–Hut over a d3-quadtree (integer extent, doubling cover — `d3-quadtree` cover) | d3-force `manyBody.js` |
| Gravity | 0.2 bootstrap (no anchors); 0.12 incremental | `BOOTSTRAP_GRAVITY`, `INCREMENTAL_GRAVITY` |
| Cluster pull | 0.15 (settle default) | `CLUSTER_PULL_STRENGTH` |
| Seed | per-node `seededRandom(id)`: FNV-1a 32-bit over **UTF-16 code units** (`charCodeAt`, offset 2166136261, prime 16777619), then mulberry32 (`question-core.ts:600-614`) | `layout.ts:611`, `question-core.ts:600-614` |
| Orphan seed | rim radius = 1.7 × connected anchors' mean radius from centroid (fallback `coreRadius × 1.15`, then `+ 4` always); angle/radius jitter from the node's own `seededRandom` stream | `layout.ts:593-607, 636-646` |
| Depth anchoring | `inferenceDepths` over logical edges: iterative Tarjan SCC condensation, then longest path descending comp index. Modes `off` (the settle's mode — settle passes no `depthAnchor`), `vertical`, `radial`. Imp depth = mean of highest premise depth and conclusion depth, only when every premise/conclusion depth exists | `layout.ts:76-160`, `:322-368` |

**Force/tick order (exact — positions must stay stable):** registration order is `link`, `charge`, gravity (`forceX`+`forceY` in off mode; one custom force in depth modes), `clusterPull`, `depth` (`layout.ts:273-509`). Each tick: `alpha += (0 − alpha)·alphaDecay`; forces run in registration order with that alpha; then integration `vx *= (1−0.4)`, `x += vx` (pinned `fx` → `x = fx, vx = 0`). Link force uses *predicted* positions (`target.x + target.vx − source.x − source.vx`), bias `count[source]/(count[source]+count[target])`, and consumes the shared d3 LCG `jiggle` (`(random()−0.5)·1e-6`, LCG `s=1, a=1664525, c=1013904223 mod 2³²` — deterministic, shared across link+many-body) only on an exactly-zero delta component. Seeding mutations are sequential: an orphan seeded on the rim is inserted into `anchors` immediately, so later new nodes in the same settle can neighbor-seed from it (`layout.ts:646`). Anchor re-blend runs *after* each tick, off-mode blending both axes toward the anchor; vertical blends x only, radial blends angle only. d3 initializes missing `vx/vy` to 0 and missing/invalid `x/y` by phyllotaxis (settle always seeds `x/y`). The package is `d3-force@^3.0.0` with `d3-quadtree` as its dependency (`package.json:49`) — the Rust port must replicate d3-force 3 + quadtree traversal/accumulation order, including the shared-LCG consumption points, or positions will drift.

**Render-time straggler seeding (`components/graph-view.tsx:185-219`, caller `:1300-1314`; ported 10 Dec 2026 as `lh-core::graph_initial_layout::seed_missing_node_positions`):** when the position ledger is non-empty but partial, missing nodes are ring-seeded at render: early-exit if ledger empty or nothing missing; centre = bbox midpoint of positioned nodes (the TS comment says "centroid" — the code is bbox); radius `max(spanX, spanY, 40)·0.7 + 20`; the *i*-th missing node (duplicates counted twice, later wins) at `angle = ((h/0xffffffff)·2π + i·2.39996323) % 2π`, `(cx + cos·r, cy + sin·r)`, where `h` is the node's `seededRandom` FNV hash (`question-core.ts:600-614`) — computed with plain f64 `*` then `>>>0`, **not** `Math.imul` (e.g. `"b"` → 3876335076; imul would give …77). Empty-ledger bootstrap instead runs `incrementalLayout` with empty previous positions (`graph-view.tsx:1320`), covered by the settle-time seeds above.

**Render settings (`core/render-settings.ts`, `store/render-settings.ts`):**

- File `graph/render-settings.json` (`config.ts:93`). Store (`store/render-settings.ts:20-41`): read asserts the format stamp (newer stamp throws), missing/unreadable/corrupt-JSON file reads as `null` (client defaults apply), valid JSON is sanitized on read; write sanitizes, ensures the stamp, writes atomically with in-place fallback, and returns the sanitized copy. (The route file's doc comment saying `data/render-settings.json` and a `{settings}` wrapper is stale — the code returns the bare settings object or `null`.)
- Defaults (`render-settings.ts:158-272`): top level `sizeUnits:"world", nodeSize:2, edgeWidth:1, arrowLength:2, labelZoom:0.5, labelSize:3, clusterLabels:true, clusterLabelSize:14`; regions `{dilation:20, blur:40, bitmap:256, edgeAlpha:0.2, enabled:true}`; physics `{chargeStrength:-240, linkStrength:1, linkDistance:40, gravity:0.12, clusterPull:0.15, velocityDecay:0.4, depthMode:"off", depthStrength:0.8, depthSpacing:60, depthBaseRadius:220}`. Output `sizeUnits` is always `"world"`.
- Ladders (11-stop, ties snap low) apply only to *non-physics* knobs: `nodeSize`, `edgeWidth`, `arrowLength`, `labelZoom`, `labelSize`, `clusterLabelSize`, region `dilation`/`blur`/`edgeAlpha` (region `bitmap` snaps to the nearest of `[128,192,256,384,512]`). Legacy files (`sizeUnits !== "world"`) reset `nodeSize`/`arrowLength`/`labelSize`/region `dilation` to defaults instead of snapping. Non-finite/non-number values fall back to the knob's default.
- Physics knobs *clamp* (no ladder): charge `[-480,-120]`, linkStrength `[0.25,4]`, linkDistance `[10,160]`, gravity `[0.03,0.48]`, clusterPull `[0,1]` (sanitizer allows the 0 = off value), velocityDecay `[0.18,0.9]`, depthStrength `[0.2,3.2]`, depthSpacing `[15,240]`, depthBaseRadius `[55,880]`; `depthMode` accepts only `"vertical"|"radial"`, else `"off"` (`:234-251`, `:320-328`).
- Server route: `GET` returns the saved settings or `null` on first boot. `PUT` returns the sanitized copy. *(`app/api/graph/render-settings/route.ts`)*

**Device-local view state (not on the server):**

| What | Storage key | Source |
|---|---|---|
| Camera (zoom and pan) | `localStorage` `lh.graph.camera.v1` | `components/graph-view.tsx:128` |
| Folder filter | `localStorage` `lh.graph.folder-filter.v1` | `components/graph-folder-filter.tsx:20` |

### 2.20 Graph HTTP surface in this area

| Method and path | Success | Other status codes |
|---|---|---|
| `GET /api/graph` | snapshot (2.14) | none in route |
| `GET /api/graph/costs` | cost summary | none in route |
| `GET /api/graph/status` | `{runs}` | none |
| `POST /api/graph/coverage/extract` | 202, 200 | 400, 404, 409, 503 (2.4) |
| `POST /api/graph/import` | 200 `{results}` | 400, 413 (2.16) |
| `GET /api/graph/sources` | directory | 500 `"Could not read source organization."` |
| `POST /api/graph/sources` | directory plus optional `createdFolderId` | 400 input, 500 |
| `DELETE /api/graph/sources` | directory plus `graphRevision` | 400, 409, 500 (2.15) |
| `DELETE /api/graph/sources/folders/[id]?mode=` | result (2.15) | 400, 404, 409, 500, 503 |
| `DELETE /api/graph/nodes/[id]` | `{stats, graphRevision}` | 404, 409 |
| `PUT /api/graph/positions` | `{positions}` | 400 |
| `GET` / `PUT /api/graph/render-settings` | settings (bare object / `null`) | PUT 400 on invalid JSON |

`GET /api/graph` and `GET /api/graph/costs` have no try/catch in their routes: a newer format stamp or corrupt source organization throws out of the handler (framework 500 *(verify)*). `GET /api/graph/costs` folds only two channels — chat `extractions` logs (via full chat records) and notes-source `extractions` (`server/graph.ts:34-48`); the route comment's third "naming ledger" channel does not exist in code.

### 2.21 Read-only Python skill (`skills/learnharness/`)

Inventory (was listed in scope but not specified): standard-library-only reader over `LH_DATA_DIR`-shaped folders; scripts `_data.py`, `graph.py`, `sessions.py` (+ `SKILL.md`). It never writes.

- `load_graph` (`graph.py:89-119`) mirrors `getGraph`: node lines merge by id (first line defines; later statement+aliases join `aliases` when non-empty/new; provenance union by `(chatId, messageId)`); chain lines merge by `"+".join(sorted(premises)) + ">" + conclusion` (first line's id/premises stand). Python `sorted` on these ASCII ids matches JS code-unit order.
- Ledger tolerance differs from the app: malformed JSON lines and invalid shapes are skipped **with a stderr warning** (`read_ledger`, `graph.py:59-78`); the app skips silently. Missing ledger file → no rows (same).
- Format stamp divergence (draft §3.6, now precise): missing `graph/format.json` → accepted (v1). Present-but-corrupt JSON → `DataError` (app: treated as v1). `version` bool / non-number / fractional → `DataError` (app: non-integer → v1). Integral float (`2.0`) → newer-version `DataError` (app: non-integer → v1, so also accepted). Integer `> 1` → `DataError` (both refuse, different messages). Integer `<= 0` → accepted by both. `SUPPORTED_GRAPH_VERSION = 1`.
- `load_metadata` reads `sources.json` (invalid entries warned+skipped; non-object raises) and chat records for labels only; it never follows `filePath` references.

---

## 3. Rust design

### 3.1 Crates and modules

Per the fixed decisions (REVIEW-BRIEF): GPUI + `gpui-kit` frontend, Pi in a Node sidecar over NDJSON JSON-RPC with all LearnHarness logic in Rust, in-process `lh-server` library + thin `axum` adapter. The draft's proposed crate names are superseded by the final crate law (`07-architecture.md` §3.5); the split follows the same seams:

| Final crate | Contents (this section's pieces) | Depends on |
|---|---|---|
| `lh-core` | Pure model/logic: types, `chain_key`, `merge_findings` (over in-memory ledgers — see ops note below), `simplify_chains`, `get_graph`, `derive_view`, `snapshot`, birth partition, candidate BM25, coverage (fingerprint, `batch_runs`), deletion planners, source-organization validate/apply, the pure d3-force/quadtree layout port + depth/SCC, render-settings sanitizer. No IO/async. | `serde`, `serde_json`, `sha2`, `unicode-normalization` *(verify)*, `regex` *(verify \p{L} support)* |
| `lh-store` | JSONL ledgers, JSON side files, format stamp, atomic write. Implements the storage traits. Keeps file names. | `lh-core`, `serde_json` |
| `lh-agent` | Extraction pipeline (registry, audit gate, per-source serial batches, notes chunker, digest, submit validation/fill/heal), auditor/prober tools, import orchestration behind a `PdfPort`. Traits `ChatStore`, `ModelRunner`, `Clock`, `IdSource`. | `lh-core`, `lh-pi-protocol`, `tokio`, `tokio-util` (CancellationToken) *(verify)* |
| `lh-server` | Composition: pipeline instance, settle orchestration after merges, source deletion/organization services, graph routes' service layer. Pdf engine adapter behind `PdfPort` (engine TBD, Q9). | `lh-core`, `lh-store`, `lh-agent` |
| `lh-http` | Thin `axum` adapter exposing 2.20 routes (multipart body limit 26 MiB *(verify API)*). Desktop UI is GPUI (`lh-app`, section 06), not this adapter. | `lh-server`, `axum` |

Ops note: `mergeFindings` interleaves reads and appends (existing-ids snapshot → node appends → chain pre-pass read → chain appends → simplification re-read → checkpoint appends). A pure "return ops" merge is only equivalent if it runs over an in-memory ledger snapshot and the store applies ops in the original order under the audit lock; preserve that write order (2.9) or crash semantics change.

The Python skill (`skills/learnharness/`) stays Python. It is standard-library only and reads files directly. It has no dependency on the app. See 3.6.

### 3.2 Key types (sketch)

```rust
// Values are ISO strings kept verbatim. Ids are ASCII.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ProvenancePoint { pub chat_id: String, pub message_id: String }

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphNode {
    pub id: String, pub name: String, pub statement: String,
    #[serde(default)] pub aliases: Vec<String>,
    pub created_at: String,
    #[serde(default)] pub provenance: Vec<ProvenancePoint>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GraphChain {
    pub id: String, pub premises: Vec<String>, pub conclusion: String,
    #[serde(default)] pub provenance: Vec<ProvenancePoint>,
    pub created_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CoverageEntry { pub chat_id: String, pub fp: String, pub tokens: u64, pub folded_at: String }

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Position { pub x: f64, pub y: f64 }

/// Ops are data. The store applies them. Keeps the pure core testable.
pub enum LedgerOp {
    AppendNode(GraphNode), AppendChain(GraphChain),
    AppendCoverage(CoverageEntry), AppendCheckpoint(SessionCheckpoint),
    Rewrite { nodes: Option<Vec<GraphNode>>, chains: Option<Vec<GraphChain>>,
              coverage: Option<Vec<CoverageEntry>>, checkpoints: Option<Vec<SessionCheckpoint>> },
    WritePositions(BTreeMap<String, Position>),
}

pub enum JobPhase { Queued, Extracting, Waiting, Auditing, Merging }
pub enum ImportOutcome { Completed, Failed, Partial, Aborted, Busy }

/// Stage errors keep typed causes. No regex on provider text in the port.
pub enum ExtractError {
    NotConfigured { slots: Vec<String> },
    KeyMissing { provider: String, slots: Vec<String> },
    StageUnavailable { role: Role, provider: Option<String> },
    Aborted,
    Provider(ProviderError),   // typed: rate_limit, auth, network, context, model_missing, background_off, other
    NeverSubmitted(Role),
    ChatDeletedMidRun,
}
```

**Traits (the seams):**

```rust
/// One submit-tool run. Model turns stream from Pi. Extra tools run in Rust.
#[async_trait::async_trait]   // (verify) or native async fn in traits
pub trait ModelRunner: Send + Sync {
    async fn submit<T: DeserializeOwned>(
        &self,
        spec: SubmitSpec<'_>,
        cancel: &CancellationToken,
        on_step: &mut (dyn FnMut(StepUsage) + Send),
    ) -> Result<T, ExtractError>;
}

pub struct SubmitSpec<'a> {
    pub role: Role,                       // extractor | auditor
    pub system: &'a str,
    pub prompt: String,
    pub submit_tool: ToolSpec,            // name + JSON Schema
    pub extra_tools: Vec<Box<dyn LocalTool>>, // find_candidates etc., executed in Rust
    pub heal: fn(serde_json::Value) -> serde_json::Value,
    pub validate: &'a (dyn Fn(&serde_json::Value) -> Option<String> + Sync), // problem string = error back
}

pub trait GraphStore: Send + Sync {
    fn read_nodes(&self) -> Result<Vec<GraphNode>, StoreError>;
    fn read_chains(&self) -> Result<Vec<GraphChain>, StoreError>;
    fn read_coverage(&self) -> Result<Vec<CoverageEntry>, StoreError>;
    fn read_checkpoints(&self) -> Result<Vec<SessionCheckpoint>, StoreError>;
    fn read_positions(&self) -> Result<BTreeMap<String, Position>, StoreError>;
    fn apply(&self, ops: &[LedgerOp]) -> Result<(), StoreError>;
}
```

**Concurrency primitives:**

- Replace `globalThis` registries with one `GraphRuntime` value owned by the app state (`Arc`). It holds `running: Mutex<HashMap<JobKey, RunningExtraction>>`, `in_flight: Mutex<HashSet<String>>`, `errors: Mutex<LruMap<String, String>>` (cap 200), and `audit_gate: Semaphore` with 1 permit.
- Audit gate: `tokio::sync::Semaphore` with one permit, acquired via `select!` against the job's `CancellationToken` so an abort while waiting leaves cleanly without consuming the permit. Note the TS chain delays an aborted waiter's release until its predecessor finishes (2.10) — a semaphore's cancelled waiter simply dequeues; FIFO order of the survivors is what parity tests should pin, not the deferred-release microtiming.
- Per-source batches: a sequential loop in one task. Sources run as separate tasks.
- Admission for model calls: keep the existing request admission seam from 02 and 03. Do not invent a second one here.

**Algorithms:**

- Fingerprint: must match ECMA `JSON.stringify([role, lines])` byte for byte (see R1). `serde_json::to_string` of a `[String, Vec<String>]` pair is a candidate — both escape only `"`, `\`, and controls with `\b\f\n\r\t` shortcuts and emit non-ASCII raw — but this needs golden-vector proof (control-char hex case, DEL, U+2028/2029 which JS does not escape) before trusting it. Two JS-only cases have no `String` equivalent: unpaired surrogates in chat text (serde_json rejects such escapes when *parsing* the chat file at all). See Q19.
- Token estimate: `utf16_len(s).div_ceil(4)`. Use `s.encode_utf16().count()`, not `chars().count()`.
- Node and chain ids: `n_` / `arg_` + 12 hex from 6 random bytes. Use an injected `IdSource` so tests can fix ids.
- `src_` id: `"src_" + hex(sha256(path.as_bytes()))[..12]`.
- Chain key: sort premises as code-unit strings (ids are ASCII, so byte order is the same), join with `+`, add `>` and conclusion.
- Simplification: same greedy rule. The tie-break uses `localeCompare` today. Choose one (see open question Q6).
- BM25: same constants. Use `f64::ln`. JS `Math.log` may differ in the last bit *(verify)*. Tests should allow a tolerance on scores, and tie order must stay the same.
- Force layout: port d3-force 3.0.0 + d3-quadtree semantics exactly (2.19): literal `alphaDecay = 0.0228` as passed by the app; velocity retention `1 − 0.4 = 0.6` (d3 setter inversion — a naive "decay 0.4" port drifts); many-body `theta² = 0.81`, `distanceMin² = 1`, integer-extent doubling quadtree cover, `visitAfter` accumulation / preorder `visit` application; link predicted positions + shared-LCG jiggle consumption (seed 1) at exactly the JS call sites. Custom forces (anchor re-blend after each tick, mode-projected gravity/cluster pull, depth anchor) are direct ports. Seeds: FNV-1a over UTF-16 code units + mulberry32, iterated as `id.encode_utf16()`.
- Depth: iterative Tarjan SCC condensation, then longest path. Same as `inferenceDepths`.

### 3.3 Storage plan

- Keep every file name, JSON shape, and JSONL line shape. Existing user data directories must load unchanged. The Rust reader must accept what the TypeScript writer wrote, including extra fields it does not know.
- Keep `format.json` semantics exactly (see 2.13). Lazy write, refuse newer, treat corrupt as v1.
- Atomic rewrite: temp file beside target, fsync temp, rename, remove leftover temps. Matches `writeFileAtomicSync`.
- Appends: `OpenOptions::append`, one `write_all` of `json + "\n"`. Keep the same no-fsync choice unless the owner wants more.
- JSON side files: `serde_json` with `preserve_order` if byte-stable rewrites matter *(verify feature name)*.

### 3.4 Pi boundary for extraction

- Per the fixed decision, Pi runs in the Node sidecar (`sidecar/pi-host/`) over NDJSON JSON-RPC on stdio; Pi owns the Agent loop and provider streaming, all LearnHarness logic (tools, hooks policy, persistence, jobs, graph) lives in Rust (`07-architecture.md`).
- The extraction needs: a model conversation with tools until a submit tool call validates; per-step usage; a `provider:model` stamp; a clean abort. The loop itself stays in Pi — including the *absence* of a turn cap (the sidecar must not impose one; validation errors ride back as tool results so the model retries inside its loop, `shouldStop` on the first non-error submit result).
- The submit tool's execute seam (fill ??-fill, anchor/chain validation, error-back strings) and the extra tools (`find_candidates`, `list_*`) run in Rust: the sidecar forwards each tool call to Rust and returns the result. The protocol therefore needs tool-call request-response, not only model-output streaming — and the heal shims (`healStringifiedArrays` for `propositions`/`chains` only, then `healEncodedArguments`; `healToolRecord` on extra tools) run in Rust at the prepare-arguments seam, before validation. They are part of parity.
- Worker-request admission (default 8) wraps each model *request stream* in TS (`worker-request-admission.ts` around the stream function, permit released at stream end, before tool execution). In the sidecar split, Rust must grant/release per request at the protocol seam; the audit lock and per-source serial batches remain Rust-side.

### 3.5 Import and UI contract

- `axum` multipart with a body limit of 26 MiB (`DefaultBodyLimit`) *(verify API)*. Also count bytes while reading, to mirror `readBoundedFormData`.
- Keep the one-file-per-request client queue, the three-in-flight pool, and the per-file result shapes. These are the UI contract (06).
- Keep the response validation rules on the client side. They are small and they stop stale or truncated results from being applied.

### 3.6 Python skill

- Keep `skills/learnharness/` as Python, unchanged, as a standalone reader. It uses only the standard library and does not import app code.
- Align one behavior with the app: corrupt `format.json`. The app treats it as version 1. The skill raises (`_data.py:85-95` via `read_json`, `graph.py:load_graph`). Decide which one is right, then change the other (open question Q14).

---

## 4. Risks and hard parts

Ordered by impact on users.

| # | Risk | Why it matters | Mitigation |
|---|---|---|---|
| R1 | **Fingerprint parity.** `sha256(JSON.stringify(...))` over JS UTF-16 text. `tokens` uses UTF-16 length. | A different byte stream changes every fingerprint. Every existing chat becomes uncovered. Re-extraction costs money and creates duplicate nodes. | Golden vectors from the TS code (generated later, in a copy, not in the reference tree). Test escaping of quotes, backslashes, control characters, emoji. **Lone surrogates are the hard case:** a chat file can contain JSON escapes like `"\ud800"` that JS strings hold happily; Rust `String` cannot represent them and `serde_json` rejects the escape when parsing the chat record — so fingerprinting such a message needs a deliberate representation decision (Q19), not just an escaping tweak. Confirm `serde_json` escaping matches on all *valid* scalar content *(verify by golden vectors)*. |
| R2 | **Non-atomic multi-file writes.** Nodes, chains, coverage, positions, sources are separate files. | A crash after node appends and before coverage leaves nodes with uncovered messages. The next run creates new nodes. | Accept and document (as today), or add a write-ahead journal (format change, owner call Q4). |
| R3 | **Silent tolerance on corrupt side files.** `sources.json` corrupt gives `{}`. Next `upsertSource` or `appendSourceUsage` writes only what was read (`store/graph.ts:271-289`, `:292-296`). | A corrupt file can erase every notes record and usage log on the next write. | Port should refuse with an honest error (like source organization does), not overwrite. This changes behavior on purpose; get owner sign-off (Q3). |
| R4 | **Torn JSONL tail.** `appendFileSync` after a partial last line (no trailing newline) joins the new record to the torn text. *(verify on Node: append behavior after a partial write)* | The new record is silently lost. Readers skip the joined line. | Port: check the tail byte before appending, and insert `\n` if missing. Keeps readers working. |
| R5 | **No turn cap on extractor or auditor.** Pinned by test (`extraction.test.ts:2192`). Auditor loops through `find_candidates` continuations. | A stuck model can spend without bound until abort. | Owner decision (Q2). A cap changes behavior. |
| R6 | **Global 409 gates.** Any extraction run, including a `queued` row waiting for catalog hydration, blocks node and source deletion. | Users wait for unrelated runs. The queued row can wait a long time. | Keep for parity, or scope to affected sources (Q12). |
| R7 | **Positions commit replaces the whole map** (`commit-positions.ts:58`). A partial payload drops the rest. | Positions of unsent nodes disappear, then re-seed on a ring. | Merge payload into the existing map instead, or keep and document. |
| R8 | **Settle runs inside the global audit lock** and does up to 300 ticks of force layout per merge. | Latency grows with graph size. Blocks every other job's audit. | Run on a blocking thread. Still inside the lock (ordering matters). Measure before optimizing. |
| R9 | **Whole-ledger reads.** `getGraph`, `coverageOf`, and `graphSnapshot` read every line each time. `graphSnapshot` reads the sources file several times. | O(N) per batch and per fetch. Fine now, slow later. | Keep the pure core. Add a cache keyed on `graphRevision` in the store later. Not needed for parity. |
| R10 | **`simplifyChains` runs over the whole ledger on every merge** and can drop chains asserted by other chats (no provenance check). | Surprising for a user who deleted nothing. Cost grows with chain count. | Keep semantics (they are the owner's rule). Document. Consider incremental simplification later. |
| R11 | **Error classification by regex** on raw provider text (`formatExtractionError`). | Any wording change in a provider error changes the user message. | Port: classify typed errors from Pi. Keep message strings verbatim. |
| R12 | **Import decoding.** `TextDecoder()` is non-fatal, so invalid UTF-8 becomes U+FFFD silently. Zero-byte check misses some binary files and refuses some valid UTF-16. | Silent text corruption for non-UTF-8 notes. | Keep parity first. Consider a fatal decoder with a clear message (owner call). |
| R13 | **PDF magic at byte 0 only.** A PDF with leading junk is not a PDF. | It fails the zero-byte check and is refused as "not plain text". | Same as today. Mention in the UI copy if wanted. |
| R14 | **PDF engine and licensing.** Current Markdown heuristics depend on `pdfjs` text items with font sizes and positions. | A Rust engine must give equivalent glyph-level data. Some engines carry licenses that conflict with a public AGPL repo's plans. | See 4.6. Owner must pick the engine (Q9). |
| R15 | **Identity by path only.** Re-importing an edited file keeps the same `src_` id. Old nodes stay. | Duplicates are only reduced by the auditor. | Owner decision (Q8). |
| R16 | **Memory per import request.** Body is read fully into memory (26 MiB cap). Three client requests can be in flight. | Up to about 78 MiB of bodies in memory at once on a 2-core laptop. | Stream to a temp file if the cap stays. |
| R17 | **Stale docs and dead code.** `batchTag` and `teacherProseBlocks` are test-only. Some route docs mention removed events, observations, and edges. `chains.ts` comments say "follows-edges". `layout.ts` comments mention Louvain. | Porting from comments misleads. | Do not port dead helpers. Rewrite comments in the new specs (06 and 08 should know). |
| R18 | **Chains-view deletion order.** The graph is purged before the session is deleted (`server/source-deletion.ts:41` then `:45-48`). A failure after the purge leaves a session with no graph trace. | Partial state. Documented as "reported partial progress". | Reorder only with owner sign-off. Otherwise keep and test the failure path. |
| R19 | **Dedupe by provenance point**, but chain provenance has no message id (`messageId: ""`). | Coarse provenance for chains. The UI can only link to a session, not a message. | Keep. Owner may want message-level chain provenance later. |
| R20 | **Notes outcome mapping.** `failed` vs `partial` depends on fulfilled count. A zero-node fulfilled chunk plus a failed chunk is `partial`. | Easy to misread. Already tested. | Keep. |
| R21 | **Dead-chain positions are id sets, not objects.** `deleteSourcesTraces` computes `liveChainIds` from surviving lines' ids and `deadChainIds` as chain-line ids absent from that set (`graph-deletion.ts:226-231`); `deleteNodeTraces` does the same (`:332-333`). A surviving chain whose provenance was stripped keeps its `arg_` position (2.15). | None if ported by id set. (An earlier draft of this spec claimed an object-identity computation; the code is id-based — `tests/graph.test.ts:882-943` pins surviving stripped/shared chains keeping their positions.) | Port the id-set law. Q20a closed; no deviation. |
| R22 | **Deletion gates consult run *rows*, not the `inFlight` set.** `finishExtraction` deletes a job's row between batches while `inFlight` persists; the node/source gates check `extractionStatuses()` only (the folder route additionally settles its own chats). *(verify reachability of the between-jobs window — continuations are microtasks, so a DELETE handler would have to interleave exactly there.)* | In theory a deletion could land in the gap and a later batch could re-append (as creates — merge re-reads existing ids, so no dangling links). | Keep parity; consider gating on `inFlight` too as a deliberate deviation (Q20). |

### 4.6 PDF engine options (not checked)

| Option | Fit | Concern |
|---|---|---|
| PDFium through a Rust binding (for example `pdfium-render` *(verify)*) | Glyph and font-size data available. Mature renderer. | Ships a native library. License is permissive *(verify)*. |
| `lopdf` *(verify)* | Pure Rust parsing. | No layout or font-size extraction. Would need custom text layout. |
| MuPDF bindings *(verify)* | Good text data. | AGPL or commercial license *(verify)*. Owner must decide. |

---

## 5. Open questions for the owner

| # | Question | Why I could not decide |
|---|---|---|
| Q1 | Keep one knob for both the trigger threshold and the batch budget (`extractionChunkTokens`)? | Current behavior couples them. Splitting them is a product choice. |
| Q2 | Keep no turn cap on extractor and auditor (pinned by test), or add a cap with a typed error? | Cost safety vs current behavior. |
| Q3 | Corrupt `sources.json` or ledger side files: refuse with an error (safer) or skip and overwrite (current)? | Changes behavior. R3. |
| Q4 | Accept non-atomic multi-file writes, or add a journal (format change)? | R2. Affects "existing data loads unchanged". |
| Q5 | Keep JSONL and JSON files forever, or move to one store with an importer? | Owner priority 1 says formats must survive. A store change is a migration. |
| Q6 | Simplification tie-break: keep locale collation (`localeCompare`) or switch to code-unit order? | Locale collation is hard to reproduce exactly. Affects only exact ties (same `createdAt`, which is common within one merge). |
| Q7 | Keep d3-force as the only layout engine (positions continuity). Want a layered "depth" mode too? | The graph does not use dagre. `dagre-d3-es` is only in `components/plan-layout.ts` (the plan DAG, other section). |
| Q8 | Notes identity: keep path-only identity? When a file changes, should old nodes from the older version be retired? | Affects re-import and duplicates. R15. |
| Q9 | PDF engine and license. Is OCR still out of scope? | R14, 4.6. |
| Q10 | Limits: keep 25 MiB per file and per request, and 1000 PDF pages? | Product limits. |
| Q11 | Manual extraction (`POST .../coverage/extract`) ignores `graph.enabled`. Keep? | Current behavior. |
| Q12 | Keep the global 409 gate on deletion while any run exists (R6)? | Safety vs waiting. |
| Q13 | Chains-view deletion always purges the graph, even when sessions are kept. Keep? | Current behavior, documented. |
| Q14 | Corrupt `format.json`: app says version 1, skill raises. Which one wins? | Cross-tool consistency. |
| Q15 | Import cancellation: none today. Add one? | UX. The port would need an abort path through PDF conversion. |
| Q16 | Keep render settings on the server, and camera and folder filter on the device? | Matches owner doc. Confirm for the port. |
| Q17 | Keep the coverage fingerprint as `sha256(JSON)` forever? Any change forces a re-extraction of all chats. | R1. |
| Q18 | Chain provenance stays chat-level (no message id)? | R19. |
| Q19 | Chat records containing unpaired-surrogate escapes: how should the Rust chat reader represent them (lossy replacement? byte-preserving custom parse?) so coverage fingerprints still match? | Rust `String` cannot hold them and `serde_json` rejects the escape (R1). Any choice changes behavior for such (rare, corrupt-ish) records. |
| Q20 | (a) Stripped surviving chains and positions in source deletion — RESOLVED: TS computes dead chains by id set, so surviving stripped chains keep their position (`graph-deletion.ts:226-231`, `tests/graph.test.ts:882-943`; §2.15/R21 corrected). (b) Do deletion gates ignore the `inFlight` set between batch jobs (R22)? | (a) needed no owner call. (b) is an exactness-vs-correctness call needing a parity-deviation entry if fixed. |

---

## 6. Parity tests

### 6.1 Existing tests in `learnharness/tests/` that cover this area

Counts are `it(` or `test(` lines found by grep. They are approximate: `it.each` and nested cases are not counted. I read the titles of `extraction.test.ts` and `coverage.test.ts`. The rest are named, not read in full *(verify)*.

| File | Lines | Tests (grep) | Covers |
|---|---|---|---|
| `extraction.test.ts` | 2974 | 79 | Pipeline end to end, prompt bytes, anchors, chain law, digest, serialized audit and abort, notes chunking and outcomes, usage persistence, refusals, error classes, turn-cap pin, simplification rules |
| `coverage.test.ts` | 252 | 15 | Fingerprints, invisibility, batching, budget edge cases, `batchTag` (dead) |
| `extraction-triggers-and-routes.test.ts` | 168 | 4 | Manual route 400/404/practice, 503 refusals, catalog refresh, chunk config, single-flight, per-batch checkpoints |
| `graph.test.ts` | 1247 | 31 | Merge, derive, snapshot *(verify)* |
| `graph-tools.test.ts` | 281 | 14 | Prober and auditor tools *(verify)* |
| `graph-context.test.ts` | 154 | 9 | Graph context *(verify)* |
| `proposition-candidates.test.ts` | 135 | 14 | BM25, paging, hints, aliases |
| `clusters.test.ts` | 26 | 2 | Min cluster size |
| `session-clusters.test.ts` | 355 | 18 | Birth partition, imp cluster key, deletion self-healing *(verify)* |
| `layout.test.ts` | 490 | 22 | Layout engine, depth, settle *(verify)* |
| `commit-positions.test.ts` | 111 | 4 | Positions commit |
| `render-settings.test.ts` | 361 | 24 | Sanitizer, ladders |
| `render-settings.test.tsx` | 467 | 34 | UI of render settings (data part only) |
| `graph-canvas.test.ts` | 432 | 38 | Canvas (UI; data parts only) |
| `chain-navigation.test.ts` | 52 | 7 | Chain selection |
| `source-organization.test.ts` | 97 | 9 | Organization ops and parse |
| `source-organization-route.test.ts` | 107 | 7 | Source organization routes |
| `source-deletion-route.test.ts` | 188 | 11 | Source deletion routes |
| `folder-deletion-route.test.ts` | 143 | 7 | Folder deletion routes |
| `delete-node-dialog.test.tsx` | 129 | 7 | Node deletion UI (data part) |
| `store-delete-leftovers.test.ts` | 70 | 5 | Atomic rewrite leftovers |
| `source-access.test.ts` | 382 | 20 | Source access *(verify)* |
| `source-selection.test.ts` | 39 | 3 | Source selection |
| `notes-import-route.test.ts` | 302 | 14 | Import route: limits, PDF, extensions, multipart |
| `notes-import-queue.test.ts` | 222 | 16 | Client queue |
| `notes-import.test.tsx` | 193 | 11 | Import UI |
| `notes-import-paths.test.ts` | 291 | 6 | Path rules |
| `pdf-markdown.test.ts`, `pdf-conversion-cancellation.test.ts`, `pdf-path-check.test.ts`, `pdf-reader.test.ts`, `pdf-ops.test.ts` | | | PDF conversion and cancellation |
| `render-extraction-coverage.test.tsx` | 469 | 22 | Coverage ring (data part only) |
| `send-to-user.test.ts` | *(verify lines)* | 25 | `send_to_user` selection: failed/aborted output calls dropped, text kept (`teacherProseBlocks`/`transcriptView` golden strings) |
| `graph-rename-labels.test.ts` | *(verify lines)* | *(verify)* | Placement rename labels flowing into the graph snapshot |
| `render-source-folders.test.tsx`, `source-tree-drag.test.tsx`, `source-name-ui.test.tsx`, `source-directory-ui.test.tsx`, `source-deletion-ui.test.tsx` | | | Source folder UI (data part) |
| `tests/skills/test_graph.py` | | 20 | Python skill graph reader |
| `tests/skills/test_sessions.py` | | 17 | Python skill session reader |
| `tests/skills/test_skill.py` | | 5 | Skill contract |
| `tests/skills/test_data_helpers.py` | | 19 | Skill data helpers |

### 6.2 New black-box tests the port needs

Each is a test on the Rust side that reads fixtures. Fixtures are synthetic. Do not use a real user data folder. Generate golden values from the TypeScript code in a separate copy, not in the reference tree.

| Test | What it proves |
|---|---|
| Fingerprint golden vectors | Same hashes as `coverage.ts` for at least 50 messages: quotes, backslashes, control chars, emoji, CJK, combining marks, empty and whitespace-only text. |
| Token golden vectors | `tokens` equals `ceil(utf16_len / 4)` for the same vectors. |
| Ledger round trip | Read each JSONL and JSON side file from a fixture, write it back, and compare parsed values. Unknown extra fields survive. |
| Format stamp matrix | Missing, corrupt, `1`, `2`, `1.5`, `"1"`. Read and write behavior matches 2.13. |
| Torn tail | Partial last line, then an append. The new record must be readable (R4). |
| Merge golden | Given ledgers, findings, and verdicts, with fixed id source, the output ops equal the TS output. Covers link append, new node, chain dedupe, cross-chat key reuse, unknown endpoint, premise equals conclusion. |
| Simplify property | For random chain sets: no kept chain is redundant by rule 1 or 2. Same output as TS for the golden set. |
| Batch golden | `batch_runs` output equals TS for budgets 500, 4096, and a single over-budget message. |
| Deletion matrix | `preserve-graph` vs `delete-nodes` across shared nodes, aliases, link lines, chains, positions. Idempotent second run. |
| Node and argument death | Node id, arg id, unknown id (404), shared node survives. |
| Source organization ops | Create, rename, move with cycle refusal, delete non-empty refused, `importPath` reuse, invalid file refused without overwrite. |
| Status and route codes | Every row of 2.4, 2.15, 2.20, using a fake `ModelRunner` that can fail on demand. |
| Audit gate | FIFO order across three jobs. Abort while waiting: no audit call, later job still runs. Single-flight 409. |
| Chat deleted mid-run | No merge, no coverage, usage not written. |
| Notes outcomes | completed, partial, aborted, failed, busy, each from a scripted chunk sequence. |
| Import matrix | Four extension cases, PDF magic at offset 0 vs elsewhere, zero byte at index 8191 (refused) vs 8192 (not checked), exactly 25 MiB file, 26 MiB body, bad path variants, hidden folder entries (client). |
| PDF fixtures | Text PDF, image-only pages, over 1000 pages, encrypted, truncated. Output Markdown matches the TS port within an agreed diff. |
| Layout determinism | Same input gives same positions within 1e-9 across runs. Depth anchoring on a cyclic graph. Settle absorbs new nodes. Commit clamps to `±1e6`. Cross-check against TS positions for a seeded graph: agree on a tolerance (JS vs Rust `sin`/`cos`/`atan2`/`hypot` last-bit differences feed back through warm-start anchors — decide the tolerance deliberately, bit-identical is unlikely). |
| Deletion traps | Dead-chain position prune is by id set: surviving stripped/shared chains keep their `arg_` positions, fully-dead chains lose theirs (R21); between-batch deletion window (R22). |
| Digest and anchors | `sourceDigest` text equals TS for a seeded graph. Anchors from another batch are refused. |
| Skill parity | The Python skill tests run unchanged against the same fixtures. |

---

## 7. Summary of findings for the lead

- The pipeline is: coverage diff, batch, extract, lock, audit, deterministic merge, simplify, checkpoint, settle. Each stage is pure or behind one seam. That maps well to Rust crates.
- The fingerprint must stay byte-identical to `sha256(JSON.stringify)` with UTF-16 token counts. This is the most important parity item.
- Several behaviors are deliberate but dangerous: no turn cap (pinned by test), corrupt-file tolerance that can wipe notes records (R3), and non-atomic writes.
- The read-only skill stays Python. Its format-stamp behavior differs from the app and must be aligned.
- Layout is d3-force, not dagre. Port the force set for position continuity. A layered depth mode is optional.
- Owner decisions needed: Q2, Q3, Q4, Q6, Q8, Q9, Q14, Q17, Q19, Q20.

---

## Review log (Tinsel Alpha Free — opencode/tinsel-alpha-free)

Fact-checked against `docs/architecture.md`, `extraction.ts`, `coverage.ts`, `graph.ts`, `chains.ts`, `clusters.ts`, `layout.ts`, `layout-settle.ts`, `store/graph.ts`, `store/graph-format.ts`, `server/graph.ts`, `server/source-deletion.ts`, `server/source-organization.ts`, all `app/api/graph/**` routes, `components/notes-import.tsx`, `tools/graph.ts`, plus the supporting files those cite (native-messages, proposition-candidates, session-clusters, graph-deletion, settings/settings-body/settings-resolution, pdf-ops/pdf-markdown, question-core, value-debris, commit-positions, render-settings + stores, bounded-form-data, notes-import queue/limits, submit-agent). d3-force 3.0.0 internals verified against the published package source (unpkg, no project content sent).

### Corrections (old → new, with source)

1. **Fingerprint serialization** — "sha256 hex of JSON.stringify([role, viewLines])" → exact ECMA byte stream (no spaces, missing role → `null`, UTF-8 hash input, JS escape set), tokens counted on joined *view lines including prefixes* (`coverage.ts:46,68-81`, `native-messages.ts:169-180`).
2. **Batch flush condition** — added strict `>` (exact fit stays) and `coverageOf` invisible-slot rule (`coverage.ts:134,171`).
3. **Trigger** — threshold is `uncoveredTokens < chunkTokens → return` (fires at `>=`); `ExtractionStageUnavailableError` is *error-logged, not skipped* (only Models/Key skip); `runExtraction` wrapper returns zero stats for already-running/nothing/cancelled and throws only for not-found (`turn-service.ts:109-135`, `extraction.ts:1440-1449`). Added shared worker-request admission (default 8) as an extraction contract.
4. **Chunk-tokens floor** — "sanitizer clamps stored values up to 500" → finite `>0` only, `max(500, floor)`; `<=0`/non-finite dropped → default 4096. PUT status resolved: **400** with exact messages (`settings.ts:900-903`, `settings-body.ts:389-403`, `app/api/settings/[section]/route.ts`).
5. **`refuseIfStagesUnready` order** — single order → two branches (with `stageProvider`: config→key→engine; without: engine→config→key); both roles map to slot `"cheap"`; exact envelope shapes added (`extraction.ts:927-993`, `settings.ts:111-199,329-339`).
6. **Batch merge** — one shared `foldedAt` per batch; settle-throw asymmetry (chat batch counted failed after checkpointing; notes captures stats pre-settle); usage entry shape/defaults; aggregate resolves despite partial failures (`extraction.ts:1185-1208,1316-1322,1337-1349`, `:1573-1589`).
7. **Extractor prompt** — section list → exact template including `selection + " " + standalone` join and single `\n` after goal; digest header line and two-space chain format restored (`extraction.ts:433-461,473-489`).
8. **Submit validation order** — anchors before chain laws; endpoint-unknown before self-premise; anchor lookup uses the *untrimmed* id. `healStringifiedArrays` covers only `propositions`/`chains` keys (not `links`) (`extraction.ts:315-350,517`, `submit-agent.ts:32-44`).
9. **BM25** — `avgLen` is over all *texts*; best-text tie keeps the earlier text (drives `matchedAlias`); `sessions` field in candidates; search snapshot built once inside the lock. Auditor input prompt prefix + `initialCandidates` shape made exact (`proposition-candidates.ts:76-122`, `tools/graph.ts:114-160`, `extraction.ts:1152-1165`).
10. **Merger (full rewrite of 2.9)** — added: duplicate links last-wins; single `now` per merge; new ids join `existingIds` immediately; duplicate submitted proposition skipped entirely; chain pre-pass (`idOfKey` first-wins, `assertedByChat` messageId-blind); merged-append updates both sets; appended premises keep resolved order (sorting is key-only); reuse appends count in `stats.chains`. Simplification: first-line representative per key, ancestry over the full pre-simplification set with memo/visiting semantics, `droppedChains` = *line* difference, no rewrite when zero. Checkpoint write order pinned (`graph.ts:149-383`).
11. **Audit lock** — "link still releases" → release deferred via `prev.then(release, release)`; aborted waiter keeps its FIFO slot until predecessor finishes (`extraction.ts:1062-1091`).
12. **Notes chunking** — generic greedy → literal loop quirks (`\r` retained, leading blanks lost, trailing whitespace tail dropped, zero chunks still admitted+upserted+completed); preparation-failure wrapping; notes-only abort-wrap after cleanup; `mergedStats` pre-settle (`extraction.ts:1465-1480,1593-1602,1652-1655`).
13. **Error classification** — "and similar" placeholders → exact regex lists in precedence order (`extraction.ts:745-775`).
14. **Store/format stamp** — stamp bytes are tab-pretty JSON + `"\n"`; integer `<=1` (incl. 0/negative) passes, non-integer → v1; `ensureGraphFormat` callers enumerated (not `rewriteLedgers`/`writePositionMap`); `rewriteLedgers` follows caller literal order with per-file leftover-temp removal; `deleteSources` no-write when nothing removed (`graph-format.ts:27-61`, `store/graph.ts:54-58,178-233,261-296`, `atomic-write.ts:41-83`).
15. **Read model** — `getGraph` first-line alias duplicates survive; imp-cluster tie returns the chain's own birth *even if not a winner*; session-index null-date sort via `?? ""` + `localeCompare` (`graph.ts:406-442,669-674`, `session-clusters.ts:73-104`).
16. **Deletion** — stats are line counts; untouched/preserve paths avoid rewrites (mtime semantics); dead-chain position prune is by id set — surviving stripped chains keep their positions (new R21; corrected against `graph-deletion.ts:226-231`) (`graph-deletion.ts:101-243`).
17. **Import** — queue classification order and `extensionLabel` rule; client response validation field rules completed; results in completion order; `sources-changed` per file; stage-unavailable per-file shape (generic `failed`, no code); server pool vs client parallelism clarified (`notes-import-queue.ts:69-88`, `notes-import.tsx:31-65`, `import/route.ts:84-142`).
18. **Source organization** — store read/write semantics (ENOENT→empty, write validates+asserts+ensures+emits); `rename-source` preserves `folderId` via spread order; names trimmed at parse; `missing` ids are movable sources (`store/source-organization.ts`, `core/source-organization.ts:92-135`, `server/source-organization.ts:29-68`). `sourceFileLabel` defined.
19. **Agent tools** — prober `list_sessions` *does* include dates (draft implied names/counts only); practice targets normalize in `prepareArguments` (`resolve ?? original`, empty healed away) and validate against **raw node lines** (`tools/graph.ts:43-81`, `tools/practice.ts:90-133`, `chat-handler.ts:762`).
20. **Layout (priority 3)** — `alphaDecay` is the literal `0.0228` in app code; **`velocityDecay` 0.4 passed → retention 0.6** (d3 setter inversion — the draft's "velocity decay 0.4" would have drifted positions); many-body `theta²=0.81`, `distanceMin²=1`; link iterations=1, predicted positions, bias/degree counting; shared deterministic LCG jiggle (seed 1) consumption points; tick order alpha→forces→integrate; force registration order; FNV-1a over UTF-16 code units + mulberry32 constants; sequential orphan-anchor mutation during seeding; settle passes *no* depthAnchor. Sources: `layout.ts:220-511,536-720`, `question-core.ts:600-614`, d3-force@3.0.0 `simulation.js`/`link.js`/`manyBody.js`/`lcg.js`.
21. **Render settings** — full region/physics defaults tabled; ladders apply *only* to non-physics knobs (physics clamps, incl. added `depthStrength [0.2,3.2]`, `depthBaseRadius [55,880]`); legacy `sizeUnits` reset fields; bitmap option set (`render-settings.ts:79-113,158-272,320-328`).
22. **HTTP surface** — render-settings GET/PUT return the bare object/`null` (route doc's `{settings}` wrapper is stale); `/api/graph` and `/costs` have no in-route error handling; costs folds chats+sources only, no naming channel in code (`store/render-settings.ts:20-41`, `server/graph.ts:34-48`).
23. **Rust design alignment** — draft crate names (`lh-graph-core` etc.) replaced with the fixed crate law (`lh-core`/`lh-store`/`lh-agent`/`lh-server`/`lh-http`, GPUI in `lh-app`); §3.4 rewritten to the fixed sidecar decision (Pi owns loop incl. no-cap, Rust owns submit execute/validation/tools/heals, per-request admission at the protocol seam); merge ops-order caveat added; semaphore abort semantics noted.

### Additions

- **2.12 coverage read surface** (`sessionCoverage` in `GET /api/chats/[id]`): `totalMessages` counts invisible messages too; `running` from `inFlight` OR rows; `lastFoldedAt` lexicographic max.
- **2.21 Python skill inventory**: `load_graph` merge parity, warned-vs-silent line skipping, and the precise stamp-divergence matrix (corrupt/fractional/float/≤0 cases).
- **§2.19 force/tick-order paragraph** and **exact `seededRandom`** algorithm — required so a Rust port produces stable positions for existing users.
- **R21/R22 + Q19/Q20**: dead-chain position prune by id set (surviving stripped chains keep their positions); deletion gates vs `inFlight` between-batch window; lone-surrogate chat records (Rust `String`/`serde_json` cannot represent them); replicate-or-fix decisions.
- **§6 tests**: `send-to-user.test.ts` (25 tests) and `graph-rename-labels.test.ts` rows; layout cross-implementation tolerance note; deletion-traps test row.
- Worker-request admission (default 8, per-request-stream) recorded as extraction behavior in 2.2.

### *(verify)* marks resolved

- Settings PUT status for `extractionChunkTokens < 500` → **400** (was "status code not checked").
- d3-force defaults → resolved from published d3-force@3.0.0 source: `alphaDecay` literal in app code, velocity inversion, `theta²=0.81`, `distanceMin²=1`, LCG seed 1. (App code sets `alphaDecay`/`velocityDecay` explicitly; the library defaults for `theta`/`distanceMin` come from `manyBody.js`.)
- Test counts spot-checked by grep for 20 files — draft counts matched exactly; `send-to-user.test.ts` count is 25.
- `render-settings.json` location → `graph/render-settings.json` (route comment is stale, config is truth).

### Still wrong or unsettled (could not settle here)

- *(verify)* `TextDecoder()` BOM handling vs Rust lossy conversion for import decoding (R12) — needs a runtime check against Node's WHATWG decoder; also WHATWG maximal-subpart grouping vs `from_utf8_lossy` on invalid sequences.
- *(verify)* Reachability of the R22 between-batch deletion window (microtask interleaving) — needs a targeted TS test, not source reading alone.
- *(verify)* Framework status when `GET /api/graph` throws (format stamp / corrupt org) — assumed Next 500; not exercised.
- *(verify)* `serde_json` escaping equality with `JSON.stringify` on all scalar content (DEl, U+2028/2029, control hex case) — needs golden vectors from the TS side.
- *(verify)* JS `localeCompare` default locale in the target runtime (simplification tie-break, Q6) and JS-vs-Rust `toLowerCase` edge cases in BM25 tokenization — pinned-locale decision needed (Q6).
- PDF-markdown heuristics (§2.16) were checked at the outcome level (`convertPdf` kinds, `joinPages` format, image-only detection via operator list) but the glyph/block heuristics in `pdf-markdown.ts` were not re-derived line by line — the Rust engine choice (Q9) dominates that risk anyway.
- `graph-rename-labels.test.ts` line/test counts left *(verify)* (file exists; contents not read in this pass).
