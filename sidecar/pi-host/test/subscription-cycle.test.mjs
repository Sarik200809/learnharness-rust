// SubscriptionRequestCycle parity tests (S2a).
// Translated from learnharness/tests/chatgpt-request-cycle.test.ts
// (the 15-test oracle suite) and subscription-request-cycle.ts:69-151,
// driven directly against the state machine with fake host callbacks —
// no Pi agent, no network (spike DD-8). The full-agent native-drain
// cases (ui-stream runner loop) are covered at the protocol seam in
// subscription-protocol.test.mjs to the extent the sidecar entry
// points allow without credentials.
import { test } from "node:test";
import assert from "node:assert/strict";
import { SubscriptionRequestCycle} from "../src/subscription-cycle.mjs";
import { markUnadmittedUsage, stampMessageEnd, stripUsageAnnotation, usageWasAdmitted } from "../src/subscription-usage.mjs";
import { wrapStreamFn, WorkerAdmissionPool } from "../src/admission.mjs";
import { AssistantMessageEventStream } from "@earendil-works/pi-ai/utils/event-stream";

const scope = () => ({ accountId: "acct", epoch: 1, authorityRevision: 2, selectedModelId: "gpt-5" });
const user = (id, text = "hi") => ({ id, role: "user", content: text, timestamp: 1 });
const auto = (id = "auto") => ({ id, role: "custom", customType: "subagent-steer", content: "Automatic result", details: { jobId: "j1" }, display: true, timestamp: 2 });
const assistant = (id = "a1") => ({ id, role: "assistant", api: "openai-responses", provider: "chatgpt", model: "gpt-5", content: [{ type: "text", text: "ok" }], stopReason: "stop", timestamp: 3, usage: { input: 1, output: 1, cacheRead: 0, cacheWrite: 0, totalTokens: 2, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } } });

function makeCycle(overrides = {}) {
	const calls = { committed: 0, restored: [] };
	const purpose = overrides.purpose ?? { background: false };
	const cycle = new SubscriptionRequestCycle({
		initialMessages: overrides.initialMessages ?? [user("seed")],
		staged: overrides.staged,
		foregroundOwed: overrides.foregroundOwed ?? true,
		purpose,
		scopeCurrent: overrides.scopeCurrent ?? (() => true),
		commitStaged: overrides.commitStaged ?? (() => { calls.committed++; }),
		restoreAutomatic: overrides.restoreAutomatic ?? ((ids, retained) => { calls.restored.push([new Set(ids), new Set(retained)]); }),
		needsContinuation: overrides.needsContinuation,
		classify: overrides.classify,
	});
	return { cycle, calls, purpose };
}

test("hold: agent_start passes once, turn_start and pre-commit events hold, agent_end always holds", () => {
	const { cycle } = makeCycle();
	assert.equal(cycle.hold({ type: "agent_start" }), false);
	assert.equal(cycle.hold({ type: "agent_start" }), true, "second agent_start holds");
	assert.equal(cycle.hold({ type: "turn_start" }), true);
	assert.equal(cycle.hold({ type: "turn_start" }), true, "duplicate turn_start still holds");
	assert.equal(cycle.hold({ type: "message_start", message: assistant() }), true);
	assert.equal(cycle.hold({ type: "agent_end", messages: [] }), true);
});

test("beforeDispatch commits staged once, splices staged events after turn_start, releases held in order", async () => {
	const stagedMsg = auto();
	const released = [];
	const { cycle, calls } = makeCycle({ staged: [stagedMsg] });
	cycle.bindRelease((e) => released.push(e.type + (e.message?.id ? ":" + e.message.id : "")));
	cycle.hold({ type: "agent_start" });
	cycle.hold({ type: "turn_start" });
	cycle.hold({ type: "message_start", message: assistant("partial") });
	cycle.captured(scope());
	await cycle.beforeDispatch(scope());
	assert.equal(calls.committed, 1);
	assert.deepEqual(released, ["turn_start", "message_start:auto", "message_end:auto", "message_start:partial"]);
	assert.equal(cycle.dispatched, true);
	assert.equal(await cycle.admission, true);
	// Post-commit events pass straight through.
	assert.equal(cycle.hold({ type: "message_end", message: assistant() }), false);
	// Second dispatch in the same turn is refused (already committed).
	await assert.rejects(() => cycle.beforeDispatch(scope()), /Subscription admission cancelled/);
	assert.equal(calls.committed, 1, "staged commits exactly once");
});

