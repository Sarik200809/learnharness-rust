// ChatGPT connection bridge: status/catalog/scope/leases/controllers.
// parity: learnharness/src/agent/chatgpt-bridge.ts:84-148 (connected /
// background-allowed :84-85, scope :89-97, lease :98-103, denial
// :105-114, catalog refresh :116-144, abort controllers :145-148)
// and the state-packet receive semantics :31-41. Design: spike
// Option A (DD-1) — the bridge lives in the sidecar with its owner.
//
// Topology change vs TS (DD-4 collapse): TS reaches the owner over
// desktop IPC (`process.send`) or the web packet bus, so the bridge
// carries pending-call plumbing and a runtime-connection gate. Here
// the owner is an in-process injected object with the same three
// operations (`status` / `models` / `lease`, returning the TS wire
// values), so calls are direct awaits and "runtime connected" is
// simply "an owner is configured". The state-packet path
// (`applyStatePacket`) is kept as the TS `receive(kind:"state")`
// equivalent — the seam S3's control plane uses to push consent /
// invalidation changes — minus the pending-response leg, which the
// pull model does not need.

const validStamp = (s) =>
	s && [s.epoch, s.authorityRevision, s.revision].every((v) => Number.isSafeInteger(v) && v >= 0);

const unavailableStatus = () => ({ available: false, pending: false, allowBackgroundUse: true, activeId: null, accounts: [], error: null }); // bridge.ts:17

export class ChatGPTBridge {
	#state;
	#owner;
	#supportedModels;

