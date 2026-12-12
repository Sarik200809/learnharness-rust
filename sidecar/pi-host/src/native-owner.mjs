// Native subscription owner READ paths over the existing credential
// files (S2b stub).
// parity: learnharness/electron/subscriptions.cjs — statusOf :58-68,
// snapshot :69-71, catalog :73-79, current :130-132, lease :226-234,
// resolveAuth projection :188-207, validEndpoint :39-47, MESSAGES
// :11-21; electron/subscription-store.cjs — validateCredential :9-16,
// validateState :27-33, fileStore.read :37-44 (mode/uid custody
// guards included), safeHttps/safeDomain :17-26. Design: spike §4 S2
// "owner read paths (snapshot/models/lease/status from existing
// credential files; login controls land in S3)", DD-3 (sidecar reads
// the sibling `<providerId>-credentials.json` files beside
// LH_AUTH_FILE; lease material never crosses to Rust).
//
// Deliberate S2b custody seam — what is NOT here, by design:
//   - NO writes of any kind: no file creation when missing (TS
//     `fileStore.read` ENOENT default is mirrored read-only), no
//     consent/select/disconnect mutations, no credential rotation
//     persistence. Control plane lands in S3; custody ratification
//     is owner decision OD-2. The owner never writes, so the TS
//     `modify` store (subscriptions.cjs:105-124) has no analogue.
//   - NO network refresh: pi-ai's `OAuthAuth.toAuth` is documented
//     side-effect-free derivation from a *valid* credential
//     (auth/types.d.ts OAuthAuth), so an unexpired credential leases
//     through it directly; an expired one fails closed with
//     `refresh` instead of the refresh grant + rotation capture
//     (TS `resolveAuth` via `Models.getAuth`). Login/rotation are
//     S3 (spike §7.1 SDK-import spike pending).
//   - NO login/logout/retry/respond/open (S3).
//   - NO in-memory auth-failure status mutation (TS resolveAuth
//     sets authFailed/epoch++ on failure, :204): that transition
//     belongs to the S3 writer path; here a failed lease surfaces
//     as the thrown fail(code) only, and status derives fresh from
//     the file per snapshot.
// The owner is read-fresh per operation (the files are small; the S3
// writer serializes through its own queue). Errors throw
// `fail(code)` exactly as TS (message = code), which the stream's
// nativeSubscriptionError mapper classifies. epoch/authorityRevision/
// revision counters are owner-local (TS parity is cross-process
// packet ordering; here bridge and owner share memory, so only
// monotonicity + change-on-mutation matter — the chatgpt-owner.mjs
// precedent).

import { readFile, lstat } from "node:fs/promises";
import path from "node:path";

export const NATIVE_PROVIDER_IDS = ["github-copilot", "xai"]; // subscription-store.cjs:6
const APIS = new Set(["openai-responses", "openai-completions", "anthropic-messages"]); // subscriptions.cjs:9

export const NATIVE_OWNER_MESSAGES = {
	storage: "The saved connection could not be read or written safely. Reopen the app or reconnect after resolving the credential-file problem.",
	login: "Sign-in did not complete. Try connecting again.",
	refresh: "The connection could not be refreshed. Retry or reconnect in Providers.",
	cancel: "Sign-in cancelled.",
	unavailable: "This subscription connection is unavailable. Reconnect or explicitly choose another connection.",
	background: "Background use is off for this connection. Automatic follow-up remains deferred in its queue.",
	stale: "The connection or model catalog changed. Select an available model and retry.",
	interaction: "This sign-in action is no longer available.",
}; // subscriptions.cjs:11-21

const fail = (code) => Object.assign(new Error(code), { code });

/** parity: subscriptions.cjs:21 — public (user-facing) error copy. */
export function nativePublicError(err) {
	return NATIVE_OWNER_MESSAGES[err?.code] ?? NATIVE_OWNER_MESSAGES.unavailable;
}

const nonempty = (v) => typeof v === "string" && v.length > 0 && !/[\x00-\x20\x7f]/.test(v);
const clone = (v) => (v === undefined ? undefined : JSON.parse(JSON.stringify(v)));
const UUID_V4 = /^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$/i;