test("commitStaged failure throws before visibility/fetch and admits nothing", async () => {
	const released = [];
	const { cycle } = makeCycle({
		staged: [auto()],
		commitStaged: () => { throw new Error("durable write failed"); },
	});
	cycle.bindRelease((e) => released.push(e));
	cycle.hold({ type: "turn_start" });
	cycle.captured(scope());
	await assert.rejects(() => cycle.beforeDispatch(scope()), /durable write failed/);
	assert.equal(cycle.dispatched, false);
	assert.deepEqual(released, [], "nothing released before durable commit");
	cycle.noDispatch("other");
	const outcome = await cycle.finishNativeCycle([user("seed"), auto()]);
	assert.equal(outcome.action, "settle");
	assert.equal(await cycle.admission, false);
});

test("background denial with foreground owed resumes foreground; staged never resurrects", async () => {
	const stagedMsg = auto();
	const learnerMsg = user("learner-late", "New learner");
	const { cycle, calls, purpose } = makeCycle({
		staged: [stagedMsg],
		initialMessages: [user("seed"), stagedMsg],
		foregroundOwed: true,
		purpose: { background: true },
	});
	// purpose now background (staged steers turn), but foreground owed seeded.
	cycle.prepare({ context: { messages: [user("seed"), stagedMsg, learnerMsg] } });
	cycle.hold({ type: "turn_start" });
	cycle.hold({ type: "message_end", message: auto() });
	cycle.captured(scope());
	cycle.noDispatch("background");
	const outcome = await cycle.finishNativeCycle([user("seed"), stagedMsg, learnerMsg]);
	assert.equal(outcome.action, "resumeForeground");
	assert.equal(purpose.background, false, "resume flips purpose to foreground");
	assert.deepEqual(outcome.messages.map((m) => m.id), ["seed", "learner-late"], "automatic stripped from retained");
	assert.equal(calls.restored.length, 1);
	assert.ok(calls.restored[0][0].has("auto"));
	assert.ok(!calls.restored[0][1].has("auto"));
	assert.equal(await cycle.admission, false);
	// Second (foreground) dispatch: staged was dropped — no recommit.
	cycle.hold({ type: "turn_start" });
	cycle.captured(scope());
	await cycle.beforeDispatch(scope());
	assert.equal(calls.committed, 0, "staged automatic input is dropped, never resurrected");
});

test("full invalidation denial never retries under a new authority", async () => {
	const { cycle, purpose } = makeCycle({ foregroundOwed: true, purpose: { background: true } });
	cycle.hold({ type: "turn_start" });
	cycle.captured(scope());
	cycle.noDispatch("all");
	const outcome = await cycle.finishNativeCycle([user("seed")]);
	assert.equal(outcome.action, "settle");
	assert.equal(purpose.background, true, "no foreground flip on 'all'");
	assert.equal(await cycle.admission, false);
});

test("no denial settles with admission = anyDispatch", async () => {
	const { cycle } = makeCycle();
	cycle.captured(scope());
	await cycle.beforeDispatch(scope());
	const outcome = await cycle.finishNativeCycle([]);
	assert.equal(outcome.action, "settle");
	assert.deepEqual(outcome.messages, []);
	assert.equal(await cycle.admission, true);
});

