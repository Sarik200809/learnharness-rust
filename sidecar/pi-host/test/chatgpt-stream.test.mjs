// chatGPTStream parity tests (S2a).
// Oracle: learnharness/tests/chatgpt-stream.test.ts (16 tests) —
// translated subset driven with a fake owner/bridge and scripted
// fetch (real pi-ai openai-responses transport, spike DD-8: no
// network). Payload/history laws are chatgpt-stream.ts:26-81.
import { test } from "node:test";
import assert from "node:assert/strict";
import { normalizeContext } from "@earendil-works/pi-ai";
import { ChatGPTBridge } from "../src/chatgpt-bridge.mjs";
import {
	chatGPTStream, chatGPTPayload, chatGPTStreamError,
	trimChatGPTImagesToBudget, CHATGPT_IMAGE_BYTE_BUDGET,
} from "../src/chatgpt-stream.mjs";
import { SubscriptionRequestCycle } from "../src/subscription-cycle.mjs";

const SUPPORTED = [{
	id: "gpt-5", api: "openai-responses", provider: "openai", name: "GPT-5",
	input: ["text", "image"], contextWindow: 400000, maxTokens: 128000,
	cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, compat: {},
}];

function fakeOwner(overrides = {}) {
	let revision = 0;
	const state = { allowBackgroundUse: true, leases: [], ...overrides };
	const stamp = () => ({ epoch: 1, authorityRevision: 1, revision: ++revision });
	const statusValue = () => ({
		available: true, pending: false, allowBackgroundUse: state.allowBackgroundUse, activeId: "acct",
		accounts: [{ id: "acct", email: "a@example.invalid", registration: "reg-1", connected: true, planEnabled: true }],
		error: null,
	});
	return {
		state,
		status: async () => ({ ...stamp(), status: statusValue() }),
		models: async () => ({ ...stamp(), status: statusValue(), accountId: "acct", models: [{ id: "gpt-5", name: "GPT-5" }] }),
		lease: async (background, expected) => {
			state.leases.push(background);
			if (state.leaseError) throw state.leaseError;
			return { ...stamp(), accessToken: "oauth-token-1", accountId: "acct" };
		},
	};
}

async function setup(overrides) {
	const owner = fakeOwner(overrides);
	const bridge = new ChatGPTBridge({ owner, supportedModels: () => SUPPORTED });
	await bridge.refreshModels();
	return { bridge, owner, model: bridge.model("gpt-5") };
}

const usage = { input_tokens: 10, output_tokens: 4, total_tokens: 14, input_tokens_details: { cached_tokens: 0 }, output_tokens_details: { reasoning_tokens: 0 } };
const sse = (events) => new Response(events.map((e) => `data: ${JSON.stringify(e)}\n\n`).join(""), { headers: { "content-type": "text/event-stream" } });
const completeEvents = (output = []) => [
	{ type: "response.created", response: { id: "resp_1" } },
	{ type: "response.completed", response: { id: "resp_1", status: "completed", output, usage } },
];
const textEvents = (text) => {
	const item = { id: "msg_1", type: "message", role: "assistant", content: [{ type: "output_text", text, annotations: [] }] };
	return [
		{ type: "response.created", response: { id: "resp_1" } },
		{ type: "response.output_item.added", output_index: 0, item: { ...item, content: [] } },
		{ type: "response.content_part.added", output_index: 0, content_index: 0, part: { type: "output_text", text: "", annotations: [] } },
		{ type: "response.output_text.delta", output_index: 0, content_index: 0, delta: text },
		{ type: "response.output_item.done", output_index: 0, item },
		{ type: "response.completed", response: { id: "resp_1", status: "completed", output: [item], usage } },
	];
};
const context = () => normalizeContext({
	systemPrompt: "Scratch teacher instructions",
	messages: [{ role: "user", content: [{ type: "text", text: "Scratch learning material" }, { type: "image", data: "c2NyYXRjaA==", mimeType: "image/png" }], timestamp: 1 }],
	tools: [{ name: "scratch_tool", description: "Scratch local tool", parameters: { type: "object", properties: { value: { type: "string" } }, required: ["value"] } }],
});

