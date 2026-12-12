// Request-cause classification + the continuation fold, sidecar port.
// parity: learnharness/src/core/native-messages.ts
//   nativeInputCause :986-1010, needsContinuation :1065-1109,
//   probeHandoffOwed :1054-1063, endsInQuestionRecovery :975-980,
//   probeDoneResultIds :900-918, questionCallsOf :863-882 (subset),
//   QUESTION_TOOLS core/pending.ts:53-59.
// Canonical typed port: crates/lh-core/src/messages.rs (already ported
// and tested Rust-side). The cycle's `prepare()` (subscription-cycle.mjs)
// consumes only learner/automatic flags; every approximation below is
// in the fail-closed direction for foreground grants ("a
// missing/unrecognized id never grants foreground",
// teacher-agent.ts:418) and is listed here, not hidden:
//
// DEFERRED plugin-authority branches (S2b decision, 09 Dec 2026:
// injectable seams preserved — spike §4 S2 leaves this subset to the
// S2c consumer batch and §5 assigns no JS completion here, so the
// smaller route wins: subscription-cycle.mjs already exposes
// `classify` / `needsContinuation` seams for lh-core substitution,
// and no TypeBox dependency is invented in the sidecar. Completing
// the JS snapshot/schema port is an S2c decision point, not S2b.):
// TS resolves plugin-question answers/cancellations against saved
// `lhQuestions` snapshots with full JSON-Schema validation
// (core/plugin-questions.ts, typebox `checkPluginSchema`). That
// machinery is not ported here. Instead:
//   - a shape-readable plugin-question answer classifies
//     "unrecognizable" (TS: "learner" only when it matches a posed
//     saved occurrence; otherwise also "unrecognizable");
//   - a shape-readable plugin-question cancellation classifies
//     "neutral" (exact TS result without a snapshot), using the
//     snapshot-free shape rules of readCancellation;
//   - needsContinuation treats any unresolved lhQuestions-annotated
//     call as blocking (TS blocks only on answerable/unreadable) and
//     matches plugin results by occurrence identity without snapshot
//     validation; the plugin-problem pose branch of TS's
//     `posedProblem` check (pluginProblemForCall) is not ported —
//     only the builtin `problem` tool leg is exact;
//   - questionCallsOf's parseQuestionInput schema/refinement leg
//     (core/tool-parts.ts) is approximated as "arguments is a JSON
//     object", so schema-invalid question calls read "answerable"
//     here where TS reads "malformed" (recovery-branch impact is
//     fail-closed: no learner grant).
// All non-plugin branches are exact ports.

const QUESTION_TOOLS = ["quiz", "probe", "ask_user_question", "explain", "recall"];
export { QUESTION_TOOLS };

const PRACTICE_PROBLEM_TOOL = "problem"; // native-messages.ts:305

const isRecord = (v) => v !== null && typeof v === "object" && !Array.isArray(v);
const own = (obj, key) => Object.prototype.hasOwnProperty.call(obj, key);
const text = (v) => typeof v === "string" && v.trim().length > 0;

function isSideQuestionMarker(m) {
	if (!m || typeof m !== "object" || m.role !== "custom") return false;
	return m.customType === "side-question" || m.customType === "side-question-told";
}

/** parity: native-messages.ts:145-149 — trailing side-question markers
 * carry no model-facing exchange for cause/continuation folds. */
export function tailIgnoringSideQuestions(messages) {
	let end = messages.length;
	while (end > 0 && isSideQuestionMarker(messages[end - 1])) end--;
	return end === messages.length ? messages : messages.slice(0, end);
}

const LOCAL_ID = /^[A-Za-z0-9_-]{1,128}$/;
const PLUGIN_ID = /^[a-z0-9]+(?:-[a-z0-9]+)*$/;
const versionOk = (v) => typeof v === "number" && Number.isSafeInteger(v) && v > 0;

function occurrenceOf(value) {
	if (!isRecord(value) || !text(value.messageId) || !Number.isSafeInteger(value.contentIndex) || value.contentIndex < 0 || !text(value.toolCallId) || !text(value.toolName)) return null;
	return { messageId: value.messageId, contentIndex: value.contentIndex, toolCallId: value.toolCallId, toolName: value.toolName };
}