test("local rejection restores automatic, drops automatic/rejected held events, releases the rest, no retry", async () => {
	const released = [];
	const { cycle, calls } = makeCycle({ purpose: { background: true }, foregroundOwed: false });
	cycle.bindRelease((e) => released.push(e.type + (e.message?.id ? ":" + e.message.id : "")));
	cycle.hold({ type: "turn_start" });
	cycle.captured(scope());
	// prepare() records automatic ids from unseen snapshot messages.
	cycle.prepare({ context: { messages: [user("seed"), auto(), user("side-combined")] } });
	cycle.rejectLocalRequest(new Set(["side-combined"]));
	cycle.hold({ type: "message_end", message: auto() });
	cycle.hold({ type: "message_end", message: user("side-combined") });
	cycle.hold({ type: "message_end", message: assistant("err") });
	cycle.hold({ type: "agent_end", messages: [] });
	const outcome = await cycle.finishNativeCycle([user("seed"), auto(), user("side-combined"), assistant("err")]);
	assert.equal(outcome.action, "settle");
	assert.deepEqual(outcome.messages.map((m) => m.id), ["seed", "err"], "automatic + rejected stripped, error retained");
	assert.equal(calls.restored.length, 1);
	// Note: agent_end is never queued by hold() in TS either
	// (subscription-request-cycle.ts:85 returns true without pushing);
	// the runner synthesizes it at settle (ui-stream.ts:289).
	assert.deepEqual(released, ["turn_start", "message_end:err"], "automatic/rejected message events dropped, rest released");
	assert.equal(cycle.locallyRejected, true);
	assert.equal(await cycle.admission, false);
});

test("captured scope change after resume throws 'Subscription recovery scope changed'", async () => {
	const { cycle } = makeCycle({ foregroundOwed: true, purpose: { background: true } });
	cycle.hold({ type: "turn_start" });
	cycle.captured(scope());
	cycle.noDispatch("background");
	await cycle.finishNativeCycle([user("seed")]);
	assert.throws(() => cycle.captured({ ...scope(), epoch: 99 }), /Subscription recovery scope changed/);
});

test("beforeDispatch refuses aborted / denied / scope-mismatched / stale-scope dispatch", async () => {
	// aborted
	{
		const { cycle } = makeCycle();
		cycle.captured(scope());
		cycle.abort();
		await assert.rejects(() => cycle.beforeDispatch(scope()), /Subscription admission cancelled/);
	}
	// denied
	{
		const { cycle } = makeCycle();
		cycle.captured(scope());
		cycle.noDispatch("other");
		await assert.rejects(() => cycle.beforeDispatch(scope()), /Subscription admission cancelled/);
	}
	// scope mismatch
	{
		const { cycle } = makeCycle();
		cycle.captured(scope());
		await assert.rejects(() => cycle.beforeDispatch({ ...scope(), accountId: "other" }), /Subscription admission cancelled/);
	}
	// stale scope (scopeCurrent false)
	{
		const { cycle } = makeCycle({ scopeCurrent: () => false });
		cycle.captured(scope());
		await assert.rejects(() => cycle.beforeDispatch(scope()), /Subscription admission cancelled/);
	}
	// noDispatch after user abort classifies as "all" (no retry)
	{
		const { cycle } = makeCycle({ foregroundOwed: true });
		cycle.hold({ type: "turn_start" });
		cycle.captured(scope());
		cycle.abort();
		cycle.noDispatch("background");
		const outcome = await cycle.finishNativeCycle([user("seed")]);
		assert.equal(outcome.action, "settle", "user abort converts denial to all — no foreground retry");
	}
});

