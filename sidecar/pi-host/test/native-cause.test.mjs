// nativeInputCause / needsContinuation parity tests (S2a subset).
// Oracle: learnharness/src/core/native-messages.ts:986-1109 and the
// cause-reconstruction cases in tests/chatgpt-request-cycle.test.ts:227-243.
// Plugin-authority branches assert the documented S2a approximations
// (native-cause.mjs header) — they are pinned as approximations, not
// silently-better behavior.
import { test } from "node:test";
import assert from "node:assert/strict";
import { nativeInputCause, needsContinuation, probeHandoffOwed } from "../src/native-cause.mjs";

const user = (id) => ({ id, role: "user", content: "hi", timestamp: 1 });
const custom = (id, customType) => ({ id, role: "custom", customType, content: "x", timestamp: 2 });
const assistant = (id, content, stopReason = "toolUse") => ({ id, role: "assistant", api: "openai-responses", provider: "chatgpt", model: "gpt-5", content, stopReason, timestamp: 3, usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } } });
const toolResult = (id, toolCallId, toolName, extras = {}) => ({ id, role: "toolResult", toolCallId, toolName, content: [{ type: "text", text: "r" }], isError: false, timestamp: 4, ...extras });
const call = (id, name, args = {}) => ({ type: "toolCall", id, name, arguments: args });

test("cause: user is learner; system/assistant neutral; custom lists exact", () => {
	assert.equal(nativeInputCause(user("u"), []), "learner");
	assert.equal(nativeInputCause(assistant("a", []), []), "neutral");
	assert.equal(nativeInputCause({ role: "system", content: "s" }, []), "neutral");
	for (const t of ["probe-handoff", "subagent-steer", "subagent-abort"]) assert.equal(nativeInputCause(custom("c", t), []), "automatic", t);
	for (const t of ["practice-thinking", "plugin-problem-submission", "practice-next"]) assert.equal(nativeInputCause(custom("c", t), []), "learner", t);
	for (const t of ["graph-context", "plan-block", "problem-dismissed", "compaction", "side-question", "side-question-told"]) assert.equal(nativeInputCause(custom("c", t), []), "neutral", t);
	assert.equal(nativeInputCause(custom("c", "unknown-kind"), []), "unrecognizable");
});

test("cause: ordinary question answer matches only a unique recorded call", () => {
	const history = [assistant("a", [call("c1", "quiz", { question: "Q?" })])];
	const answer = (id, extras = {}) => toolResult(id, "c1", "quiz", { details: { kind: "quiz", questionText: "Q?", dontKnow: false, answers: ["x"], answeredAt: "2026-01-01T00:00:00Z" }, ...extras });
	assert.equal(nativeInputCause(answer("r1"), history), "learner");
	assert.equal(nativeInputCause(answer("r2", { toolName: "ask_user_question" }), history), "unrecognizable", "tool name mismatch");
	assert.equal(nativeInputCause(answer("r3", { isError: true }), history), "neutral", "errored results are neutral");
	assert.equal(nativeInputCause(answer("r4", { details: { kind: "quiz", dismissed: true } }), history), "neutral", "dismissed is neutral");
	// Duplicated call id: no longer unique ⇒ unrecognizable.
	const dup = [...history, assistant("a2", [call("c1", "quiz", {})])];
	assert.equal(nativeInputCause(answer("r5"), dup), "unrecognizable");
	// Malformed answer shape ⇒ unrecognizable.
	assert.equal(nativeInputCause(toolResult("r6", "c1", "quiz", { details: { kind: "quiz" } }), history), "unrecognizable");
	// Non-question tool result ⇒ neutral.
	assert.equal(nativeInputCause(toolResult("r7", "c9", "read_file", { details: {} }), history), "neutral");
});

test("cause: plugin branches take the documented snapshot-free legs", () => {
	const pluginAnswer = toolResult("p1", "pc1", "some_plugin_tool", {
		details: { kind: "plugin-question", questionId: "q1", pluginId: "plug", typeId: "t1", contractVersion: 1, answer: 42, answeredAt: "2026-01-01T00:00:00Z" },
	});
	// TS: learner only on posed-occurrence match; S2a approx: unrecognizable.
	assert.equal(nativeInputCause(pluginAnswer, []), "unrecognizable");
	const cancellation = toolResult("p2", "pc1", "some_plugin_tool", {
		details: { kind: "plugin-question-cancelled", reason: "dismissed", occurrence: { messageId: "a", contentIndex: 0, toolCallId: "pc1", toolName: "some_plugin_tool" } },
	});
	assert.equal(nativeInputCause(cancellation, []), "neutral");
});

test("needsContinuation: ordinary answered tool chain ending in results owes continuation", () => {
	const record = [
		user("u1"),
		assistant("a1", [call("c1", "read_file", { path: "x" })]),
		toolResult("r1", "c1", "read_file", { details: {} }),
	];
	assert.equal(needsContinuation(record), true);
	// Trailing side-question markers are ignored by the fold.
	assert.equal(needsContinuation([...record, custom("s1", "side-question")]), true);
});

test("needsContinuation: no trailing results / no owner / unanswered call ⇒ false", () => {
	assert.equal(needsContinuation([user("u"), assistant("a", [], "stop")]), false);
	assert.equal(needsContinuation([toolResult("r", "c1", "read_file")]), false, "no owning assistant");
	const unanswered = [assistant("a", [call("c1", "t"), call("c2", "t")]), toolResult("r", "c1", "t")];
	assert.equal(needsContinuation(unanswered), false, "every call must be answered");
});

test("needsContinuation: dismissal tail and problem pose owe nothing", () => {
	const dismissed = [
		assistant("a", [call("c1", "quiz")]),
		toolResult("r", "c1", "quiz", { details: { kind: "quiz", dismissed: true } }),
	];
	assert.equal(needsContinuation(dismissed), false);
	const posed = [
		assistant("a", [call("c1", "problem")]),
		toolResult("r", "c1", "problem", { details: null }),
	];
	assert.equal(needsContinuation(posed), false, "builtin problem pose ack ends the turn deliberately");
});

test("probe handoff: concluded probe_done owes handoff, not continuation", () => {
	const record = [
		assistant("a", [call("c1", "probe_done")]),
		toolResult("r1", "c1", "probe_done", { details: { ok: true } }),
	];
	assert.equal(probeHandoffOwed(record), true);
	assert.equal(needsContinuation(record), false);
	// A later learner answer cancels the handoff owing.
	assert.equal(probeHandoffOwed([...record, user("u2")]), false);
});
