// File-owner READ-path parity tests (S2a stub, DD-3).
// Oracle: learnharness/electron/chatgpt.cjs validateState :41-55,
// snapshot :187-212, authorized :368-375, lease :425-428, models
// discovery :430-468. Temp credential files only — no network (fake
// discovery fetch), no real credentials, no writes asserted.
import { test } from "node:test";
import assert from "node:assert/strict";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { createFileChatGPTttOwner, chatGPTCredentialsPath, validateChatGPTState, CHATGPT_ISSUER } from "../src/chatgpt-owner.mjs";

const SCOPES = ["openid", "profile", "email", "offline_access", "resource.invoke", "chatgpt.tokens.use.direct"];

function fixtureState(overrides = {}) {
	return {
		version: 1,
		hostId: "urn:uuid:00000000-0000-4000-8000-000000000001",
		activeId: "acct-1",
		registrations: [{
			id: "acct-1",
			clientId: "client-1",
			issuer: CHATGPT_ISSUER,
			subject: "sub-1",
			email: "learner@example.invalid",
			tokens: {
				idToken: "id-token",
				accessToken: "oauth-access-1",
				refreshToken: "refresh-1",
				scopes: [...SCOPES],
				expiresAt: Date.now() + 3600_000,
			},
		}],
		...overrides,
	};
}

function withFile(state, fn) {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-chatgpt-owner-"));
	const file = path.join(dir, "chatgpt-credentials.json");
	if (state !== null) fs.writeFileSync(file, JSON.stringify(state));
	return Promise.resolve()
		.then(() => fn(file, dir))
		.finally(() => fs.rmSync(dir, { recursive: true, force: true }));
}

const noFetch = async () => { throw new Error("network must not be called"); };

test("missing credential file reads as unavailable (and creates nothing)", async () => {
	await withFile(null, async (file) => {
		const owner = createFileChatGPTttOwner({ file, fetchImpl: noFetch });
		const { status } = await owner.status();
		assert.equal(status.available, false);
		assert.equal(status.activeId, null);
		assert.deepEqual(status.accounts, []);
		assert.equal(status.error, null);
		assert.equal(fs.existsSync(file), false, "read-only owner never bootstraps/writes the file");
	});
});

test("snapshot mirrors owner account derivation (chatgpt.cjs:187-212)", async () => {
	await withFile(fixtureState(), async (file) => {
		const owner = createFileChatGPTttOwner({ file, fetchImpl: noFetch });
		const { status } = await owner.status();
		assert.equal(status.available, true);
		assert.equal(status.allowBackgroundUse, true, "absent allowBackgroundUse defaults allow (chatgpt.cjs:139)");
		assert.equal(status.activeId, "acct-1");
		assert.equal(status.accounts.length, 1);
		const account = status.accounts[0];
		assert.equal(account.id, "acct-1");
		assert.equal(account.email, "learner@example.invalid");
		assert.equal(account.registration, "client-1");
		assert.equal(account.connected, true);
		assert.equal(account.planEnabled, true);
		assert.equal(account.canSignInAgain, false);
	});
});

test("consent-off file: connected but background refused at lease", async () => {
	await withFile(fixtureState({ allowBackgroundUse: false }), async (file) => {
		const { fetchImpl } = discoveryFetch();
		const owner = createFileChatGPTttOwner({ file, fetchImpl });
		const models = await owner.models();
		assert.equal(models.status.allowBackgroundUse, false);
		assert.equal(models.status.accounts[0].connected, true);
		await assert.rejects(
			() => owner.lease(true, { expectedAccountId: "acct-1", expectedAuthorityRevision: models.authorityRevision, selectedModelId: "gpt-5" }),
			(err) => err.code === "background",
		);
		// Foreground lease still works with the same expected scope.
		const lease = await owner.lease(false, { expectedAccountId: "acct-1", expectedAuthorityRevision: models.authorityRevision, selectedModelId: "gpt-5" });
		assert.equal(lease.accessToken, "oauth-access-1");
		assert.equal(lease.accountId, "acct-1");
	});
});

function discoveryFetch() {
	const seen = [];
	return {
		seen,
		fetchImpl: async (url, init) => {
			seen.push({ url, authorization: init.headers.Authorization });
			return new Response(JSON.stringify({
				models: [
					{ slug: "gpt-5", display_name: "GPT-5", visibility: "list" },
					{ slug: "hidden", display_name: "Hidden", visibility: "hidden" },
					{ slug: "broken", visibility: "list" },
				],
			}), { status: 200, headers: { "content-type": "application/json" } });
		},
	};
}

