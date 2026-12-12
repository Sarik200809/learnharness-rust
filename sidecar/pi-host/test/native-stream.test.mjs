// nativeSubscriptionStream parity tests (S2b).
// Oracle: learnharness/tests/subscription-stream.test.ts (10 tests) —
// translated subset driven with a fake owner/bridge and a fake pi
// provider (spike DD-8: no network, no ambient credentials). Dispatch
// law is subscription-stream.ts:27-91; history law :19-22 (oracle
// test :105-115); lease-denial/resume via the shared cycle
// (subscription-cycle.test.mjs pattern from chatgpt-stream.test.mjs).
import { test } from "node:test";
import assert from "node:assert/strict";
import { normalizeContext } from "@earendil-works/pi-ai";
import { NativeSubscriptionBridge } from "../src/native-bridge.mjs";
import { nativeSubscriptionStream, nativeSubscriptionError, subscriptionHistory } from "../src/native-stream.mjs";
import { SubscriptionRequestCycle } from "../src/subscription-cycle.mjs";
import { usageWasAdmitted } from "../src/subscription-usage.mjs";

const zeroCost = { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 };
const assistantMsg = (over = {}) => ({
	role: "assistant", api: "openai-responses", provider: "xai", model: "grok-fixture",
	content: [], stopReason: "stop", timestamp: 1,
	usage: { input: 3, output: 2, cacheRead: 0, cacheWrite: 0, totalTokens: 5, cost: { ...zeroCost } },
	...over,
});

function fakeOwner({ providerId = "xai", modelId = "grok-fixture", api = "openai-responses", auth, leaseImpl } = {}) {
	const state = { allowBackgroundUse: true, epoch: 1, authorityRevision: 1, revision: 1, connectionId: `conn-${providerId}`, leases: [] };
	const status = () => ({
		providerId, available: true, connected: true, pending: false,
		allowBackgroundUse: state.allowBackgroundUse, connectionId: state.connectionId,
		epoch: state.epoch, authorityRevision: state.authorityRevision, revision: state.revision,
	});
	const catalog = [{ id: modelId, api, provider: providerId, name: modelId, input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }];
	return {
		state,
		snapshot: async () => ({ statuses: [status()], models: { [providerId]: catalog } }),
		lease: leaseImpl ?? (async (scope, background) => {
			state.leases.push({ scope, background });
			return { scope, auth: auth ?? { apiKey: "fixture-oauth-only" } };
		}),
	};
}

function fakeProvider({ id = "xai", models, script }) {
	const calls = [];
	return {
		calls, id, name: id,
		getModels: () => models,
		streamSimple: async function* (model, ctx, options) {
			calls.push({ model, ctx, options });
			yield* script(model, ctx, options);
		},
	};
}

async function* doneScript(text = "recovered") {
	yield { type: "start", partial: assistantMsg({ stopReason: "pending" }) };
	yield { type: "done", reason: "stop", message: assistantMsg({ content: [{ type: "text", text }] }) };
}
async function* fetchDoneScript(model, _ctx, options) {
	await options.fetch(`${model.baseUrl ?? "https://api.x.ai/v1"}/responses`, { method: "POST", body: "{}" });
	yield* doneScript("dispatched");
}

const context = (messages) => normalizeContext({
	systemPrompt: "s",
	messages: messages ?? [{ role: "user", content: "hi", timestamp: 0 }],
});