function sameOccurrence(a, b) {
	return !!a && !!b && a.messageId === b.messageId && a.contentIndex === b.contentIndex && a.toolCallId === b.toolCallId && a.toolName === b.toolName;
}

/** Snapshot-free shape leg of plugin-questions.ts readCancellation:476-512. */
export function pluginCancellationReadable(details) {
	if (!isRecord(details) || details.kind !== "plugin-question-cancelled") return false;
	if (!["dismissed", "incompatible", "unreadable-protocol"].includes(details.reason)) return false;
	const occurrence = occurrenceOf(details.occurrence);
	if (!occurrence) return false;
	if (own(details, "questionId") ? !text(details.questionId) : details.reason === "incompatible") return false;
	return true;
}

/** Snapshot-free shape leg of plugin-questions.ts readAnswer:476-502.
 * The images leg is shape-checked only (record of arrays); full
 * submission-image validation is deferred with the plugin port. */
export function pluginAnswerReadable(details) {
	if (!isRecord(details) || details.kind !== "plugin-question") return false;
	if (!text(details.questionId) || typeof details.pluginId !== "string" || !PLUGIN_ID.test(details.pluginId)) return false;
	if (typeof details.typeId !== "string" || !LOCAL_ID.test(details.typeId) || !versionOk(details.contractVersion)) return false;
	if (!own(details, "answer") || !text(details.answeredAt) || !Number.isFinite(Date.parse(details.answeredAt))) return false;
	for (const key of ["thinking", "readingThinking"]) if (own(details, key) && typeof details[key] !== "string") return false;
	if (own(details, "images")) {
		const images = details.images;
		if (!isRecord(images)) return false;
		for (const [key, value] of Object.entries(images)) {
			if (!["answer", "thinking", "readingThinking"].includes(key) || !Array.isArray(value)) return false;
		}
	}
	if (own(details, "grading")) {
		const grading = details.grading;
		if (!isRecord(grading) || Object.keys(grading).length !== 1) return false;
		if (!own(grading, "result") && !(own(grading, "error") && typeof grading.error === "string")) return false;
	}
	return true;
}

/** toolCallIds answered by toolResults in `messages` (native-messages.ts
 * resultIdsFrom:621 — the answered set every scan below reads). */
function resultIdsFrom(messages) {
	const answered = new Set();
	for (const m of messages) {
		if (m && m.role === "toolResult" && typeof m.toolCallId === "string") answered.add(m.toolCallId);
	}
	return answered;
}

/** lhQuestions annotation presence at one content index, snapshot-free:
 * "absent" exactly when the message carries no lhQuestions own-index
 * entry (plugin-questions.ts readMessageAnnotation:465-475); any
 * present entry that cannot be validated reads present-but-unreadable
 * to the caller, never absent. */
function annotationPresent(message, contentIndex) {
	if (!message || typeof message !== "object" || !own(message, "lhQuestions")) return false;
	const map = message.lhQuestions;
	if (!isRecord(map)) return true; // malformed map: TS reads unreadable
	return own(map, String(contentIndex));
}

/** parity (subset): native-messages.ts:863-882 questionCallsOf — newest
 * assistant only, siblings in call order, plugin-annotated calls
 * excluded. Status leg: exact for failed/streaming; "malformed" via
 * stopReason/argumentsError and the approximate parse leg (see header). */
export function questionCallsOf(messages) {
	for (let mi = messages.length - 1; mi >= 0; mi--) {
		const assistant = messages[mi];
		if (!assistant || assistant.role !== "assistant" || !Array.isArray(assistant.content)) continue;
		const answered = resultIdsFrom(messages.slice(mi + 1));
		const calls = [];
		for (let contentIndex = 0; contentIndex < assistant.content.length; contentIndex++) {
			const block = assistant.content[contentIndex];
			if (!block || block.type !== "toolCall" || !QUESTION_TOOLS.includes(block.name) || answered.has(block.id)) continue;
			if (annotationPresent(assistant, contentIndex)) continue;
			const argsOk = block.arguments !== null && typeof block.arguments === "object" && !Array.isArray(block.arguments);
			const status =
				assistant.stopReason === "error" || assistant.stopReason === "aborted" ? "failed"
				: assistant.stopReason === "pending" ? "streaming"
				: assistant.stopReason === "length" || block.argumentsError || !argsOk ? "malformed"
				: "answerable";
			calls.push({ toolCallId: block.id, tool: block.name, messageId: assistant.id, contentIndex, status });
		}
		return calls; // never revive older calls, even when this message has none
	}
	return [];
}