function scriptedFetch(events, requests) {
	return async (input, init) => {
		const req = new Request(input, init);
		requests.push({ url: req.url, authorization: req.headers.get("authorization"), body: JSON.parse(await req.text()) });
		return sse(events);
	};
}

test("dispatch: leased OAuth only, stateless namespaced body, logical provider retained", async () => {
	const { bridge, model } = await setup();
	const requests = [];
	const stream = chatGPTStream(() => false, undefined, { bridge });
	const result = await stream(model, context(), {
		fetch: scriptedFetch(textEvents("Accepted"), requests),
		temperature: 0.7,
		samplingParams: { top_p: 0.5 },
	}).result();
	assert.equal(result.stopReason, "stop");
	assert.equal(result.provider, "chatgpt", "logical provider retained on output");
	assert.equal(requests.length, 1);
	assert.equal(requests[0].url, "https://api.openai.com/v1/responses");
	assert.equal(requests[0].authorization, "Bearer oauth-token-1", "leased token only — never ambient API key");
	const body = requests[0].body;
	assert.equal(body.model, "gpt-5");
	assert.equal(body.store, false);
	assert.equal(body.stream, true);
	for (const key of ["temperature", "top_p", "max_output_tokens", "previous_response_id", "background", "metadata"]) assert.equal(body[key], undefined, key);
	assert.equal(body.input[0].role, "developer", "system rewritten to developer at the payload seam");
	assert.equal(body.tools[0].type, "namespace");
	assert.equal(body.tools[0].tools[0].name, "scratch_tool");
});

test("payload sanitizer omits unsupported fields and rejects unsupported hosted tools", () => {
	assert.deepEqual(
		chatGPTPayload({ model: "x", input: [], stream: false, store: true, metadata: { t: 1 }, previous_response_id: "old", background: true }, "gpt-5"),
		{ model: "gpt-5", input: [], stream: true, store: false },
	);
	assert.throws(() => chatGPTPayload({ input: [], tools: [{ type: "tool_search" }] }, "gpt-5"), /Unsupported ChatGPT tool capability/);
	assert.throws(() => chatGPTPayload({ model: "x" }, "gpt-5"), /stateless input history/);
});

test("image budget keeps a newest-first suffix and never mutates history (chatgpt-stream.test.ts:102)", () => {
	const img = (data) => ({ type: "image", data, mimeType: "image/png" });
	const omitted = "[Image omitted to stay within request size limit.]";
	const old = { role: "user", content: [{ type: "text", text: "old" }, img("AAAA")], timestamp: 1 };
	const latest = { role: "user", content: [img("BBBB"), { type: "text", text: "latest" }, img("CCCC")], timestamp: 2 };
	const history = [old, latest];
	const original = structuredClone(history);
	assert.equal(trimChatGPTImagesToBudget(history, 16), history, "fitting history returned untouched (same reference)");
	assert.deepEqual(trimChatGPTImagesToBudget(history, 4), [
		{ ...old, content: [{ type: "text", text: "old" }, { type: "text", text: omitted }] },
		{ ...latest, content: [{ type: "text", text: omitted }, { type: "text", text: "latest" }, img("CCCC")] },
	]);
	assert.deepEqual(history, original, "source history intact");
	assert.equal(CHATGPT_IMAGE_BYTE_BUDGET, 30 * 1024 * 1024);
});