async function setup(opts = {}) {
	const providerId = opts.providerId ?? "xai";
	const logicalId = opts.logicalId ?? "xai-subscription";
	const modelId = opts.modelId ?? "grok-fixture";
	const api = opts.api ?? "openai-responses";
	const owner = fakeOwner({ providerId, modelId, api, auth: opts.auth, leaseImpl: opts.leaseImpl });
	const bridge = new NativeSubscriptionBridge({ owner });
	await bridge.refreshModels();
	const logicalModel = bridge.model(logicalId, modelId);
	const nativeModel = { id: modelId, api, provider: providerId, name: modelId, input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
	return { bridge, owner, logicalModel, nativeModel, providerId, logicalId, modelId };
}

test("dispatch: leased auth only, baseUrl override, logical provider retained (subscription-stream.test.ts:47-83)", async () => {
	const { bridge, logicalModel, nativeModel } = await setup({
		providerId: "github-copilot",
		logicalId: "github-copilot-subscription",
		modelId: "copilot-fixture",
		api: "openai-completions",
		auth: { apiKey: "fixture-oauth-only", baseUrl: "https://api.business.githubcopilot.com", headers: { "x-fixture-auth": "native-retained" } },
	});
	const provider = fakeProvider({ id: "github-copilot", models: [nativeModel], script: fetchDoneScript });
	const fetched = [];
	const stream = nativeSubscriptionStream(provider, () => false, undefined, { bridge });
	const result = await stream(logicalModel, context(), {
		headers: { "x-caller": "kept" },
		fetch: async (input, init) => { fetched.push({ input, init }); return new Response("ok"); },
	}).result();
	assert.equal(result.stopReason, "stop");
	assert.equal(result.provider, "github-copilot-subscription", "logical provider retained on output (stream.ts:76)");
	assert.equal(provider.calls.length, 1);
	const call = provider.calls[0];
	assert.equal(call.model.provider, "github-copilot", "transport is the native model");
	assert.equal(call.model.baseUrl, "https://api.business.githubcopilot.com", "leased baseUrl wins (stream.ts:53)");
	assert.equal(call.options.apiKey, "fixture-oauth-only", "leased apiKey only — never ambient env");
	assert.equal(call.options.headers["x-fixture-auth"], "native-retained", "leased headers retained");
	assert.equal(call.options.headers["x-caller"], "kept", "caller headers preserved");
	assert.equal(call.options.maxRetries, 0);
	assert.equal(fetched.length, 1, "gated fetch delegated exactly once");
});

test("xai dispatch keeps native model endpoint when no baseUrl leased", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const provider = fakeProvider({ id: "xai", models: [{ ...nativeModel, baseUrl: "https://api.x.ai/v1" }], script: fetchDoneScript });
	const result = await nativeSubscriptionStream(provider, () => false, undefined, { bridge })(logicalModel, context(), {
		fetch: async () => new Response("ok"),
	}).result();
	assert.equal(result.stopReason, "stop");
	assert.equal(provider.calls[0].model.baseUrl, "https://api.x.ai/v1");
	assert.equal(provider.calls[0].options.apiKey, "fixture-oauth-only");
});

test("provider mismatch / non-subscription logical: error, usage marked unadmitted, noDispatch other (stream.ts:31-33)", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const wrongProvider = fakeProvider({ id: "github-copilot", models: [nativeModel], script: doneScript });
	const denied = [];
	const lifecycle = { captured: () => { throw new Error("must not capture"); }, noDispatch: (k) => denied.push(k) };
	const stream = nativeSubscriptionStream(wrongProvider, () => false, lifecycle, { bridge });
	const result = await stream(logicalModel, context(), {}).result();
	assert.equal(result.stopReason, "error");
	assert.match(result.errorMessage, /model or connection is unavailable/);
	assert.match(result.errorMessage, /No API-key fallback was used\./);
	assert.equal(usageWasAdmitted(result.usage), false, "phantom usage marked (worker-pool/cycle law)");
	assert.deepEqual(denied, ["other"]);
	assert.equal(wrongProvider.calls.length, 0, "no dispatch attempted");

	// Non-subscription logical id through the same stream factory.
	const plain = await stream({ ...logicalModel, provider: "openai" }, context(), {}).result();
	assert.equal(plain.stopReason, "error");
	assert.equal(usageWasAdmitted(plain.usage), false);
});