/** parity: subscription-store.cjs:17-20. */
export function safeDomain(value) {
	if (typeof value !== "string" || !value || /[\s/:@?#\\]/.test(value)) return false;
	try { return new URL(`https://${value}`).hostname === value; } catch { return false; }
}

/** parity: subscription-store.cjs:21-26. */
export function safeHttps(value) {
	try {
		const url = new URL(value);
		return url.protocol === "https:" && !url.username && !url.password;
	} catch { return false; }
}

/** parity: subscription-store.cjs:9-16. */
export function validateNativeCredential(providerId, credential) {
	if (!credential || credential.type !== "oauth" || !nonempty(credential.access) || !nonempty(credential.refresh) || !Number.isFinite(credential.expires) || credential.expires < 0) throw fail("storage");
	if (providerId === "github-copilot") {
		if (credential.enterpriseUrl !== undefined && !safeDomain(credential.enterpriseUrl)) throw fail("storage");
		if (credential.availableModelIds !== undefined && (!Array.isArray(credential.availableModelIds) || !credential.availableModelIds.every(nonempty))) throw fail("storage");
	}
	return credential;
}

/** parity: subscription-store.cjs:27-33. */
export function validateNativeState(providerId, state) {
	if (!NATIVE_PROVIDER_IDS.includes(providerId) || !state || state.version !== 1 || typeof state.allowBackgroundUse !== "boolean") throw fail("storage");
	const hasId = Object.hasOwn(state, "connectionId");
	if (hasId !== Object.hasOwn(state, "credential") || (hasId && !UUID_V4.test(state.connectionId))) throw fail("storage");
	if (hasId) validateNativeCredential(providerId, state.credential);
	return state;
}

/** parity: subscriptions.cjs:39-47. `credential` may be undefined. */
export function validNativeEndpoint(providerId, auth, credential) {
	if (!auth || (!(typeof auth.apiKey === "string" && auth.apiKey.length > 0) && !Object.entries(auth.headers ?? {}).some(([key, value]) => ["authorization", "x-api-key", "api-key"].includes(key.toLowerCase()) && typeof value === "string" && value.trim().length > 0))) return false;
	const value = auth.baseUrl ?? (providerId === "xai" ? "https://api.x.ai/v1" : "https://api.individual.githubcopilot.com");
	if (!safeHttps(value)) return false;
	const url = new URL(value);
	if (providerId === "xai") return url.origin === "https://api.x.ai" && url.pathname.replace(/\/$/, "") === "/v1" && !url.search && !url.hash;
	const domain = credential?.enterpriseUrl;
	return !url.search && !url.hash && url.pathname === "/" && (!url.port || url.port === "443") && (url.hostname.endsWith(".githubcopilot.com") || (domain && (url.hostname === domain || url.hostname.endsWith(`.${domain}`))));
}

/**
 * Resolve one provider's credential file from the sidecar environment,
 * TS web-owner style (web-subscriptions.ts:56,100 — sibling of the
 * auth file): `LH_GITHUB_COPILOT_CREDENTIALS_FILE` /
 * `LH_XAI_CREDENTIALS_FILE` wins; else
 * `<providerId>-credentials.json` beside `LH_AUTH_FILE` (the Rust fs
 * denylist in crates/lh-server/src/jobs.rs names exactly these
 * files); else null (owner present but permanently unavailable —
 * syncing the resolved LH_AUTH_FILE into the sidecar env is
 * S2c/S3 wiring, lh-server side).
 */
export function nativeCredentialsPath(env = process.env, providerId) {
	const override = env[`LH_${providerId.toUpperCase().replaceAll("-", "_")}_CREDENTIALS_FILE`];
	if (nonempty(override)) return override;
	if (nonempty(env.LH_AUTH_FILE)) return path.join(path.dirname(env.LH_AUTH_FILE), `${providerId}-credentials.json`);
	return null;
}

/**
 * Read-only owner with the bridge's op contract (see
 * native-bridge.mjs): `snapshot()` → TS NativeSubscriptionSnapshot;
 * `status()` → the statuses array (subscriptions.cjs:211);
 * `lease(scope, background)` → {scope, auth}.
 *
 * @param {object} deps
 * @param {(providerId: string) => (string|null|undefined)} [deps.fileFor]
 *   Credential path per provider (string/null, or a function of it).
 * @param {(providerId: string) => object|undefined} [deps.providerFor]
 *   pi-ai Provider getter (its `getModels` catalog + side-effect-free
 *   `auth.oauth.toAuth` derivation); a plain `{providerId: provider}`
 *   map is also accepted. No provider ⇒ that entry is unavailable.
 * @param {() => number} [deps.now] Clock seam for expiry tests.
 * @param {(providerId: string, credential: object) => Promise<object>} [deps.toAuth]
 *   Derivation seam; defaults to the provider's
 *   `auth.oauth.toAuth(credential)`.
 */
export function createFileNativeOwner({ fileFor = null, providerFor = null, now = Date.now, toAuth = null } = {}) {
	const resolveFile = (providerId) => (typeof fileFor === "function" ? fileFor(providerId) : fileFor);
	const resolveProvider = (providerId) =>
		(typeof providerFor === "function" ? providerFor(providerId) : providerFor?.[providerId]);
	const defaultToAuth = async (providerId, credential) => {
		const provider = resolveProvider(providerId);
		const derive = toAuth ?? provider?.auth?.oauth?.toAuth;
		if (typeof derive !== "function") throw fail("unavailable");
		return toAuth ? toAuth(providerId, credential) : derive.call(provider.auth.oauth, credential);
	};

	// Per-provider owner-local state (see header note).
	const entries = new Map(NATIVE_PROVIDER_IDS.map((providerId) => [providerId, {
		providerId,
		epoch: 0,
		authorityRevision: 0,
		revision: 0,
		catalog: [],
		lastStatusJson: null,
		lastState: null, // last successfully loaded state (TS entry.state retention)
		fatalError: null, // storage-message string while the file fails validation
	}]));

	/** parity: subscription-store.cjs:37-44 fileStore.read (guards
	 *  included; the write half is S3). ENOENT → the default state. */
	async function load(providerId) {
		const target = resolveFile(providerId);
		if (!target) return { version: 1, allowBackgroundUse: true };
		try {
			const stat = await lstat(target);
			if (!stat.isFile() || (process.platform !== "win32" && ((stat.mode & 0o077) !== 0 || (typeof process.getuid === "function" && stat.uid !== process.getuid())))) throw fail("storage");
			return validateNativeState(providerId, JSON.parse(await readFile(target, "utf8")));
		} catch (err) {
			if (err?.code === "ENOENT") return { version: 1, allowBackgroundUse: true };
			throw fail("storage");
		}
	}

	// NOTE: `epoch`/`revision` counters are owner-local (chatgpt-owner
	// precedent). Read-only: epoch never bumps (TS bumps it on writer
	// transitions — fatal storage, login commit, disconnect — none of
	// which exist here); a storage failure surfaces as
	// available:false + error, which the bridge treats as full
	// invalidation on its `all` leg.

	/** parity: subscriptions.cjs:73-79 catalog derivation. */
	function computeCatalog(entry, state) {
		const provider = resolveProvider(entry.providerId);
		let models = provider?.getModels?.().filter((m) => APIS.has(m.api)) ?? [];
		if (!state.credential) models = [];
		else if (entry.providerId === "github-copilot" && !Array.isArray(state.credential.availableModelIds)) models = [];
		else if (provider?.filterModels) models = [...provider.filterModels(models, state.credential)];
		if (JSON.stringify(models) !== JSON.stringify(entry.catalog)) {
			entry.catalog = models;
			entry.authorityRevision++;
		}
		return entry.catalog;
	}

	/** parity: subscriptions.cjs:58-68 statusOf (read-only legs:
	 *  ready = provider present + file loads; blocked/authFailed are
	 *  writer-path flags, always false here; no attempt/interaction). */
	function statusOf(entry, state) {
		const fatal = entry.fatalError !== null;
		const available = !fatal && !!resolveProvider(entry.providerId);
		const connected = !!(available && state?.credential);
		const status = {
			providerId: entry.providerId,
			available,
			connected,
			pending: false,
			committing: false,
			allowBackgroundUse: state ? state.allowBackgroundUse : true,
			connectionId: state?.connectionId ?? null,
			epoch: entry.epoch,
			authorityRevision: entry.authorityRevision,
			revision: entry.revision,
			...(fatal ? { error: entry.fatalError } : {}),
		};
		// Revision bumps when the projected status changes (the
		// subscriptions.cjs `changed()` trigger, read-adapted): the
		// bridge's monotonic accept + notify legs key off it.
		const json = JSON.stringify({ ...status, revision: 0 });
		if (json !== entry.lastStatusJson) {
			entry.lastStatusJson = json;
			status.revision = ++entry.revision;
		}
		return status;
	}

	async function loadEntry(entry) {
		try {
			const state = await load(entry.providerId);
			entry.fatalError = null;
			entry.lastState = state;
			computeCatalog(entry, state);
			return { state, status: statusOf(entry, state) };
		} catch (err) {
			if (err?.code !== "storage") throw err;
			entry.fatalError = NATIVE_OWNER_MESSAGES.storage;
			// TS retains entry.state/catalog across a fatal storage
			// failure (statusOf gates exposure via available/connected);
			// mirror that instead of clearing.
			return { state: null, status: statusOf(entry, entry.lastState) };
		}
	}

	/** parity: subscriptions.cjs:130-132 (against a fresh load). */
	function current(entry, state, status, scope) {
		return status.connected && scope?.providerId === entry.providerId && scope.connectionId === state.connectionId &&
			scope.epoch === entry.epoch && scope.authorityRevision === entry.authorityRevision &&
			entry.catalog.some((m) => m.id === scope.selectedModelId);
	}

	/** Read-only subset of subscriptions.cjs:188-207 resolveAuth:
	 *  model lookup → expiry fail-closed → side-effect-free toAuth
	 *  derivation → endpoint validation → projection. No modify
	 *  store, no refresh, no rotation capture (S3). */
	async function resolveAuthReadOnly(entry, state, modelId) {
		const provider = resolveProvider(entry.providerId);
		const model = provider?.getModels?.().find((m) => m.id === modelId);
		if (!model) throw fail("stale");
		if (state.credential.expires <= now()) throw fail("refresh");
		let derived;
		try {
			derived = await defaultToAuth(entry.providerId, clone(state.credential));
			// TS checks the endpoint inside the same try (:197), so an
			// invalid endpoint surfaces through the catch mapping below.
			if (!validNativeEndpoint(entry.providerId, derived, state.credential)) throw fail("unavailable");
		} catch (err) {
			// TS mapping (:204-205), minus the fatal/authFailed writer
			// legs: stale stays stale, everything else is refresh.
			throw fail(err?.code === "stale" ? "stale" : "refresh");
		}
		return {
			...(typeof derived.apiKey === "string" ? { apiKey: derived.apiKey } : {}),
			...(derived.headers ? { headers: Object.fromEntries(Object.entries(derived.headers).filter(([, v]) => v === null || typeof v === "string")) } : {}),
			...(typeof derived.baseUrl === "string" ? { baseUrl: derived.baseUrl } : {}),
		};
	}

	/** parity: subscriptions.cjs:69-71 snapshotNow. */
	async function snapshot() {
		const loaded = [];
		for (const entry of entries.values()) loaded.push({ entry, ...(await loadEntry(entry)) });
		return {
			statuses: loaded.map(({ status }) => status),
			models: Object.fromEntries(loaded.map(({ entry, status }) => [entry.providerId, status.connected ? clone(entry.catalog) : []])),
		};
	}

	/** parity: subscriptions.cjs:211 status(). */
	async function status() {
		return (await snapshot()).statuses;
	}

	/** parity: subscriptions.cjs:226-234 lease (both background-consent
	 *  checks kept: before auth derivation and after, :229/:232). */
	async function lease(scope, background) {
		const entry = entries.get(scope?.providerId);
		if (!entry) throw fail("unavailable");
		const first = await loadEntry(entry);
		if (!first.state || !current(entry, first.state, first.status, scope)) throw fail("stale");
		if (background && !first.state.allowBackgroundUse) throw fail("background");
		const auth = await resolveAuthReadOnly(entry, first.state, scope.selectedModelId);
		const second = await loadEntry(entry);
		if (!second.state || !current(entry, second.state, second.status, scope)) throw fail("stale");
		if (background && !second.state.allowBackgroundUse) throw fail("background");
		return { scope: clone(scope), auth };
	}

	return { snapshot, status, lease };
}
