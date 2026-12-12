// NativeSubscriptionBridge parity tests (S2b).
// Oracle: learnharness/src/agent/subscription-bridge.ts:16-139 and
// the consent/catalog cases in tests/subscription-stream.test.ts
// (:41-46 catalog separation, :105-123 invalidation). Fake in-process
// owner only — no network, no credentials.
import { test } from "node:test";
import assert from "node:assert/strict";
import { NativeSubscriptionBridge, nativeSubscriptionId, NATIVE_SUBSCRIPTIONS } from "../src/native-bridge.mjs";

const XAI_MODEL = { id: "grok-fixture", api: "openai-responses", provider: "xai", name: "Grok Fixture", input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };
const FOREIGN_MODEL = { ...XAI_MODEL, id: "foreign-fixture", provider: "github-copilot" };

function fakeOwner(overrides = {}) {
	const state = {
		allowBackgroundUse: true,
		epoch: 1,
		authorityRevision: 1,
		revision: 1,
		connectionId: "conn-xai",
		leases: [],
		catalog: [XAI_MODEL, FOREIGN_MODEL],
		...overrides,
	};
	const statusFor = (providerId, over = {}) => ({
		providerId, available: true, connected: true, pending: false,
		allowBackgroundUse: providerId === "xai" ? state.allowBackgroundUse : true,
		connectionId: providerId === "xai" ? state.connectionId : `conn-${providerId}`,
		epoch: state.epoch, authorityRevision: state.authorityRevision, revision: state.revision,
		...over,
	});
	return {
		state,
		statusFor,
		snapshot: async () => {
			if (state.snapshotError) throw state.snapshotError;
			return {
				statuses: [statusFor("xai"), statusFor("github-copilot")],
				models: { xai: state.catalog, "github-copilot": [] },
			};
		},
		lease: async (scope, background) => {
			state.leases.push({ scope, background });
			if (state.leaseError) throw state.leaseError;
			return { scope: state.leaseScope ?? scope, auth: state.auth ?? { apiKey: "fixture-oauth-only" } };
		},
	};
}

async function refreshedBridge(overrides) {
	const owner = fakeOwner(overrides);
	const bridge = new NativeSubscriptionBridge({ owner });
	await bridge.refreshModels();
	return { bridge, owner };
}

test("logical id mapping + catalog separation (subscription-stream.test.ts:41-46)", async () => {
	assert.equal(nativeSubscriptionId("xai-subscription"), "xai");
	assert.equal(nativeSubscriptionId("github-copilot-subscription"), "github-copilot");
	assert.equal(nativeSubscriptionId("xai"), undefined, "native id is not a logical id");
	assert.deepEqual(NATIVE_SUBSCRIPTIONS.map((p) => p.logicalId), ["github-copilot-subscription", "xai-subscription"]);
	const { bridge } = await refreshedBridge();
	const model = bridge.model("xai-subscription", "grok-fixture");
	assert.equal(model.provider, "xai-subscription", "snapshot model re-pointed at the logical id (bridge.ts:44)");
	assert.equal(bridge.model("xai", "grok-fixture"), undefined, "native provider id does not resolve through the bridge catalog");
	assert.equal(bridge.model("xai-subscription", "foreign-fixture"), undefined, "models carrying another provider are filtered out (:44)");
});

test("connected/background-allowed matrix (bridge.ts:97-101)", async () => {
	const { bridge, owner } = await refreshedBridge();
	assert.equal(bridge.connected("xai"), true);
	assert.equal(bridge.backgroundAllowed("xai"), true);
	assert.equal(bridge.connected("github-copilot"), true);
	owner.state.allowBackgroundUse = false;
	owner.state.revision++;
	await bridge.refreshModels();
	assert.equal(bridge.connected("xai"), true, "consent off does not disconnect");
	assert.equal(bridge.backgroundAllowed("xai"), false);
	assert.equal(bridge.backgroundAllowed("github-copilot"), true, "consent is per-provider");
});

test("scope capture, currency and admission adapters (bridge.ts:105-120)", async () => {
	const { bridge } = await refreshedBridge();
	const scope = bridge.scope("xai", "grok-fixture");
	assert.deepEqual(scope, { providerId: "xai", connectionId: "conn-xai", epoch: 1, authorityRevision: 1, selectedModelId: "grok-fixture" });
	assert.equal(bridge.scopeCurrent(scope), true);
	assert.throws(() => bridge.scope("xai", "nope"), /Subscription model catalog unavailable/);
	// Admission-scope compatibility shape: accountId is the connectionId.
	const admission = bridge.admissionScope(scope);
	assert.deepEqual(admission, { accountId: "conn-xai", epoch: 1, authorityRevision: 1, selectedModelId: "grok-fixture" });
	assert.equal(bridge.admissionCurrent("xai", admission), true);
	assert.equal(bridge.admissionCurrent("github-copilot", admission), false, "provider-specific currency");
	assert.equal(bridge.admissionCurrent("xai", { ...admission, authorityRevision: 2 }), false);
});