	/**
	 * @param {object} deps
	 * @param {object} deps.owner  In-process owner ops returning TS wire
	 *   values: `status()` → {stamp..., status};
	 *   `models(notifyCatalogReaders)` → {stamp..., status, accountId, models};
	 *   `lease(background, expected)` → {stamp..., accessToken, accountId}.
	 *   `null` models a disconnected runtime (every query refuses).
	 * @param {() => object[]} deps.supportedModels  pi "openai-responses"
	 *   catalog getter for the refresh intersection (TS callers pass
	 *   `getBuiltinModels("openai")` filtered — model-catalog.ts:32).
	 */
	constructor({ owner = null, supportedModels = () => [] } = {}) {
		this.#owner = owner;
		this.#supportedModels = supportedModels;
		this.#state = {
			status: unavailableStatus(),
			stamp: { epoch: 0, authorityRevision: 0, revision: 0 },
			models: [],
			catalogAccount: null,
			controllers: new Map(),
			listeners: new Set(),
			catalogRequest: 0,
			catalogRefresh: undefined,
		};
	}

	#runtimeConnected() {
		return this.#owner !== null;
	}

	#clearCatalog() {
		this.#state.models = [];
		this.#state.catalogAccount = null;
	}

	/** parity: bridge.ts:64-68 — revision-monotonic status acceptance;
	 * epoch/authority/active changes clear the catalog. */
	acceptStatus(value) {
		const state = this.#state;
		if (!validStamp(value) || value.revision < state.stamp.revision) return;
		if (value.epoch !== state.stamp.epoch || value.authorityRevision !== state.stamp.authorityRevision || value.status.activeId !== state.status.activeId) this.#clearCatalog();
		state.status = value.status;
		state.stamp = { epoch: value.epoch, authorityRevision: value.authorityRevision, revision: value.revision };
	}

	/**
	 * parity: bridge.ts:34-41 state-packet receive (minus pending
	 * responses): accept status, apply invalidation to the catalog and
	 * abort controllers, then notify listeners. Full invalidation
	 * busts the catalog generation; consent revocation aborts only
	 * background-flagged controllers.
	 */
	applyStatePacket(packet) {
		const state = this.#state;
		if (!packet || packet.kind !== "state" || !validStamp(packet.stamp) || packet.stamp.revision < state.stamp.revision) return;
		this.acceptStatus({ ...packet.stamp, status: packet.status });
		if (packet.invalidate === "all") {
			state.catalogRequest++;
			this.#clearCatalog();
		}
		if (packet.invalidate === "all" || packet.invalidate === "background") {
			for (const [controller, background] of state.controllers) {
				if (packet.invalidate === "all" || background) controller.abort(packet.invalidate === "all" ? "all" : "background");
			}
		}
		for (const listener of state.listeners) listener();
	}

	/** parity: bridge.ts:83. */
	status() {
		return this.#state.status;
	}

	/** parity: bridge.ts:84 — connected requires the runtime, an
	 * available status, and the active account connected + planEnabled. */
	connected() {
		const s = this.status();
		return this.#runtimeConnected() && s.available && s.accounts.some((a) => a.id === s.activeId && a.connected && a.planEnabled === true);
	}

	/** parity: bridge.ts:85. */
	backgroundAllowed() {
		return this.connected() && this.status().allowBackgroundUse === true;
	}

	/** parity: bridge.ts:86. */
	onChange(listener) {
		this.#state.listeners.add(listener);
		return () => { this.#state.listeners.delete(listener); };
	}

	/** parity: bridge.ts:87-88. */
	models() {
		return this.#state.models;
	}

	model(id) {
		return this.models().find((m) => m.id === id);
	}

	/** parity: bridge.ts:89-93 — scope capture requires connected +
	 * catalog account == active account + model in catalog. */
	scope(selectedModelId) {
		const state = this.#state;
		if (!this.connected() || !state.catalogAccount || state.catalogAccount !== state.status.activeId || !this.model(selectedModelId)) throw new Error("ChatGPT account model catalog is unavailable");
		return { accountId: state.catalogAccount, epoch: state.stamp.epoch, authorityRevision: state.stamp.authorityRevision, selectedModelId };
	}

	/** parity: bridge.ts:94-97. */
	scopeCurrent(scope) {
		const s = this.#state;
		return this.#runtimeConnected() && this.connected() && scope.accountId === s.catalogAccount && scope.accountId === s.status.activeId && scope.epoch === s.stamp.epoch && scope.authorityRevision === s.stamp.authorityRevision && !!this.model(scope.selectedModelId);
	}

	/** parity: bridge.ts:98-103 — re-check currency, lease from the
	 * owner, then re-check stamp/scope equality and token shape. The
	 * `sk-` rejection is the no-API-key-fallback law: a leased token
	 * is an OAuth access token, never an ambient API key. */
	async lease(scope, background) {
		if (!this.scopeCurrent(scope)) throw new Error("ChatGPT catalog authority changed");
		const value = await this.#owner.lease(background, {
			expectedAccountId: scope.accountId,
			expectedAuthorityRevision: scope.authorityRevision,
			selectedModelId: scope.selectedModelId,
		});
		if (!validStamp(value) || !this.scopeCurrent(scope) || value.epoch !== scope.epoch || value.authorityRevision !== scope.authorityRevision || value.accountId !== scope.accountId || typeof value.accessToken !== "string" || !value.accessToken || value.accessToken.startsWith("sk-")) throw new Error("ChatGPT lease is stale");
		return value;
	}

	/** parity: bridge.ts:105-114 — denial classification. A safe
	 * status confirmation can establish consent-only denial; error
	 * text is never parsed. */
	async denial(scope, controller, callerAborted, background) {
		if (callerAborted || controller.signal.reason === "all") return "all";
		if (!scope || !this.scopeCurrent(scope)) return "other";
		if (controller.signal.reason === "background") return "background";
		if (!background) return "other";
		try {
			const value = await this.#owner.status();
			this.acceptStatus(value);
		} catch {
			return "other";
		}
		if (controller.signal.reason === "all" || !this.scopeCurrent(scope)) return "all";
		return !this.backgroundAllowed() ? "background" : "other";
	}

	/** parity: bridge.ts:116-144 — owner catalog refresh intersected
	 * with the supported pi catalog (account order preserved, unknown
	 * capabilities/windows never fabricated), generation-guarded so a
	 * superseded response is discarded and callers await only actual
	 * newer completions. */
	async refreshModels(notifyCatalogReaders = true) {
		const state = this.#state;
		if (!this.#runtimeConnected()) {
			this.#clearCatalog();
			return;
		}
		const sequence = ++state.catalogRequest;
		const completion = (async () => {
			try {
				const value = await this.#owner.models(notifyCatalogReaders);
				if (sequence !== state.catalogRequest || !validStamp(value)) return;
				this.acceptStatus(value);
				if (value.epoch !== state.stamp.epoch || value.authorityRevision !== state.stamp.authorityRevision || value.accountId !== state.status.activeId || !this.connected()) return;
				state.catalogAccount = value.accountId;
				const supported = this.#supportedModels();
				state.models = value.models.flatMap((entry) => {
					const known = supported.find((m) => m.id === entry.id && m.api === "openai-responses");
					return known ? [{ ...known, provider: "chatgpt", name: entry.name, headers: undefined, samplingParams: undefined, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 } }] : [];
				});
			} catch {
				if (sequence === state.catalogRequest) this.#clearCatalog();
			}
		})();
		state.catalogRefresh = { sequence, completion };
		await completion;
		let awaited = sequence;
		while (state.catalogRefresh && state.catalogRefresh.sequence === state.catalogRequest && state.catalogRefresh.sequence > awaited) {
			const current = state.catalogRefresh;
			awaited = current.sequence;
			await current.completion;
		}
	}

	/** parity: bridge.ts:145-148. */
	abortController(background = true) {
		const controller = new AbortController();
		this.#state.controllers.set(controller, background);
		return { controller, release: () => { this.#state.controllers.delete(controller); } };
	}
}
