// Native file-owner READ-path parity tests (S2b stub, DD-3).
// Oracle: learnharness/electron/subscriptions.cjs statusOf :58-68,
// snapshot :69-71, catalog :73-79, current :130-132, lease :226-234,
// resolveAuth :188-207, validEndpoint :39-47; subscription-store.cjs
// validateCredential :9-16, validateState :27-33, fileStore.read
// :37-44. Temp credential files only (0600, the TS custody law) —
// fake providers only, no network, no writes asserted anywhere.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import {
	createFileNativeOwner, nativeCredentialsPath, validateNativeState,
	validateNativeCredential, validNativeEndpoint, safeHttps, safeDomain,
	NATIVE_OWNER_MESSAGES,
} from "../src/native-owner.mjs";

const UUID = "123e4567-e89b-42d3-a456-426614174000";

const xaiModel = (id, api) => ({ id, api, provider: "xai", name: id, input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } });
const copilotModel = { id: "copilot-fixture", api: "openai-completions", provider: "github-copilot", name: "Copilot Fixture", input: ["text"], contextWindow: 1000, maxTokens: 100, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } };

function fakeProvider(id, models, opts = {}) {
	const provider = {
		id,
		name: id,
		getModels: () => models,
		auth: { oauth: { toAuth: opts.toAuth ?? (async (cred) => ({ apiKey: cred.access, ...(opts.toAuthExtra ?? {}) })) } },
	};
	if (opts.filterModels) provider.filterModels = opts.filterModels;
	return provider;
}

const credential = (overrides = {}) => ({
	type: "oauth", access: "fixture-access", refresh: "fixture-refresh",
	expires: Date.now() + 3600_000, ...overrides,
});
const stateFor = (overrides = {}) => ({
	version: 1, allowBackgroundUse: true, connectionId: UUID, credential: credential(), ...overrides,
});

/** Write `<providerId>-credentials.json` (mode 0600 unless overridden) for each entry. */
function withFiles(entries, fn) {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-native-owner-"));
	for (const [providerId, value] of Object.entries(entries)) {
		if (value === null) continue;
		fs.writeFileSync(path.join(dir, `${providerId}-credentials.json`), JSON.stringify(value.state), { mode: value.mode ?? 0o600 });
	}
	const ownerFor = (providers) => createFileNativeOwner({
		fileFor: (providerId) => path.join(dir, `${providerId}-credentials.json`),
		providerFor: (providerId) => providers[providerId],
	});
	return Promise.resolve()
		.then(() => fn({ dir, ownerFor }))
		.finally(() => fs.rmSync(dir, { recursive: true, force: true }));
}

const defaultProviders = () => ({
	xai: fakeProvider("xai", [xaiModel("grok-fixture", "openai-responses"), xaiModel("grok-legacy", "openai-completions"), xaiModel("bad-api", "bedrock-conformance")]),
	"github-copilot": fakeProvider("github-copilot", [copilotModel]),
});

const scopeFrom = (snapshot, providerId, selectedModelId) => {
	const s = snapshot.statuses.find((x) => x.providerId === providerId);
	return { providerId, connectionId: s.connectionId, epoch: s.epoch, authorityRevision: s.authorityRevision, selectedModelId };
};