test("lease re-validates currency + returned scope + auth shape (bridge.ts:121-126)", async () => {
	{
		const { bridge, owner } = await refreshedBridge();
		const scope = bridge.scope("xai", "grok-fixture");
		const auth = await bridge.lease(scope, true);
		assert.equal(auth.apiKey, "fixture-oauth-only");
		assert.deepEqual(owner.state.leases[0].scope, scope);
		assert.equal(owner.state.leases[0].background, true);
	}
	{
		// Owner returns a different scope than leased.
		const owner = fakeOwner();
		const realLease = owner.lease;
		owner.lease = async (s, b) => ({ ...(await realLease(s, b)), scope: { ...s, connectionId: "someone-else" } });
		const bridge = new NativeSubscriptionBridge({ owner });
		await bridge.refreshModels();
		await assert.rejects(() => bridge.lease(bridge.scope("xai", "grok-fixture"), false), /lease is stale/);
	}
	{
		// Empty auth (no apiKey, no headers) is stale — never ambient fallback.
		const { bridge } = await refreshedBridge({ auth: {} });
		await assert.rejects(() => bridge.lease(bridge.scope("xai", "grok-fixture"), false), /lease is stale/);
	}
	{
		// Stale scope refuses before the owner is consulted.
		const { bridge, owner } = await refreshedBridge();
		const scope = { ...bridge.scope("xai", "grok-fixture"), epoch: 99 };
		await assert.rejects(() => bridge.lease(scope, false), /Subscription connection changed/);
		assert.equal(owner.state.leases.length, 0);
	}
});

test("denial classification matrix (bridge.ts:131-139)", async () => {
	const { bridge, owner } = await refreshedBridge();
	const scope = bridge.scope("xai", "grok-fixture");
	const idle = () => bridge.abortController("xai", true).controller;

	assert.equal(await bridge.denial(scope, idle(), true, true), "all", "caller abort");
	{
		const { controller } = bridge.abortController("xai", true);
		controller.abort("all");
		assert.equal(await bridge.denial(scope, controller, false, true), "all");
	}
	assert.equal(await bridge.denial(undefined, idle(), false, true), "other", "missing scope");
	{
		const { controller } = bridge.abortController("xai", true);
		controller.abort("background");
		assert.equal(await bridge.denial(scope, controller, false, true), "background", "controller background reason");
	}
	assert.equal(await bridge.denial(scope, idle(), false, false), "other", "foreground never background");
	assert.equal(await bridge.denial(scope, idle(), false, true), "other", "consent still on at fresh snapshot");
	// Consent revoked: fresh snapshot decides background.
	owner.state.allowBackgroundUse = false;
	owner.state.revision++;
	assert.equal(await bridge.denial(scope, idle(), false, true), "background");
	// Authority moved between entry check and fresh snapshot: all.
	owner.state.allowBackgroundUse = true;
	owner.state.epoch = 2;
	owner.state.revision++;
	assert.equal(await bridge.denial(scope, idle(), false, true), "all", "scope stale after refresh");
});

test("consent revocation aborts only that provider's background controllers (subscription-stream.test.ts:116-123)", async () => {
	const { bridge, owner } = await refreshedBridge();
	const foreground = bridge.abortController("xai", false);
	const background = bridge.abortController("xai", true);
	const other = bridge.abortController("github-copilot", true);
	owner.state.allowBackgroundUse = false;
	owner.state.revision++;
	await bridge.refreshModels();
	assert.equal(foreground.controller.signal.aborted, false, "foreground survives revocation");
	assert.equal(background.controller.signal.aborted, true);
	assert.equal(background.controller.signal.reason, "background");
	assert.equal(other.controller.signal.aborted, false, "other provider untouched");
	foreground.release(); background.release(); other.release();
});

test("connection change aborts all of that provider's controllers and restales scope (bridge.ts:36-40)", async () => {
	const { bridge, owner } = await refreshedBridge();
	const scope = bridge.scope("xai", "grok-fixture");
	const foreground = bridge.abortController("xai", false);
	const other = bridge.abortController("github-copilot", true);
	owner.state.connectionId = "conn-new";
	owner.state.revision++;
	await bridge.refreshModels();
	assert.equal(foreground.controller.signal.aborted, true);
	assert.equal(foreground.controller.signal.reason, "all");
	assert.equal(other.controller.signal.aborted, false);
	assert.equal(bridge.scopeCurrent(scope), false, "old connection scope is stale");
	foreground.release(); other.release();
});

test("stale revisions are ignored; listeners fire only on accepted change", async () => {
	const { bridge, owner } = await refreshedBridge();
	let heard = 0;
	const off = bridge.onChange(() => heard++);
	const stale = await owner.snapshot();
	stale.statuses.forEach((s) => { s.revision = 0; });
	bridge.acceptSnapshot(stale);
	assert.equal(heard, 0, "lower-revision snapshot ignored (:35)");
	owner.state.revision++;
	await bridge.refreshModels();
	assert.equal(heard, 1);
	off();
	owner.state.revision++;
	await bridge.refreshModels();
	assert.equal(heard, 1, "unsubscribed listener not fired");
});

test("snapshot failure invalidates everything and notifies; null owner refuses silently", async () => {
	{
		const { bridge, owner } = await refreshedBridge();
		const controller = bridge.abortController("xai", false);
		let heard = 0;
		bridge.onChange(() => heard++);
		owner.state.snapshotError = new Error("owner down");
		await bridge.refreshModels();
		assert.equal(controller.controller.signal.aborted, true);
		assert.equal(controller.controller.signal.reason, "all");
		assert.equal(bridge.models().length, 0);
		assert.equal(bridge.connected("xai"), false);
		assert.equal(heard, 1);
		controller.release();
	}
	{
		const bridge = new NativeSubscriptionBridge({ owner: null });
		await bridge.refreshModels();
		assert.deepEqual(bridge.models(), []);
		assert.equal(bridge.connected("xai"), false);
		assert.equal(bridge.backgroundAllowed("xai"), false);
	}
});