/** parity: native-messages.ts:986-1010. Returns
 * "learner" | "automatic" | "neutral" | "unrecognizable". */
export function nativeInputCause(message, history) {
	if (!message || typeof message !== "object") return "unrecognizable";
	if (message.role === "user") return "learner";
	if (message.role === "system" || message.role === "assistant") return "neutral";
	if (message.role === "custom") {
		if (["probe-handoff", "subagent-steer", "subagent-abort"].includes(message.customType)) return "automatic";
		if (["practice-thinking", "plugin-problem-submission", "practice-next"].includes(message.customType)) return "learner";
		return ["graph-context", "plan-block", "problem-dismissed", "compaction", "side-question", "side-question-told"].includes(message.customType) ? "neutral" : "unrecognizable";
	}
	if (message.role === "toolResult") {
		const details = message.details;
		// Plugin branches: snapshot-free shape legs (see header deferral).
		if (pluginAnswerReadable(details)) return "unrecognizable";
		if (pluginCancellationReadable(details)) return "neutral";
		if (message.isError && isRecord(details) && details.questionRecovery === true) {
			const matched = questionCallsOf(history).some(
				(call) => call.status === "malformed" && call.toolCallId === message.toolCallId && call.tool === message.toolName,
			);
			return matched ? "learner" : "unrecognizable";
		}
		if (!QUESTION_TOOLS.includes(message.toolName) || message.isError || details == null || (isRecord(details) && details.dismissed)) return "neutral";
		const d = isRecord(details) ? details : {};
		if (!["quiz", "ask", "explain"].includes(d.kind ?? "") || typeof d.questionText !== "string" || typeof d.dontKnow !== "boolean" || !Array.isArray(d.answers) || typeof d.answeredAt !== "string") return "unrecognizable";
		const names = [];
		for (const m of history) {
			if (!m || m.role !== "assistant" || !Array.isArray(m.content)) continue;
			for (const b of m.content) {
				if (b && b.type === "toolCall" && typeof message.toolCallId === "string" && b.id === message.toolCallId) names.push(b.name);
			}
		}
		return names.length === 1 && names[0] === message.toolName ? "learner" : "unrecognizable";
	}
	return "unrecognizable";
}

/** parity: native-messages.ts:954-958 — a dismissed last result pauses
 * the fold (plugin-cancellation leg via the shape reader above). */
export function isDismissedResult(m) {
	if (!m || m.role !== "toolResult") return false;
	const details = m.details;
	return (isRecord(details) && details.dismissed === true) || pluginCancellationReadable(details);
}

/** parity: native-messages.ts:975-980. */
export function endsInQuestionRecovery(record) {
	const messages = tailIgnoringSideQuestions(record);
	const last = messages[messages.length - 1];
	const details = last && isRecord(last.details) ? last.details : null;
	return !!last && last.role === "toolResult" && !!last.isError && details?.questionRecovery === true &&
		questionCallsOf(messages).some((call) => call.status === "malformed" && call.toolCallId === last.toolCallId && call.tool === last.toolName);
}

/** parity: native-messages.ts:900-918. */
export function probeDoneResultIds(messages) {
	const calls = new Set();
	const results = new Set();
	for (const m of messages) {
		if (!m || typeof m !== "object") continue;
		if (m.role === "assistant") {
			if (m.stopReason === "error" || m.stopReason === "aborted" || !Array.isArray(m.content)) continue;
			for (const block of m.content) {
				if (block && block.type === "toolCall" && block.name === "probe_done") calls.add(block.id);
			}
		} else if (
			m.role === "toolResult" && m.toolName === "probe_done" &&
			calls.has(m.toolCallId) && !m.isError &&
			(isRecord(m.details) ? m.details.ok : undefined) !== false
		) {
			results.add(m.id);
		}
	}
	return results;
}

/** parity: native-messages.ts:1044-1049. */
function trailingToolResultStart(messages) {
	if (!messages.length || messages[messages.length - 1]?.role !== "toolResult") return undefined;
	let start = messages.length - 1;
	while (start > 0 && messages[start - 1]?.role === "toolResult") start--;
	return start;
}

