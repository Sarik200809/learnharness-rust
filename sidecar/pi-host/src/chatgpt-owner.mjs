// ChatGPT owner READ paths over the existing credential file (S2a stub).
// parity: learnharness/electron/chatgpt.cjs — validateState :41-55,
// snapshot :187-212, authorized :368-375, lease validation :425-428,
// models discovery :430-468 (single attempt; TS retries a transient
// failure once — deferred), publicError :23-36. Design: spike §4 S2
// "owner read paths (snapshot/models/lease/status from existing
// credential files; login controls land in S3)", DD-3 (sidecar reads
// the sibling `chatgpt-credentials.json`; lease material never crosses
// to Rust).
//
// Deliberate S2a custody seam — what is NOT here, by design:
//   - NO writes of any kind: no file creation when missing (TS
//     `ready()` bootstraps a first state file), no token rotation
//     persistence, no consent/select/disconnect mutations. Control
//     plane lands in S3; custody ratification is owner decision OD-2.
//   - NO network refresh: a token within 60 s of expiry (TS
//     credential() :381) fails closed with `expired` instead of the
//     refresh_token grant + JWKS identity verification (needs the
//     `jose` dependency, spike blocker §7.2). A pre-existing file
//     with an unexpired access token leases directly (spike S2 law).
//   - NO login/logout/revocation (S3 verbatim OAuth port).
// The owner is read-fresh per operation (the file is small; S3's
// writer serializes through its own queue). Errors throw
// `fail(code)` exactly as TS (message = code), which the stream's
// chatGPTStreamError mapper already classifies.

import { readFile } from "node:fs/promises";
import path from "node:path";

export const CHATGPT_ISSUER = "https://auth.openai.com";
const RESOURCE = "https://api.openai.com/v1";
const SCOPES = ["openid", "profile", "email", "offline_access", "resource.invoke", "chatgpt.tokens.use.direct"]; // chatgpt.cjs:15

const fail = (code) => Object.assign(new Error(code), { code });

/** parity: chatgpt.cjs:23-36 (codes this owner emits). */
export function chatGPTPublicError(err) {
	return {
		storage: "ChatGPT credentials could not be read or saved. Check local file access, then reconnect before making requests.",
		scope: "ChatGPT plan permission is missing. Reconnect and authorize ChatGPT plan use.",
		disconnected: "This ChatGPT connection is disconnected. Reconnect in Providers.",
		background: "ChatGPT background use is off in this app. Enable Allow background use for all ChatGPT accounts in Providers, or explicitly select an API-key model for that workload.",
		catalog: "The ChatGPT account model catalog is unavailable. Retry the connection; no API-key fallback was used.",
		expired: "The ChatGPT session expired. Reconnect in Providers.",
		network: "ChatGPT could not be reached. Check your connection and try again.",
	}[err?.code] || "ChatGPT sign-in failed. Try again; no API-key fallback was used.";
}

const nonempty = (v) => typeof v === "string" && v.length > 0 && !/[\x00-\x20\x7f]/.test(v);
const planScopes = (tokens) => !!tokens?.accessToken && SCOPES.every((scope) => tokens.scopes.includes(scope)); // :39

/** parity: chatgpt.cjs:41-55 — reject the entire record when invalid. */
export function validateChatGPTState(state) {
	if (!state || state.version !== 1 || !nonempty(state.hostId) || !Array.isArray(state.registrations) || !(state.activeId === null || nonempty(state.activeId))) throw fail("storage");
	if (Object.hasOwn(state, "allowBackgroundUse") && typeof state.allowBackgroundUse !== "boolean") throw fail("storage");
	const ids = new Set();
	const clients = new Set();
	for (const r of state.registrations) {
		if (!r || !nonempty(r.id) || ids.has(r.id) || !nonempty(r.clientId) || r.clientId === "dynamic_agent_client" || clients.has(r.clientId) || r.issuer !== CHATGPT_ISSUER || !nonempty(r.subject) || (Object.hasOwn(r, "background") && typeof r.background !== "boolean") || (r.email !== undefined && typeof r.email !== "string") || (Object.hasOwn(r, "reconnectRequired") && r.reconnectRequired !== true)) throw fail("storage");
		ids.add(r.id);
		clients.add(r.clientId);
		if (r.tokens !== undefined) {
			const t = r.tokens;
			if (!t || !nonempty(t.idToken) || !Array.isArray(t.scopes) || t.scopes.some((s) => !nonempty(s)) || !Number.isFinite(t.expiresAt) || t.expiresAt < 0 || (t.accessToken !== undefined && (!nonempty(t.accessToken) || t.accessToken.startsWith("sk-"))) || (t.refreshToken !== undefined && !nonempty(t.refreshToken))) throw fail("storage");
		}
	}
	if (state.activeId !== null && !ids.has(state.activeId)) throw fail("storage");
	return state;
}

/**
 * Resolve the credential file from the sidecar environment, TS web-owner
 * style (web-subscriptions.ts:56,100): `LH_CHATGPT_CREDENTIALS_FILE`
 * wins; else `chatgpt-credentials.json` beside `LH_AUTH_FILE`; else
 * null (owner present but permanently unavailable — the host syncing
 * the resolved LH_AUTH_FILE path into the sidecar env is S2c/S3
 * wiring, lh-server side).
 */
export function chatGPTCredentialsPath(env = process.env) {
	if (nonempty(env.LH_CHATGPT_CREDENTIALS_FILE)) return env.LH_CHATGPT_CREDENTIALS_FILE;
	if (nonempty(env.LH_AUTH_FILE)) return path.join(path.dirname(env.LH_AUTH_FILE), "chatgpt-credentials.json");
	return null;
}