test("lease failure never dispatches and classifies background denial (stream.ts:84)", async () => {
	const owner = fakeOwner({});
	let leaseCalls = 0;
	owner.lease = async () => {
		leaseCalls++;
		owner.state.allowBackgroundUse = false;
		owner.state.revision++;
		throw new Error("background");
	};
	const bridge = new NativeSubscriptionBridge({ owner });
	await bridge.refreshModels();
	const logicalModel = bridge.model("xai-subscription", "grok-fixture");
	const provider = fakeProvider({ id: "xai", models: [logicalModel], script: doneScript });
	const denied = [];
	const lifecycle = { captured: () => {}, beforeDispatch: () => { throw new Error("must not dispatch"); }, noDispatch: (k) => denied.push(k) };
	let fetches = 0;
	const result = await nativeSubscriptionStream(provider, () => true, lifecycle, { bridge })(logicalModel, context(), {
		fetch: async () => { fetches++; return new Response("ok"); },
	}).result();
	// stopReason "aborted" is the mechanical TS outcome here: the
	// denial's snapshot refresh accepts consent-off and aborts this
	// stream's own background controller (bridge.ts:40 via :131-139),
	// so the catch lands on signal.aborted (stream.ts:85). In a real
	// run the cycle holds this message_end pre-commit and finish
	// drops it, so subscribers never see the abort (cycle :134-138).
	assert.equal(result.stopReason, "aborted");
	assert.match(result.errorMessage, /background use is off/);
	assert.equal(leaseCalls, 1);
	assert.equal(fetches, 0, "no ambient-key fallback fetch");
	assert.equal(provider.calls.length, 0);
	assert.equal(usageWasAdmitted(result.usage), false);
	assert.deepEqual(denied, ["background"]);
});

test("forbidden auth overrides refused pre-lease and on leased-header collision (stream.ts:46,50)", async () => {
	const { bridge, owner, logicalModel, nativeModel } = await setup({
		auth: { apiKey: "fixture-oauth-only", headers: { "x-fixture-auth": "native-retained" } },
	});
	const provider = fakeProvider({ id: "xai", models: [nativeModel], script: doneScript });
	const stream = nativeSubscriptionStream(provider, () => false, undefined, { bridge });
	for (const headers of [{ authorization: "Bearer wrong" }, { "X-Api-Key": "wrong" }, { HOST: "evil.example" }, { Authorization: null }]) {
		const result = await stream(logicalModel, context(), { headers }).result();
		assert.equal(result.stopReason, "error");
	}
	assert.equal(owner.state.leases.length, 0, "pre-lease header law refuses before leasing");
	assert.equal(provider.calls.length, 0);
	// Collision with a leased header name (any case) refuses after lease, still no dispatch.
	const result = await stream(logicalModel, context(), { headers: { "X-Fixture-Auth": "spoof" } }).result();
	assert.equal(result.stopReason, "error");
	assert.equal(provider.calls.length, 0);
});

test("onPayload: caller model replacement is re-forced to the selected model; non-object replacement refused (stream.ts:61-71)", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const seen = [];
	const provider = fakeProvider({
		id: "xai", models: [nativeModel],
		script: async function* (_m, _c, options) {
			seen.push(await options.onPayload({ model: "grok-fixture", input: [] }, logicalModel));
			yield* doneScript();
		},
	});
	const stream = nativeSubscriptionStream(provider, () => false, undefined, { bridge });
	const ok = await stream(logicalModel, context(), {
		onPayload: async (raw) => ({ ...raw, model: "caller-cannot-replace-selected" }),
	}).result();
	assert.equal(ok.stopReason, "stop");
	assert.equal(seen[0].model, "grok-fixture", "selected model enforced after caller replacement (oracle test :65,:79)");

	const bad = await stream(logicalModel, context(), { onPayload: async () => "not-an-object" }).result();
	assert.equal(bad.stopReason, "error");
	assert.match(bad.errorMessage, /model or connection is unavailable/, "payload override refusal maps through the model/catelog arm");
});

test("second fetch after commit throws 'do not retry after dispatch'; commit gate strictly before fetch", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const order = [];
	const lifecycle = {
		captured: () => order.push("captured"),
		beforeDispatch: async () => order.push("beforeDispatch"),
		noDispatch: (k) => order.push("noDispatch:" + k),
	};
	const provider = fakeProvider({
		id: "xai", models: [nativeModel],
		script: async function* (_m, _c, options) {
			await options.fetch("https://api.x.ai/v1/responses", { method: "POST" });
			await options.fetch("https://api.x.ai/v1/responses", { method: "POST" }); // throws
			yield* doneScript();
		},
	});
	let fetches = 0;
	const result = await nativeSubscriptionStream(provider, () => false, lifecycle, { bridge })(logicalModel, context(), {
		fetch: async () => { fetches++; order.push("fetch"); return new Response("ok"); },
	}).result();
	assert.equal(fetches, 1, "delegate fetch ran once");
	assert.equal(result.stopReason, "error");
	assert.deepEqual(order, ["captured", "beforeDispatch", "fetch"], "commit gate strictly before delegate fetch; committed failure never noDispatch-marks");
});