test("no terminal completed is never success; provider diagnostics never echo", async () => {
	const { bridge, model } = await setup();
	const stream = chatGPTStream(() => false, undefined, { bridge });
	for (const events of [
		[{ type: "response.created", response: { id: "r" } }],
		[{ type: "response.incomplete", response: { status: "incomplete", output: [], incomplete_details: { reason: "max_output_tokens" }, usage } }],
		[{ type: "error", code: "subscription_sharing_usage_limit_exceeded", message: "secret provider diagnostic" }],
	]) {
		const result = await stream(model, context(), { fetch: scriptedFetch(events, []) }).result();
		assert.equal(result.stopReason, "error");
		assert.equal(result.provider, "chatgpt");
		assert.ok(!result.errorMessage.includes("secret provider diagnostic"), "raw provider text redacted");
	}
	const quota = await stream(model, context(), {
		fetch: scriptedFetch([{ type: "error", code: "subscription_sharing_usage_limit_exceeded" }], []),
	}).result();
	assert.ok(quota.errorMessage.includes("https://chatgpt.com/settings/usage"));
});

test("413 mapping is actionable and secret-free", async () => {
	const expected = "ChatGPT request exceeded the size limit (HTTP 413). Start a new session or use smaller images. No API-key fallback was used.";
	assert.equal(chatGPTStreamError("HTTP status 413"), expected);
	const { bridge, model } = await setup();
	const stream = chatGPTStream(() => false, undefined, { bridge });
	const result = await stream(model, context(), {
		fetch: async () => new Response(JSON.stringify({ error: { code: "request_too_large", message: "private lesson echoed", token: "oauth-token-1" } }), { status: 413, headers: { "content-type": "application/json" } }),
	}).result();
	assert.equal(result.errorMessage, expected);
});

test("lease failure never fetches and classifies background denial to the lifecycle", async () => {
	const { bridge, owner, model } = await setup({ leaseError: new Error("background") });
	owner.state.allowBackgroundUse = false; // consent off at fresh status read
	const denied = [];
	const lifecycle = {
		captured: () => {},
		beforeDispatch: () => { throw new Error("must not dispatch"); },
		noDispatch: (kind) => denied.push(kind),
	};
	const requests = [];
	const stream = chatGPTStream(() => true, lifecycle, { bridge });
	const result = await stream(model, context(), { fetch: scriptedFetch(completeEvents(), requests) }).result();
	assert.equal(result.stopReason, "error");
	assert.match(result.errorMessage, /background use is off/);
	assert.equal(requests.length, 0, "no ambient-key fallback fetch");
	assert.deepEqual(denied, ["background"]);
});

test("authorization header overrides (any case, incl. null) refused before lease/fetch", async () => {
	const { bridge, owner, model } = await setup();
	const requests = [];
	const stream = chatGPTStream(() => false, undefined, { bridge });
	for (const headers of [{ Authorization: "Bearer wrong" }, { authorization: null }, { AUTHORIZATION: "" }]) {
		const result = await stream(model, context(), { headers, fetch: scriptedFetch(completeEvents(), requests) }).result();
		assert.equal(result.stopReason, "error");
		assert.match(result.errorMessage, /Authorization override is forbidden|ChatGPT request failed/);
	}
	assert.equal(requests.length, 0);
	assert.deepEqual(owner.state.leases, [], "refused before leasing");
});

test("second fetch after commit throws 'does not retry admitted requests'", async () => {
	const { bridge, model } = await setup();
	let fetches = 0;
	let dispatchOrder = [];
	const lifecycle = {
		captured: () => dispatchOrder.push("captured"),
		beforeDispatch: () => dispatchOrder.push("beforeDispatch"),
		noDispatch: (k) => dispatchOrder.push("noDispatch:" + k),
	};
	// Fake transport that dispatches twice through the gated fetch.
	const fakeStreamSimple = async function* (_model, _ctx, options) {
		await options.fetch("https://api.openai.com/v1/responses", { method: "POST" });
		await options.fetch("https://api.openai.com/v1/responses", { method: "POST" }); // throws
		yield { type: "done", message: {} };
	};
	const stream = chatGPTStream(() => false, lifecycle, { bridge, streamSimple: fakeStreamSimple });
	const result = await stream(model, context(), {
		fetch: async () => { fetches++; dispatchOrder.push("fetch"); return sse(completeEvents()); },
	}).result();
	assert.equal(fetches, 1, "delegate fetch ran once");
	assert.equal(result.stopReason, "error");
	assert.match(result.errorMessage, /ChatGPT request failed/);
	assert.deepEqual(dispatchOrder, ["captured", "beforeDispatch", "fetch"], "commit gate strictly before delegate fetch");
});

