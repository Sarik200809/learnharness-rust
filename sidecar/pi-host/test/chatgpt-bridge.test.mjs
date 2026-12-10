// ChatGPTBridge parity tests (S2a).
// Oracle: learnharness/src/agent/chatgpt-bridge.ts:84-148 and the
// consent/catalog cases in tests/chatgpt-stream.test.ts:59-64,238-245,
// 332-337. Fake in-process owner only — no network, no credentials.
import { test } from "node:test";
import assert from "node:assert/strict";
import { ChatGPTBridge } from "../src/chatgpt-bridge.mjs";

const SUPPORTED = [
	{ id: "gpt-5", api: "openai-responses", provider: "openai", name: "GPT-5", input: ["text", "image"], contextWindow: 400000, maxTokens: 128000, cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, compat: {} },
	{ id: "gpt-5-chat", api: "openai-completions", provider: "openai", name: "GPT-5 Chat", input: ["text"], contextWindow: 400000, maxTokens: 128000, cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0 }, compat: {} },
];

function fakeOwner(overrides = {}) {
	let revision = 0;
	const state = {
		allowBackgroundUse: true,
		epoch: 1,
		authorityRevision: 1,
		leases: [],
		...overrides,
	};
	const stamp = () => ({ epoch: state.epoch, authorityRevision: state.authorityRevision, revision: ++revision });
	const statusValue = () => ({
		available: true, pending: false, allowBackgroundUse: state.allowBackgroundUse, activeId: "acct",
		accounts: [{ id: "acct", email: "a@example.invalid", registration: "reg-1", connected: true, planEnabled: true }],
		error: null,
	});
	return {
		state,
		status: async () => ({ ...stamp(), status: statusValue() }),
		models: async () => ({
			...stamp(), status: statusValue(), accountId: "acct",
			models: state.catalog ?? [{ id: "gpt-5", name: "GPT-5" }, { id: "unknown-model", name: "Do not invent" }],
		}),
		lease: async (background, expected) => {
			state.leases.push({ background, expected });
			if (state.leaseError) throw state.leaseError;
			return { ...stamp(), accessToken: state.accessToken ?? "oauth-token-1", accountId: "acct" };
		},
	};
}

async function refreshedBridge(overrides) {
	const owner = fakeOwner(overrides);
	const bridge = new ChatGPTBridge({ owner, supportedModels: () => SUPPORTED });
	await bridge.refreshModels();
	return { bridge, owner };
}

test("refresh intersects the supported catalog without inventing capabilities", async () => {
	const { bridge } = await refreshedBridge();
	assert.equal(bridge.models().length, 1, "unknown-catalog model dropped, completions-api twin not matched");
	const m = bridge.model("gpt-5");
	assert.equal(m.provider, "chatgpt");
	assert.equal(m.name, "GPT-5");
	assert.equal(m.contextWindow, 400000, "known limits preserved");
	assert.equal(m.headers, undefined);
	assert.equal(m.samplingParams, undefined);
	assert.deepEqual(m.cost, { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 });
	assert.equal(bridge.model("unknown-model"), undefined);
});

test("connected/background-allowed matrix (bridge.ts:84-85)", async () => {
	const { bridge, owner } = await refreshedBridge();
	assert.equal(bridge.connected(), true);
	assert.equal(bridge.backgroundAllowed(), true);
	owner.state.allowBackgroundUse = false;
	await bridge.refreshModels();
	assert.equal(bridge.connected(), true, "consent off does not disconnect");
	assert.equal(bridge.backgroundAllowed(), false);
});

test("scope capture and currency (bridge.ts:89-97)", async () => {
	const { bridge } = await refreshedBridge();
	const scope = bridge.scope("gpt-5");
	assert.deepEqual(scope, { accountId: "acct", epoch: 1, authorityRevision: 1, selectedModelId: "gpt-5" });
	assert.equal(bridge.scopeCurrent(scope), true);
	assert.throws(() => bridge.scope("nope"), /catalog is unavailable/);
	// Authority change (packet with higher epoch) stales the scope.
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 2, authorityRevision: 2, revision: 100 },
		status: { available: true, pending: false, allowBackgroundUse: true, activeId: "acct", accounts: [{ id: "acct", connected: true, planEnabled: true }], error: null },
		invalidate: "all",
	});
	assert.equal(bridge.scopeCurrent(scope), false);
	assert.equal(bridge.model("gpt-5"), undefined, "full invalidation clears catalog capabilities");
});