test("provider error text never surfaces; uncommitted failure marks usage (stream.ts:77,84-86)", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const provider = fakeProvider({
		id: "xai", models: [nativeModel],
		script: async function* () {
			yield { type: "start", partial: assistantMsg({ stopReason: "pending" }) };
			yield { type: "error", reason: "error", error: assistantMsg({ stopReason: "error", errorMessage: "secret-provider-diagnostic" }) };
		},
	});
	const denied = [];
	const lifecycle = { captured: () => {}, noDispatch: (k) => denied.push(k) };
	const result = await nativeSubscriptionStream(provider, () => false, lifecycle, { bridge })(logicalModel, context(), {}).result();
	assert.equal(result.stopReason, "error");
	assert.ok(!result.errorMessage.includes("secret-provider-diagnostic"), "raw provider text redacted");
	assert.match(result.errorMessage, /Grok request failed/);
	assert.equal(usageWasAdmitted(result.usage), false, "pre-commit failure usage marked unadmitted");
	assert.deepEqual(denied, ["other"], "foreground request denial kind is other");
});

test("stream ending without a terminal event is an error, never success (stream.ts:81)", async () => {
	const { bridge, logicalModel, nativeModel } = await setup();
	const provider = fakeProvider({
		id: "xai", models: [nativeModel],
		script: async function* () { yield { type: "start", partial: assistantMsg({ stopReason: "pending" }) }; },
	});
	const result = await nativeSubscriptionStream(provider, () => false, undefined, { bridge })(logicalModel, context(), {}).result();
	assert.equal(result.stopReason, "error");
	assert.match(result.errorMessage, /No API-key fallback was used\./);
});

test("nativeSubscriptionError mapping table (stream.ts:9-18)", () => {
	const suffix = " No API-key fallback was used.";
	assert.equal(nativeSubscriptionError("xai-subscription", "background use disabled"), `Grok background use is off in this app. Enable it in Providers to run this work.${suffix}`);
	assert.equal(nativeSubscriptionError("xai-subscription", "429 quota"), `Grok usage limit reached. Check your provider account and try again later.${suffix}`);
	assert.equal(nativeSubscriptionError("github-copilot-subscription", "token expired, refresh failed"), `GitHub Copilot authorization could not be refreshed. Retry or reconnect in Providers.${suffix}`);
	assert.equal(nativeSubscriptionError("xai-subscription", "connection closed"), `Grok request cancelled or connection closed.${suffix}`);
	assert.equal(nativeSubscriptionError("xai-subscription", "catalog changed"), `The selected Grok model or connection is unavailable. Refresh Providers and explicitly choose an available model.${suffix}`);
	assert.equal(nativeSubscriptionError("xai-subscription", "weird"), `Grok request failed. Check the connection, account access and provider limits, then retry.${suffix}`);
	assert.match(nativeSubscriptionError("openai", "weird"), /^Subscription request failed\./, "unknown logical id falls back to the Subscription label");
});