test("cycle integration: staged commit precedes fetch; background denial resumes foreground", async () => {
	// Leg 1: staged commit fires before the delegate fetch.
	{
		const { bridge, model } = await setup();
		const order = [];
		const purpose = { background: true };
		const cycle = new SubscriptionRequestCycle({
			initialMessages: [{ id: "seed", role: "user", content: "hi", timestamp: 1 }],
			staged: [{ id: "auto", role: "custom", customType: "subagent-steer", content: "job", timestamp: 2 }],
			foregroundOwed: false,
			purpose,
			scopeCurrent: (s) => bridge.scopeCurrent(s),
			commitStaged: () => order.push("commitStaged"),
			restoreAutomatic: () => order.push("restore"),
		});
		const requests = [];
		const result = await chatGPTStream(() => purpose.background, cycle, { bridge })(model, context(), {
			fetch: async (input, init) => { order.push("fetch"); return scriptedFetch(completeEvents(), requests)(input, init); },
		}).result();
		assert.equal(result.stopReason, "stop");
		assert.deepEqual(order, ["commitStaged", "fetch"], "durable commit strictly before dispatch");
		assert.equal(await cycle.admission, true);
	}
	// Leg 2: background denial at lease → finish resumes foreground;
	// second attempt leases foreground (purpose flipped) and succeeds.
	{
		let denyBackground = true;
		const owner = fakeOwner();
		const realLease = owner.lease;
		owner.lease = async (background, expected) => {
			if (background && denyBackground) { denyBackground = false; owner.state.allowBackgroundUse = false; throw new Error("background"); }
			return realLease(background, expected);
		};
		// denial() re-reads status: consent must read off during leg 1,
		// then the resume flips purpose (not consent) — restore consent
		// before leg 2's lease by flipping the fake back in restoreAutomatic.
		const bridge = new ChatGPTBridge({ owner, supportedModels: () => SUPPORTED });
		await bridge.refreshModels();
		const model = bridge.model("gpt-5");
		const purpose = { background: true };
		const cycle = new SubscriptionRequestCycle({
			initialMessages: [{ id: "seed", role: "user", content: "hi", timestamp: 1 }],
			staged: [{ id: "auto", role: "custom", customType: "subagent-steer", content: "job", timestamp: 2 }],
			foregroundOwed: true,
			purpose,
			scopeCurrent: (s) => bridge.scopeCurrent(s),
			commitStaged: () => { throw new Error("must not commit on denied lease"); },
			restoreAutomatic: () => { owner.state.allowBackgroundUse = true; },
		});
		const releasedTypes = [];
		cycle.bindRelease((e) => releasedTypes.push(e.type));
		cycle.hold({ type: "turn_start" });
		const first = await chatGPTStream(() => purpose.background, cycle, { bridge })(model, context(), {
			fetch: scriptedFetch(completeEvents(), []),
		}).result();
		assert.equal(first.stopReason, "error");
		assert.equal(cycle.deniedBeforeDispatch, true);
		const outcome = await cycle.finishNativeCycle(cycleSnapshot());
		assert.equal(outcome.action, "resumeForeground");
		assert.equal(purpose.background, false);
		assert.deepEqual(releasedTypes, [], "held turn_start retained for the resumed turn, not leaked");
		// Leg 2 foreground dispatch.
		cycle.hold({ type: "turn_start" });
		const second = await chatGPTStream(() => purpose.background, cycle, { bridge })(model, context(), {
			fetch: scriptedFetch(textEvents("recovered"), []),
		}).result();
		assert.equal(second.stopReason, "stop");
		assert.equal(await cycle.admission, false, "admission resolved false at denial (queue deferral installed)");
	}
});

function cycleSnapshot() {
	return [{ id: "seed", role: "user", content: "hi", timestamp: 1 }];
}