const sameAccount = (a, b) => a.issuer === b.issuer && a.subject === b.subject; // :130

/**
 * Read-only owner with the bridge's op contract (see chatgpt-bridge.mjs).
 * `file`: path string, `() => path | null`, or null (always unsigned).
 * `fetchImpl`: discovery transport (tests inject a fake; no network in
 * tests). `now`: clock seam for expiry tests.
 */
export function createFileChatGPTttOwner({ file = null, fetchImpl = globalThis.fetch, now = Date.now } = {}) {
	const resolveFile = () => (typeof file === "function" ? file() : file);
	let epoch = 1;
	let authorityRevision = 1;
	let revision = 0;
	let catalog = [];
	let catalogError = null;

	const stamp = () => ({ epoch, authorityRevision, revision: ++revision }); // monotonic per op

	async function load() {
		const target = resolveFile();
		if (!target) return null;
		try {
			return validateChatGPTState(JSON.parse(await readFile(target, "utf8")));
		} catch (err) {
			if (err?.code === "ENOENT") return null;
			throw fail("storage");
		}
	}

	// NOTE: `epoch`/`revision` counters are owner-local (TS parity is
	// cross-process packet ordering; here bridge and owner share
	// memory, so only monotonicity + change-on-mutation matter).

	function accountGroups(state) {
		const groups = [];
		for (const record of state?.registrations || []) {
			const group = groups.find((members) => sameAccount(members[0], record));
			if (group) group.push(record);
			else groups.push([record]);
		}
		return groups;
	}

	// parity: chatgpt.cjs:187-212 minus runtime lifecycle fields that
	// cannot occur read-only (pending login, pause/close/suspend).
	function snapshot(state) {
		const backgroundAllowed = state?.allowBackgroundUse !== false; // :139 (no intent leg read-only)
		return {
			available: !!state,
			pending: false,
			allowBackgroundUse: backgroundAllowed,
			activeId: state?.activeId ?? null,
			accounts: accountGroups(state).map((members) => {
				const r = members.find((m) => m.id === state.activeId) ?? members.find((m) => !m.reconnectRequired && planScopes(m.tokens)) ?? members[0];
				return {
					id: r.id,
					email: r.email || "ChatGPT account",
					registration: r.clientId,
					connected: !r.reconnectRequired && planScopes(r.tokens),
					planEnabled: !r.reconnectRequired && planScopes(r.tokens),
					canSignInAgain: r.reconnectRequired === true || !planScopes(r.tokens),
				};
			}),
			error: null,
			catalogError,
		};
	}

	const active = (state) => state?.registrations.find((r) => r.id === state.activeId && r.tokens && !r.reconnectRequired); // :128 subset

	// parity: chatgpt.cjs:368-375 (expected/catalog/background legs).
	function authorized(state, background, expected) {
		const account = active(state);
		if (!account) throw fail("disconnected");
		if (!planScopes(account.tokens)) throw fail("scope");
		if (expected && (expected.expectedAccountId !== account.id || expected.expectedAuthorityRevision !== authorityRevision || !catalog.some((m) => m.id === expected.selectedModelId))) throw fail("catalog");
		if (background && state?.allowBackgroundUse === false) throw fail("background");
		return account;
	}

	/** parity: chatgpt.cjs:425-428 + credential() :376-424 read leg.
	 * Expiry fails closed (see header — no refresh grant in S2a). */
	async function lease(background, expected) {
		if (typeof background !== "boolean" || !expected || !nonempty(expected.expectedAccountId) || !Number.isSafeInteger(expected.expectedAuthorityRevision) || !nonempty(expected.selectedModelId)) throw fail("catalog");
		const state = await load();
		const account = authorized(state, background, expected);
		if (account.tokens.expiresAt <= now() + 60000) throw fail("expired");
		const current = authorized(state, background, expected);
		return { accessToken: current.tokens.accessToken, accountId: current.id, ...stamp() };
	}

	const modelValue = (state) => ({ ...stamp(), status: snapshot(state), accountId: active(state)?.id ?? null, models: catalog }); // :429

	/** parity: chatgpt.cjs:430-468 discovery, single attempt. */
	async function models() {
		let state = null;
		try {
			state = await load();
			if (!active(state)) return modelValue(state);
			const account = authorized(state, false, undefined);
			if (account.tokens.expiresAt <= now() + 60000) throw fail("expired");
			const response = await fetchImpl(`${RESOURCE}/models`, {
				headers: { Authorization: `Bearer ${account.tokens.accessToken}` },
				redirect: "error",
				signal: AbortSignal.timeout(15000),
			});
			if (!response.ok) throw fail(response.status === 401 || response.status === 403 ? "expired" : "network");
			const body = await response.json();
			if (!Array.isArray(body?.models)) throw fail("catalog");
			const visible = body.models
				.filter((m) => m && m.visibility === "list" && nonempty(m.slug) && typeof m.display_name === "string")
				.map((m) => ({ id: m.slug, name: m.display_name }));
			if (JSON.stringify(visible) !== JSON.stringify(catalog)) {
				catalog = visible;
				authorityRevision++;
			}
			catalogError = null;
			return modelValue(state);
		} catch {
			if (catalog.length) {
				catalog = [];
				authorityRevision++;
			}
			catalogError = chatGPTPublicError(fail("catalog"));
			return modelValue(state);
		}
	}

	/** parity: chatgpt.cjs:213-216 + web-subscriptions.ts:110 shape. */
	async function status() {
		try {
			const state = await load();
			return { status: snapshot(state), ...stamp() };
		} catch (err) {
			return { status: { ...snapshot(null), available: false, error: chatGPTPublicError(err) }, ...stamp() };
		}
	}

	return { status, models, lease };
}