test("missing credential files read as available-but-unconnected (and create nothing)", async () => {
	await withFiles({}, async ({ dir, ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		for (const providerId of ["xai", "github-copilot"]) {
			const s = snapshot.statuses.find((x) => x.providerId === providerId);
			assert.equal(s.available, true, "ENOENT default state is available (subscription-store.cjs:43)");
			assert.equal(s.connected, false);
			assert.equal(s.allowBackgroundUse, true);
			assert.equal(s.connectionId, null);
			assert.deepEqual(snapshot.models[providerId], []);
		}
		assert.equal(fs.existsSync(path.join(dir, "xai-credentials.json")), false, "read-only owner never creates the file");
	});
});

test("snapshot mirrors statusOf + catalog derivation (APIS gate, copilot availableModelIds leg)", async () => {
	await withFiles({
		xai: { state: stateFor() },
		"github-copilot": { state: stateFor() }, // no availableModelIds
	}, async ({ ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		const xai = snapshot.statuses.find((s) => s.providerId === "xai");
		assert.equal(xai.connected, true);
		assert.equal(xai.connectionId, UUID);
		assert.equal(xai.epoch, 0, "read-only epoch never bumps (header note)");
		assert.equal(xai.authorityRevision, 1, "first non-empty catalog derivation bumps it (subscriptions.cjs:78)");
		assert.deepEqual(snapshot.models.xai.map((m) => m.id), ["grok-fixture", "grok-legacy"], "unsupported-api model dropped (subscriptions.cjs:9,74)");
		const copilot = snapshot.statuses.find((s) => s.providerId === "github-copilot");
		assert.equal(copilot.connected, true);
		assert.deepEqual(snapshot.models["github-copilot"], [], "copilot without availableModelIds catalogs nothing (:76)");
		// Unchanged re-snapshot: authorityRevision stable.
		const again = await owner.snapshot();
		assert.equal(again.statuses.find((s) => s.providerId === "xai").authorityRevision, xai.authorityRevision);
	});
});

test("copilot catalog honors availableModelIds + provider filterModels", async () => {
	await withFiles({
		"github-copilot": { state: stateFor({ credential: credential({ availableModelIds: ["copilot-fixture", "other"] }) }) },
	}, async ({ ownerFor }) => {
		const providers = {
			"github-copilot": fakeProvider("github-copilot", [copilotModel, { ...copilotModel, id: "copilot-hidden" }], {
				filterModels: (models, cred) => models.filter((m) => cred.availableModelIds.includes(m.id)),
			}),
		};
		const owner = ownerFor(providers);
		const snapshot = await owner.snapshot();
		assert.deepEqual(snapshot.models["github-copilot"].map((m) => m.id), ["copilot-fixture"]);
		const lease = await owner.lease(scopeFrom(snapshot, "github-copilot", "copilot-fixture"), false);
		assert.equal(lease.auth.apiKey, "fixture-access");
	});
});

test("consent-off file: connected but background refused at lease; foreground leases", async () => {
	await withFiles({ xai: { state: stateFor({ allowBackgroundUse: false }) } }, async ({ ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		assert.equal(snapshot.statuses.find((s) => s.providerId === "xai").allowBackgroundUse, false);
		const scope = scopeFrom(snapshot, "xai", "grok-fixture");
		await assert.rejects(() => owner.lease(scope, true), (e) => e.code === "background");
		const lease = await owner.lease(scope, false);
		assert.deepEqual(lease.scope, scope);
		assert.notEqual(lease.scope, scope, "returned scope is a clone (subscriptions.cjs:233)");
		assert.equal(lease.auth.apiKey, "fixture-access");
	});
});

test("expired credential fails closed as refresh without calling toAuth (no refresh grant in S2b)", async () => {
	let toAuthCalls = 0;
	const providers = { xai: fakeProvider("xai", [xaiModel("grok-fixture", "openai-responses")], {
		toAuth: async () => { toAuthCalls++; return { apiKey: "should-not-leak" }; },
	}) };
	await withFiles({ xai: { state: stateFor({ credential: credential({ expires: Date.now() - 1000 }) }) } }, async ({ ownerFor }) => {
		const owner = ownerFor(providers);
		const snapshot = await owner.snapshot();
		await assert.rejects(
			() => owner.lease(scopeFrom(snapshot, "xai", "grok-fixture"), false),
			(e) => e.code === "refresh",
		);
		assert.equal(toAuthCalls, 0);
	});
});

test("invalid endpoint surfaces as refresh (TS resolveAuth catch mapping :197,:204-205)", async () => {
	for (const baseUrl of ["https://evil.example/v1", "http://api.x.ai/v1", "https://api.x.ai/v2"]) {
		const providers = { xai: fakeProvider("xai", [xaiModel("grok-fixture", "openai-responses")], {
			toAuth: async () => ({ apiKey: "fixture-access", baseUrl }),
		}) };
		await withFiles({ xai: { state: stateFor() } }, async ({ ownerFor }) => {
			const owner = ownerFor(providers);
			const snapshot = await owner.snapshot();
			await assert.rejects(
				() => owner.lease(scopeFrom(snapshot, "xai", "grok-fixture"), false),
				(e) => e.code === "refresh",
				baseUrl,
			);
		});
	}
});

test("toAuth failure maps to refresh; header projection drops non-string values (:198-202)", async () => {
	const failing = { xai: fakeProvider("xai", [xaiModel("grok-fixture", "openai-responses")], {
		toAuth: async () => { throw new Error("provider exploded"); },
	}) };
	await withFiles({ xai: { state: stateFor() } }, async ({ ownerFor }) => {
		const owner = ownerFor(failing);
		const snapshot = await owner.snapshot();
		await assert.rejects(() => owner.lease(scopeFrom(snapshot, "xai", "grok-fixture"), false), (e) => e.code === "refresh");
	});
	const headerful = { xai: fakeProvider("xai", [xaiModel("grok-fixture", "openai-responses")], {
		toAuth: async () => ({ headers: { Authorization: "Bearer h", "x-num": 7, "x-null": null } }),
	}) };
	await withFiles({ xai: { state: stateFor() } }, async ({ ownerFor }) => {
		const owner = ownerFor(headerful);
		const snapshot = await owner.snapshot();
		const lease = await owner.lease(scopeFrom(snapshot, "xai", "grok-fixture"), false);
		assert.deepEqual(lease.auth, { headers: { Authorization: "Bearer h", "x-null": null } });
	});
});

test("lease scope mismatches fail stale; unknown provider fails unavailable", async () => {
	await withFiles({ xai: { state: stateFor() } }, async ({ ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		const good = scopeFrom(snapshot, "xai", "grok-fixture");
		await assert.rejects(() => owner.lease({ ...good, connectionId: "other-conn" }, false), (e) => e.code === "stale");
		await assert.rejects(() => owner.lease({ ...good, authorityRevision: good.authorityRevision + 1 }, false), (e) => e.code === "stale");
		await assert.rejects(() => owner.lease({ ...good, selectedModelId: "nope" }, false), (e) => e.code === "stale");
		await assert.rejects(() => owner.lease({ ...good, providerId: "nope" }, false), (e) => e.code === "unavailable");
	});
});

test("invalid credential record (native law: allowBackgroundUse must be boolean) fails storage in status, stale at lease", async () => {
	const bad = stateFor();
	delete bad.allowBackgroundUse; // subscription-store.cjs:28 requires the boolean
	await withFiles({ xai: { state: bad } }, async ({ ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		const s = snapshot.statuses.find((x) => x.providerId === "xai");
		assert.equal(s.available, false);
		assert.equal(s.error, NATIVE_OWNER_MESSAGES.storage);
		assert.deepEqual(snapshot.models.xai, []);
		await assert.rejects(
			() => owner.lease({ providerId: "xai", connectionId: UUID, epoch: 0, authorityRevision: 1, selectedModelId: "grok-fixture" }, false),
			(e) => e.code === "stale",
		);
	});
	assert.throws(() => validateNativeState("xai", bad), (e) => e.code === "storage");
	assert.throws(() => validateNativeState("xai", stateFor({ connectionId: "not-a-uuid" })), (e) => e.code === "storage");
	assert.throws(() => validateNativeState("xai", { version: 1, allowBackgroundUse: true, connectionId: UUID }), (e) => e.code === "storage", "connectionId without credential rejected (:30)");
});

test("group/world-readable credential file is refused by the custody guard (subscription-store.cjs:40)", async () => {
	await withFiles({ xai: { state: stateFor(), mode: 0o644 } }, async ({ ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const snapshot = await owner.snapshot();
		const s = snapshot.statuses.find((x) => x.providerId === "xai");
		assert.equal(s.available, false);
		assert.equal(s.error, NATIVE_OWNER_MESSAGES.storage);
	});
});

test("credential/state validation units (subscription-store.cjs:9-33)", () => {
	const good = credential();
	assert.equal(validateNativeCredential("xai", good), good, "valid credential returned as-is");
	assert.throws(() => validateNativeCredential("xai", { ...credential(), access: "" }), (e) => e.code === "storage");
	assert.throws(() => validateNativeCredential("xai", { ...credential(), expires: -1 }), (e) => e.code === "storage");
	assert.throws(() => validateNativeCredential("github-copilot", credential({ enterpriseUrl: "bad domain/x" })), (e) => e.code === "storage");
	assert.throws(() => validateNativeCredential("github-copilot", credential({ availableModelIds: ["ok", ""] })), (e) => e.code === "storage");
	assert.equal(safeHttps("https://api.x.ai/v1"), true);
	assert.equal(safeHttps("https://user:pw@api.x.ai/v1"), false);
	assert.equal(safeHttps("http://api.x.ai/v1"), false);
	assert.equal(safeDomain("acme.ghe.com"), true);
	assert.equal(safeDomain("evil.com@x"), false);
});

test("validNativeEndpoint units (subscriptions.cjs:39-47)", () => {
	assert.equal(validNativeEndpoint("xai", { apiKey: "k" }, undefined), true, "xai default endpoint");
	assert.equal(validNativeEndpoint("xai", { apiKey: "k", baseUrl: "https://api.x.ai/v1/" }, undefined), true, "trailing slash tolerated");
	assert.equal(validNativeEndpoint("xai", { apiKey: "k", baseUrl: "https://api.x.ai/v1?x=1" }, undefined), false);
	assert.equal(validNativeEndpoint("xai", {}, undefined), false, "no credential material");
	assert.equal(validNativeEndpoint("github-copilot", { apiKey: "k" }, undefined), true, "copilot default host");
	assert.equal(validNativeEndpoint("github-copilot", { apiKey: "k", baseUrl: "https://api.business.githubcopilot.com" }, undefined), true);
	assert.equal(validNativeEndpoint("github-copilot", { apiKey: "k", baseUrl: "https://acme.ghe.com" }, credential({ enterpriseUrl: "acme.ghe.com" })), true, "enterprise domain");
	assert.ok(!validNativeEndpoint("github-copilot", { apiKey: "k", baseUrl: "https://acme.ghe.com" }, undefined), "enterprise host needs the credential domain (TS returns falsy undefined here — callers use boolean context, subscriptions.cjs:197)");
});

test("credential path resolution: per-provider override > LH_AUTH_FILE sibling > null", () => {
	assert.equal(nativeCredentialsPath({ LH_XAI_CREDENTIALS_FILE: "/x/c.json", LH_AUTH_FILE: "/y/auth.json" }, "xai"), "/x/c.json");
	assert.equal(nativeCredentialsPath({ LH_AUTH_FILE: "/y/auth.json" }, "github-copilot"), "/y/github-copilot-credentials.json");
	assert.equal(nativeCredentialsPath({}, "xai"), null);
	assert.equal(nativeCredentialsPath({ LH_AUTH_FILE: "" }, "xai"), null);
});

test("revision bumps when the projected status changes (consent flip on disk)", async () => {
	await withFiles({ xai: { state: stateFor() } }, async ({ dir, ownerFor }) => {
		const owner = ownerFor(defaultProviders());
		const first = await owner.snapshot();
		const r1 = first.statuses.find((s) => s.providerId === "xai").revision;
		const again = await owner.snapshot();
		assert.equal(again.statuses.find((s) => s.providerId === "xai").revision, r1, "unchanged file: stable revision");
		fs.writeFileSync(path.join(dir, "xai-credentials.json"), JSON.stringify(stateFor({ allowBackgroundUse: false })), { mode: 0o600 });
		const flipped = await owner.snapshot();
		const s = flipped.statuses.find((x) => x.providerId === "xai");
		assert.equal(s.allowBackgroundUse, false);
		assert.ok(s.revision > r1, "changed projection bumps revision_monotonic");
	});
});