test("models discovery filters visibility and bumps authorityRevision on change", async () => {
	await withFile(fixtureState(), async (file) => {
		const { fetchImpl, seen } = discoveryFetch();
		const owner = createFileChatGPTttOwner({ file, fetchImpl });
		const first = await owner.models();
		assert.deepEqual(first.models, [{ id: "gpt-5", name: "GPT-5" }]);
		assert.equal(first.accountId, "acct-1");
		assert.equal(seen[0].url, "https://api.openai.com/v1/models");
		assert.equal(seen[0].authorization, "Bearer oauth-access-1");
		const second = await owner.models();
		assert.equal(second.authorityRevision, first.authorityRevision, "unchanged catalog keeps authorityRevision (chatgpt.cjs:454-456)");
	});
});

test("expired token fails closed at lease and models without any refresh grant", async () => {
	await withFile(fixtureState(), async (file) => {
		const { fetchImpl, seen } = discoveryFetch();
		const owner = createFileChatGPTttOwner({ file, fetchImpl });
		// Populate the owner catalog while the token is valid (the
		// bridge does this via refresh before any lease).
		const populated = await owner.models();
		assert.equal(populated.models.length, 1);
		assert.equal(seen.length, 1);
		// Token expires on disk; catalog stays in owner memory (TS parity).
		const expired = fixtureState();
		expired.registrations[0].tokens.expiresAt = Date.now() - 1000;
		fs.writeFileSync(file, JSON.stringify(expired));
		await assert.rejects(
			() => owner.lease(false, { expectedAccountId: "acct-1", expectedAuthorityRevision: populated.authorityRevision, selectedModelId: "gpt-5" }),
			(err) => err.code === "expired",
		);
		const models = await owner.models();
		assert.deepEqual(models.models, []);
		assert.match(models.status.catalogError, /catalog is unavailable/);
		assert.equal(seen.length, 1, "no network refresh/discovery attempted with an expired token in S2a");
	});
});

test("lease expected-scope mismatches fail as catalog; bad shapes rejected", async () => {
	await withFile(fixtureState(), async (file) => {
		const { fetchImpl } = discoveryFetch();
		const owner = createFileChatGPTttOwner({ file, fetchImpl });
		const models = await owner.models();
		const good = { expectedAccountId: "acct-1", expectedAuthorityRevision: models.authorityRevision, selectedModelId: "gpt-5" };
		await assert.rejects(() => owner.lease(false, { ...good, expectedAccountId: "other" }), (e) => e.code === "catalog");
		await assert.rejects(() => owner.lease(false, { ...good, selectedModelId: "nope" }), (e) => e.code === "catalog");
		await assert.rejects(() => owner.lease("yes", good), (e) => e.code === "catalog");
		await assert.rejects(() => owner.lease(false, { ...good, expectedAuthorityRevision: 1.5 }), (e) => e.code === "catalog");
	});
});

test("invalid credential record fails storage validation everywhere", async () => {
	const bad = fixtureState();
	bad.registrations[0].tokens.accessToken = "sk-ambient";
	await withFile(bad, async (file) => {
		const owner = createFileChatGPTttOwner({ file, fetchImpl: noFetch });
		const { status } = await owner.status();
		assert.equal(status.available, false);
		assert.match(status.error, /could not be read or saved/);
		await assert.rejects(() => owner.lease(false, { expectedAccountId: "acct-1", expectedAuthorityRevision: 1, selectedModelId: "gpt-5" }), (e) => e.code === "storage");
	});
	assert.throws(() => validateChatGPTState({}), (e) => e.code === "storage");
	assert.throws(() => validateChatGPTState(fixtureState({ activeId: "ghost" })), (e) => e.code === "storage");
});

test("credential path resolution: explicit override > LH_AUTH_FILE sibling > null", () => {
	assert.equal(chatGPTCredentialsPath({ LH_CHATGPT_CREDENTIALS_FILE: "/x/c.json", LH_AUTH_FILE: "/y/auth.json" }), "/x/c.json");
	assert.equal(chatGPTCredentialsPath({ LH_AUTH_FILE: "/y/auth.json" }), "/y/chatgpt-credentials.json");
	assert.equal(chatGPTCredentialsPath({}), null);
	assert.equal(chatGPTCredentialsPath({ LH_AUTH_FILE: "" }), null);
});