test("lease re-validates stamp/scope and refuses API-key-shaped tokens (bridge.ts:98-103)", async () => {
	{
		const { bridge, owner } = await refreshedBridge();
		const scope = bridge.scope("gpt-5");
		const lease = await bridge.lease(scope, true);
		assert.equal(lease.accessToken, "oauth-token-1");
		assert.deepEqual(owner.state.leases[0].expected, { expectedAccountId: "acct", expectedAuthorityRevision: 1, selectedModelId: "gpt-5" });
		assert.equal(owner.state.leases[0].background, true);
	}
	{
		const { bridge } = await refreshedBridge({ accessToken: "sk-ambient-key" });
		await assert.rejects(() => bridge.lease(bridge.scope("gpt-5"), false), /lease is stale/, "sk- tokens are never leased (no ambient fallback)");
	}
	{
		// Owner returns a mismatched account.
		const owner = fakeOwner();
		const realLease = owner.lease;
		owner.lease = async (b, e) => ({ ...(await realLease(b, e)), accountId: "someone-else" });
		const bridge = new ChatGPTBridge({ owner, supportedModels: () => SUPPORTED });
		await bridge.refreshModels();
		await assert.rejects(() => bridge.lease(bridge.scope("gpt-5"), false), /lease is stale/);
	}
});

test("denial classification matrix (bridge.ts:105-114)", async () => {
	const { bridge, owner } = await refreshedBridge();
	const scope = bridge.scope("gpt-5");
	const idle = () => bridge.abortController(true).controller;

	// Caller abort or controller reason "all" ⇒ all.
	assert.equal(await bridge.denial(scope, idle(), true, true), "all");
	{
		const { controller } = bridge.abortController(true);
		controller.abort("all");
		assert.equal(await bridge.denial(scope, controller, false, true), "all");
	}
	// Missing scope ⇒ other.
	assert.equal(await bridge.denial(undefined, idle(), false, true), "other");
	// Controller background reason ⇒ background (consent revocation mid-turn).
	{
		const { controller } = bridge.abortController(true);
		controller.abort("background");
		assert.equal(await bridge.denial(scope, controller, false, true), "background");
	}
	// Foreground request, no controller reason ⇒ other (never background).
	assert.equal(await bridge.denial(scope, idle(), false, false), "other");
	// Background request + consent still on at fresh status ⇒ other.
	assert.equal(await bridge.denial(scope, idle(), false, true), "other");
	// Background request + consent revoked at fresh status ⇒ background.
	owner.state.allowBackgroundUse = false;
	// acceptStatus on the denial's status read clears catalog only on
	// epoch/authority/active change — consent flip alone keeps catalog.
	assert.equal(await bridge.denial(scope, idle(), false, true), "background");
	// Status read failure ⇒ other ("safe status confirmation" only).
	owner.state.allowBackgroundUse = true;
	const failing = fakeOwner();
	failing.status = async () => { throw new Error("owner down"); };
	const b2 = new ChatGPTBridge({ owner: failing, supportedModels: () => SUPPORTED });
	await b2.refreshModels();
	assert.equal(await b2.denial(b2.scope("gpt-5"), b2.abortController(true).controller, false, true), "other");
});

test("state packets: background invalidation aborts only background controllers (chatgpt-stream.test.ts:238)", async () => {
	const { bridge } = await refreshedBridge();
	const foreground = bridge.abortController(false);
	const background = bridge.abortController(true);
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 1, authorityRevision: 1, revision: 50 },
		status: bridge.status(),
		invalidate: "background",
	});
	assert.equal(foreground.controller.signal.aborted, false);
	assert.equal(background.controller.signal.aborted, true);
	assert.equal(background.controller.signal.reason, "background");
});

test("state packets: full invalidation aborts all controllers and clears capabilities (chatgpt-stream.test.ts:332)", async () => {
	const { bridge } = await refreshedBridge();
	const foreground = bridge.abortController(false);
	const background = bridge.abortController(true);
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 2, authorityRevision: 2, revision: 60 },
		status: { available: false, pending: false, allowBackgroundUse: true, activeId: null, accounts: [], error: null },
		invalidate: "all",
	});
	assert.equal(foreground.controller.signal.aborted, true);
	assert.equal(background.controller.signal.aborted, true);
	assert.equal(foreground.controller.signal.reason, "all");
	assert.equal(bridge.models().length, 0);
});

test("stale packets (lower revision) are ignored; listeners fire on accept", async () => {
	const { bridge } = await refreshedBridge();
	let heard = 0;
	const off = bridge.onChange(() => heard++);
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 1, authorityRevision: 1, revision: 0 }, // older than refresh stamps
		status: bridge.status(),
		invalidate: "background",
	});
	assert.equal(heard, 0, "stale revision ignored");
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 1, authorityRevision: 1, revision: 500 },
		status: bridge.status(),
		invalidate: "none",
	});
	assert.equal(heard, 1);
	off();
	bridge.applyStatePacket({
		kind: "state",
		stamp: { epoch: 1, authorityRevision: 1, revision: 501 },
		status: bridge.status(),
		invalidate: "none",
	});
	assert.equal(heard, 1, "unsubscribed listener not fired");
});