test("prepare: unseen automatic flips purpose; learner owes foreground; inherited background does not", () => {
	// Foreground-inherited + unseen automatic + learner.
	{
		const purpose = { background: false };
		const { cycle } = makeCycle({ purpose, foregroundOwed: false, needsContinuation: () => false });
		cycle.prepare({ context: { messages: [user("seed"), auto("a1"), user("l1")] } });
		assert.equal(purpose.background, true, "automatic unseen flips shared purpose");
		assert.equal(cycle.foregroundOwed, true, "learner input owes foreground");
	}
	// Inherited background + needsContinuation alone owes nothing (lh-core mirror).
	{
		const purpose = { background: true };
		const { cycle } = makeCycle({ purpose, foregroundOwed: false, needsContinuation: () => true });
		cycle.prepare({ context: { messages: [user("seed")] } });
		assert.equal(cycle.foregroundOwed, false);
		assert.equal(cycle.inheritedBackground, true);
	}
	// Foreground inherited + needsContinuation (retained) owes foreground.
	{
		const purpose = { background: false };
		const { cycle } = makeCycle({ purpose, foregroundOwed: false, needsContinuation: () => true });
		cycle.prepare({ context: { messages: [user("seed")] } });
		assert.equal(cycle.foregroundOwed, true);
		assert.equal(purpose.background, false);
	}
	// Seen ids never reclassify; missing-id messages never grant foreground.
	{
		const purpose = { background: false };
		const { cycle } = makeCycle({ purpose, foregroundOwed: false, needsContinuation: () => false });
		cycle.prepare({ context: { messages: [auto("seed")] } }); // "seed" is in initialMessages seen set
		assert.equal(purpose.background, false);
		cycle.prepare({ context: { messages: [{ role: "custom", customType: "mystery-kind", content: "x" }] } });
		assert.equal(purpose.background, false, "unrecognized/no-id contributes neither flag");
	}
});

test("acceptsUsage mirrors committed (ChatGPT collector second half)", async () => {
	const { cycle } = makeCycle();
	assert.equal(cycle.acceptsUsage(assistant()), false);
	cycle.captured(scope());
	await cycle.beforeDispatch(scope());
	assert.equal(cycle.acceptsUsage(assistant()), true);
	cycle.hold({ type: "turn_start" }); // new request resets commit state
	assert.equal(cycle.acceptsUsage(assistant()), false);
});

test("DD-2 stamp: copies only assistant+usage message_end, never mutates, strips clean", () => {
	const msg = assistant();
	const event = { type: "message_end", message: msg };
	const stamped = stampMessageEnd(event, false);
	assert.equal(stamped.message.lhUsageAdmitted, false);
	assert.notEqual(stamped.message, msg, "stamp copies the message");
	assert.equal("lhUsageAdmitted" in msg, false, "Pi-held object untouched");
	assert.equal(stripUsageAnnotation(stamped.message).lhUsageAdmitted, undefined);
	assert.equal(stripUsageAnnotation(msg), msg, "identity when unstamped");
	// Non-assistant / no-usage / non-message_end pass through by reference.
	const userEvent = { type: "message_end", message: user("u") };
	assert.equal(stampMessageEnd(userEvent, true), userEvent);
	const upd = { type: "message_update", message: msg };
	assert.equal(stampMessageEnd(upd, true), upd);
	// WeakSet identity law (cycle :11-12).
	const usage = { input: 1 };
	assert.equal(usageWasAdmitted(usage), true, "admitted unless positively marked");
	markUnadmittedUsage(usage);
	assert.equal(usageWasAdmitted(usage), false);
});

test("worker pool never-invoked usage is marked unadmitted", async () => {
	const pool = new WorkerAdmissionPool(1);
	const model = { id: "m", provider: "openai", api: "openai-completions" };
	// Occupy the single permit with a stream that never finishes.
	const blocker = wrapStreamFn(pool, () => new AssistantMessageEventStream(), undefined)(model, { messages: [] }, {});
	const ctrl = new AbortController();
	const queued = wrapStreamFn(
		pool,
		() => { throw new Error("transport must not be invoked"); },
		ctrl.signal,
	)(model, { messages: [] }, {});
	const consuming = (async () => {
		for await (const e of queued) { if (e.type === "error") return e.error; }
		return null;
	})();
	ctrl.abort(); // cancel while queued — transport never invoked
	const queuedResult = await consuming;
	assert.ok(queuedResult, "queued stream terminates with synthetic error");
	assert.equal(queuedResult.stopReason, "aborted");
	assert.equal(usageWasAdmitted(queuedResult.usage), false, "never-invoked usage marked (worker-request-admission.ts:130 law)");
	blocker.end();
});