test("history law: foreign signatures stripped, own logical signatures retained + repointed (subscription-stream.test.ts:105-115)", () => {
	const native = { id: "grok-fixture", api: "openai-responses", provider: "xai", name: "Grok Fixture", input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
	const logical = { ...native, provider: "xai-subscription" };
	const usage = { input: 1, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 1, cost: { ...zeroCost } };
	const foreign = { role: "assistant", provider: "xai", api: native.api, model: native.id, timestamp: 0, stopReason: "stop", usage, content: [{ type: "thinking", thinking: "", thinkingSignature: '{"encrypted_content":"private-api-signature"}', redacted: true }] };
	const own = { ...foreign, provider: "xai-subscription", content: [{ type: "thinking", thinking: "", thinkingSignature: '{"encrypted_content":"own-signature"}', redacted: true }] };
	const transformed = subscriptionHistory(normalizeContext({ messages: [foreign, own] }), logical, "xai");
	assert.deepEqual(transformed.messages[0].content, [], "API-key history identity is not rewritten to subscription");
	assert.equal(transformed.messages[1].provider, "xai", "own-logical history repointed at the native id");
	assert.equal(transformed.messages[1].content[0].type, "thinking", "own reasoning signature retained");
	assert.equal(foreign.content.length, 1, "source history intact");
});

test("cycle integration: staged commit precedes fetch; background denial resumes foreground", async () => {
	// Leg 1: staged commit fires before the delegate fetch.
	{
		const { bridge, logicalModel, nativeModel } = await setup();
		const order = [];
		const purpose = { background: true };
		const cycle = new SubscriptionRequestCycle({
			initialMessages: [{ id: "seed", role: "user", content: "hi", timestamp: 1 }],
			staged: [{ id: "auto", role: "custom", customType: "subagent-steer", content: "job", timestamp: 2 }],
			foregroundOwed: false,
			purpose,
			scopeCurrent: (s) => bridge.admissionCurrent("xai", s),
			commitStaged: () => order.push("commitStaged"),
			restoreAutomatic: () => order.push("restore"),
		});
		const provider = fakeProvider({ id: "xai", models: [nativeModel], script: fetchDoneScript });
		const result = await nativeSubscriptionStream(provider, () => purpose.background, cycle, { bridge })(logicalModel, context(), {
			fetch: async (input, init) => { order.push("fetch"); return new Response("ok"); },
		}).result();
		assert.equal(result.stopReason, "stop");
		assert.deepEqual(order, ["commitStaged", "fetch"], "durable commit strictly before dispatch");
		assert.equal(await cycle.admission, true);
	}
	// Leg 2: background denial at lease → finish resumes foreground;
	// second attempt leases foreground (purpose flipped) and succeeds.
	{
		let denyBackground = true;
		const owner = fakeOwner({});
		owner.lease = async (scope, background) => {
			owner.state.leases.push({ scope, background });
			if (background && denyBackground) {
				denyBackground = false;
				owner.state.allowBackgroundUse = false;
				owner.state.revision++;
				throw new Error("background");
			}
			return { scope, auth: { apiKey: "fixture-oauth-only" } };
		};
		const bridge = new NativeSubscriptionBridge({ owner });
		await bridge.refreshModels();
		const logicalModel = bridge.model("xai-subscription", "grok-fixture");
		const nativeModel = { id: "grok-fixture", api: "openai-responses", provider: "xai", name: "Grok Fixture", input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
		const provider = fakeProvider({ id: "xai", models: [nativeModel], script: fetchDoneScript });
		const purpose = { background: true };
		const cycle = new SubscriptionRequestCycle({
			initialMessages: [{ id: "seed", role: "user", content: "hi", timestamp: 1 }],
			staged: [{ id: "auto", role: "custom", customType: "subagent-steer", content: "job", timestamp: 2 }],
			foregroundOwed: true,
			purpose,
			scopeCurrent: (s) => bridge.admissionCurrent("xai", s),
			commitStaged: () => { throw new Error("must not commit on denied lease"); },
			restoreAutomatic: () => { owner.state.allowBackgroundUse = true; owner.state.revision++; },
		});
		const releasedTypes = [];
		cycle.bindRelease((e) => releasedTypes.push(e.type));
		cycle.hold({ type: "turn_start" });
		const first = await nativeSubscriptionStream(provider, () => purpose.background, cycle, { bridge })(logicalModel, context(), {
			fetch: async () => new Response("ok"),
		}).result();
		assert.equal(first.stopReason, "aborted", "denial refresh aborts own background controller (see lease-failure test note)");
		assert.equal(cycle.deniedBeforeDispatch, true);
		assert.equal(usageWasAdmitted(first.usage), false, "denied-before-dispatch usage marked");
		const outcome = await cycle.finishNativeCycle([{ id: "seed", role: "user", content: "hi", timestamp: 1 }]);
		assert.equal(outcome.action, "resumeForeground");
		assert.equal(purpose.background, false);
		assert.deepEqual(releasedTypes, [], "held turn_start retained for the resumed turn, not leaked");
		// Leg 2 foreground dispatch.
		cycle.hold({ type: "turn_start" });
		const second = await nativeSubscriptionStream(provider, () => purpose.background, cycle, { bridge })(logicalModel, context(), {
			fetch: async () => new Response("ok"),
		}).result();
		assert.equal(second.stopReason, "stop");
		assert.equal(await cycle.admission, false, "admission resolved false at denial (queue deferral installed)");
	}
});