/** parity: native-messages.ts:1054-1063. */
export function probeHandoffOwed(record) {
	const messages = tailIgnoringSideQuestions(record);
	const start = trailingToolResultStart(messages);
	if (start === undefined || start === 0 || messages[start - 1]?.role !== "assistant") return false;
	const concludedIds = probeDoneResultIds(messages.slice(start - 1));
	if (!concludedIds.size) return false;
	let concludedAt = -1;
	for (let i = messages.length - 1; i >= 0; i--) {
		if (concludedIds.has(messages[i].id)) { concludedAt = i; break; }
	}
	if (concludedAt < 0) return false;
	for (let index = concludedAt + 1; index < messages.length; index++) {
		if (nativeInputCause(messages[index], messages.slice(0, index)) === "learner") return false;
	}
	return true;
}

// ─── plugin-question approximation legs for needsContinuation ─────────
// Snapshot-free substitutes for pluginQuestionCallsOf /
// pluginQuestionResultMatches (native-messages.ts:754-802). An
// annotated call counts as resolved only by a later non-error
// toolResult with matching ids and an lhQuestionOccurrence equal to
// the call's occurrence — the identity leg of TS's match, without
// snapshot/schema validation of the answer itself.

function pluginResultMatchesApprox(result, occurrence) {
	if (!result || result.role !== "toolResult" || result.isError) return false;
	if (result.toolCallId !== occurrence.toolCallId || result.toolName !== occurrence.toolName) return false;
	if (pluginCancellationReadable(result.details)) {
		const cancelled = occurrenceOf(result.details.occurrence);
		return sameOccurrence(cancelled, occurrence);
	}
	return sameOccurrence(occurrenceOf(result.lhQuestionOccurrence), occurrence) && pluginAnswerReadable(result.details);
}

function hasUnresolvedPluginCall(messages) {
	for (let mi = 0; mi < messages.length; mi++) {
		const message = messages[mi];
		if (!message || message.role !== "assistant" || !Array.isArray(message.content)) continue;
		for (let contentIndex = 0; contentIndex < message.content.length; contentIndex++) {
			const block = message.content[contentIndex];
			if (!block || block.type !== "toolCall") continue;
			if (!annotationPresent(message, contentIndex)) continue;
			const occurrence = { messageId: message.id, contentIndex, toolCallId: block.id, toolName: block.name };
			const resolved = messages.slice(mi + 1).some((result) => pluginResultMatchesApprox(result, occurrence));
			if (!resolved) return true;
		}
	}
	return false;
}

function pluginCallAnswered(assistant, contentIndex, block, laterResults) {
	if (!annotationPresent(assistant, contentIndex)) return null; // absent/attempt leg: caller uses answered ids
	const occurrence = { messageId: assistant.id, contentIndex, toolCallId: block.id, toolName: block.name };
	return laterResults.some((result) => pluginResultMatchesApprox(result, occurrence));
}

/** parity (subset): native-messages.ts:1065-1109. Exact for ordinary
 * tool chains, dismissals, recovery tails and probe handoffs; plugin
 * legs per the header deferral. */
export function needsContinuation(record) {
	const messages = tailIgnoringSideQuestions(record);
	if (hasUnresolvedPluginCall(messages)) return false;
	const start = trailingToolResultStart(messages);
	if (start === undefined) return false;
	if (isDismissedResult(messages[messages.length - 1]) || endsInQuestionRecovery(messages)) return false;
	const owner = messages[start - 1];
	if (!owner || owner.role !== "assistant") return false;
	const content = owner.content;
	if (!Array.isArray(content)) return false;
	const results = messages.slice(start);
	if (probeHandoffOwed(messages)) return false;
	// Builtin pose leg exact; TS's pluginProblemForCall leg deferred.
	const posedProblem = results.some((m) => !m.isError && m.toolName === PRACTICE_PROBLEM_TOOL && m.details == null);
	if (posedProblem) return false;
	const answered = new Set(results.map((m) => m.toolCallId));
	const calls = content.filter((b) => b && b.type === "toolCall" && typeof b.id === "string");
	return calls.length > 0 && calls.every((b) => {
		const contentIndex = content.indexOf(b);
		const pluginAnswered = pluginCallAnswered(owner, contentIndex, b, results);
		return pluginAnswered === null ? answered.has(b.id) : pluginAnswered;
	});
}
