// Native subscription connection bridge: status/catalog/scope/
// leases/controllers per native provider.
// parity: learnharness/src/agent/subscription-bridge.ts:16-139
// (nativeSubscriptionId :16-18, invalidate :24-28, accept :29-48,
// refresh :90-95, connected/background :97-101, models :102-104,
// scope :105-110, scopeCurrent :111-113, admission-scope adapters
// :115-120, lease :121-126, abort controllers :127-130, denial
// :131-139) and the descriptor table in
// core/contracts/subscriptions.ts:7-10. Design: spike Option A
// (DD-1) — the bridge lives in the sidecar with its owner.
//
// Topology change vs TS (DD-4 collapse, the chatgpt-bridge.mjs
// precedent): TS reaches the owner over desktop IPC (`process.send`)
// or the web packet bus, so the bridge carries pending-call plumbing
// and a runtime-connection gate. Here the owner is an in-process
// injected object with the same two lease-path operations
// (`snapshot()` → TS NativeSubscriptionSnapshot; `lease(scope,
// background)` → {scope, auth}), so calls are direct awaits and
// "runtime connected" is simply "an owner is configured". The
// snapshot-accept path (`acceptSnapshot`) is kept as the TS
// `accept(state, snapshot)` / `changed`-packet equivalent — the seam
// S3's control plane uses to push consent/invalidation changes.

/** parity: contracts/subscriptions.ts:7-10. */
export const NATIVE_SUBSCRIPTIONS = [
	{ providerId: "github-copilot", logicalId: "github-copilot-subscription", label: "GitHub Copilot" },
	{ providerId: "xai", logicalId: "xai-subscription", label: "Grok" },
];

/** parity: subscription-bridge.ts:16-18. */
export function nativeSubscriptionId(logicalId) {
	return NATIVE_SUBSCRIPTIONS.find((entry) => entry.logicalId === logicalId)?.providerId;
}

const descriptorFor = (providerId) => NATIVE_SUBSCRIPTIONS.find((p) => p.providerId === providerId);
const validRevisionFields = (e) => [e.revision, e.epoch, e.authorityRevision].every((n) => Number.isSafeInteger(n) && n >= 0);

export class NativeSubscriptionBridge {
	#owner;
	#statuses = new Map();
	#models = new Map();
	#controllers = new Map();
	#listeners = new Set();

	/**
	 * @param {object} deps
	 * @param {object} deps.owner  In-process owner ops returning TS wire
	 *   values: `snapshot()` → NativeSubscriptionSnapshot;
	 *   `lease(scope, background)` → {scope, auth}. `null` models a
	 *   disconnected runtime (every query refuses).
	 */
	constructor({ owner = null } = {}) {
		this.#owner = owner;
	}

	#runtimeConnected() {
		return this.#owner !== null;
	}

	#notify() {
		for (const listener of this.#listeners) { try { listener(); } catch { /* observer isolation */ } }
	}

	/** parity: subscription-bridge.ts:24-28. */
	#invalidate(providerId) {
		for (const [controller, owner] of this.#controllers) if (!providerId || owner.providerId === providerId) controller.abort("all");
		if (providerId) { this.#models.delete(providerId); this.#statuses.delete(providerId); }
		else { this.#models.clear(); this.#statuses.clear(); }
	}

	/**
	 * parity: subscription-bridge.ts:29-48 — per-entry revision-
	 * monotonic acceptance; connection/epoch/authority/availability
	 * changes abort that provider's controllers with "all", consent
	 * revocation aborts only background-flagged ones; models are the
	 * snapshot's entries re-pointed at the logical id (native models
	 * with any other provider are filtered out, :44).
	 */
	acceptSnapshot(snapshot) {
		if (!snapshot || !Array.isArray(snapshot.statuses) || !snapshot.models) return;
		let changed = false;
		for (const entry of snapshot.statuses) {
			if (!descriptorFor(entry.providerId) || !validRevisionFields(entry)) continue;
			const previous = this.#statuses.get(entry.providerId);
			if (previous && entry.revision < previous.revision) continue;
			const all = !!previous && (entry.connectionId !== previous.connectionId || entry.epoch !== previous.epoch || entry.authorityRevision !== previous.authorityRevision || !entry.available || !entry.connected);
			for (const [controller, owner] of this.#controllers) {
				if (owner.providerId !== entry.providerId) continue;
				if (all) controller.abort("all");
				else if (owner.background && !entry.allowBackgroundUse) controller.abort("background");
			}
			this.#statuses.set(entry.providerId, entry);
			const descriptor = descriptorFor(entry.providerId);
			this.#models.set(entry.providerId, entry.available && entry.connected ? (snapshot.models[entry.providerId] ?? []).filter((m) => m.provider === entry.providerId).map((m) => ({ ...m, provider: descriptor.logicalId })) : []);
			changed ||= !previous || entry.revision !== previous.revision;
		}
		if (changed) this.#notify();
	}

	/** parity: subscription-bridge.ts:90-95 — disconnected runtime
	 *  invalidates silently; a failed snapshot invalidates + notifies. */
	async refreshModels() {
		if (!this.#runtimeConnected()) { this.#invalidate(); return; }
		try { this.acceptSnapshot(await this.#owner.snapshot()); }
		catch { this.#invalidate(); this.#notify(); }
	}

	/** parity: subscription-bridge.ts:96. */
	status(providerId) {
		return this.#statuses.get(providerId);
	}

	/** parity: subscription-bridge.ts:97-100. */
	connected(providerId) {
		const status = this.status(providerId);
		return this.#runtimeConnected() && status?.available === true && status.connected && !!status.connectionId;
	}

	/** parity: subscription-bridge.ts:101. */
	backgroundAllowed(providerId) {
		return this.connected(providerId) && this.status(providerId)?.allowBackgroundUse === true;
	}

	/** parity: subscription-bridge.ts:102-103. */
	models() {
		return this.#runtimeConnected() ? [...this.#models.values()].flat() : [];
	}

	model(logicalId, modelId) {
		return this.models().find((m) => m.provider === logicalId && m.id === modelId);
	}

	/** parity: subscription-bridge.ts:104. */
	onChange(listener) {
		this.#listeners.add(listener);
		return () => { this.#listeners.delete(listener); };
	}

	/** parity: subscription-bridge.ts:105-110 — scope capture requires
	 *  a connectionId, connected, and the model in the snapshot. */
	scope(providerId, selectedModelId) {
		const state = this.status(providerId);
		const logicalId = descriptorFor(providerId).logicalId;
		if (!state?.connectionId || !this.connected(providerId) || !this.model(logicalId, selectedModelId)) throw new Error("Subscription model catalog unavailable");
		return { providerId, connectionId: state.connectionId, epoch: state.epoch, authorityRevision: state.authorityRevision, selectedModelId };
	}

	/** parity: subscription-bridge.ts:111-113 — currency is exact
	 *  re-derivation equality (any drift, incl. catalog loss, fails). */
	scopeCurrent(scope) {
		try { return JSON.stringify(this.scope(scope.providerId, scope.selectedModelId)) === JSON.stringify(scope); } catch { return false; }
	}

	/** parity: subscription-bridge.ts:115-117 — compatibility shape
	 *  for the shared admission cycle; accountId is the connectionId. */
	admissionScope(scope) {
		return { accountId: scope.connectionId, epoch: scope.epoch, authorityRevision: scope.authorityRevision, selectedModelId: scope.selectedModelId };
	}

	/** parity: subscription-bridge.ts:118-120. */
	admissionCurrent(providerId, scope) {
		return this.scopeCurrent({ providerId, connectionId: scope.accountId, epoch: scope.epoch, authorityRevision: scope.authorityRevision, selectedModelId: scope.selectedModelId });
	}

	/** parity: subscription-bridge.ts:121-126 — re-check currency,
	 *  lease from the owner, then re-check currency + returned scope
	 *  equality and auth shape (some credential material present).
	 *  No API-key fallback exists: auth comes only from the lease. */
	async lease(scope, background) {
		if (!this.scopeCurrent(scope)) throw new Error("Subscription connection changed");
		const result = await this.#owner.lease(scope, background);
		if (!result?.auth || !this.scopeCurrent(scope) || JSON.stringify(result.scope) !== JSON.stringify(scope) || (!result.auth.apiKey && !Object.values(result.auth.headers ?? {}).some((v) => !!v))) throw new Error("Subscription lease is stale");
		return result.auth;
	}

	/** parity: subscription-bridge.ts:127-130. */
	abortController(providerId, background) {
		const controller = new AbortController();
		this.#controllers.set(controller, { providerId, background });
		return { controller, release: () => { this.#controllers.delete(controller); } };
	}

	/** parity: subscription-bridge.ts:131-139 — denial classification.
	 *  Unlike the ChatGPT bridge (status-only confirm), a safe denial
	 *  here re-reads the whole snapshot via refreshModels. */
	async denial(scope, controller, callerAborted, background) {
		if (callerAborted || controller.signal.reason === "all") return "all";
		if (!scope || !this.scopeCurrent(scope)) return "other";
		if (controller.signal.reason === "background") return "background";
		if (!background) return "other";
		await this.refreshModels();
		if (!this.scopeCurrent(scope)) return "all";
		return this.backgroundAllowed(scope.providerId) ? "other" : "background";
	}
}
