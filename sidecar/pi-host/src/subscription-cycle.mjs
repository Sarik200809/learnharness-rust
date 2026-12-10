// SubscriptionRequestCycle — the per-turn admission state machine.
// parity: learnharness/src/agent/subscription-request-cycle.ts (151
// lines) — spec/spikes/subscription-cycle.md §1.2, Option A (DD-1):
// the cycle is sidecar-resident; its durable/wake effects are host
// callbacks (`commitStaged`, `restoreAutomatic`) injected by the
// wiring in main.mjs. Rust mirror of the purpose accounting:
// crates/lh-core/src/subscription.rs ForegroundOwedAccounting:343-389
// — mirrored, not redefined: `inheritedBackground` is the purpose at
// construction, frozen for the cycle's life; `prepare()` flips the
// shared purpose to background on unseen automatic input and owes
// foreground on learner input or (not inherited-background &&
// needsContinuation(retained)).
//
// Seam-forced shape differences from TS (spike §1.4): TS callbacks are
// synchronous because the save is in-process. Here `beforeDispatch`
// and `finishNativeCycle` are async — the fetch wrapper awaits
// `beforeDispatch` before the real fetch, so durability-before-
// visibility is preserved across the awaited host round-trip, and the
// runner awaits `finishNativeCycle` (restore installed before the
// admission promise resolves, cycle :137). No other semantics change.

import { needsContinuation as defaultNeedsContinuation, nativeInputCause } from "./native-cause.mjs";

export { markUnadmittedUsage, usageWasAdmitted, LH_USAGE_ADMITTED_ANNOTATION } from "./subscription-usage.mjs";

const idOf = (m) => (m && typeof m === "object" ? m.id : undefined);
const sameScope = (a, b) => JSON.stringify(a) === JSON.stringify(b);

/**
 * One logical turn, not an SDK loop. Options mirror TS CycleOptions
 * (subscription-request-cycle.ts:18-26) plus the classification seams:
 * `classify(message, history)` defaults to nativeInputCause and
 * `needsContinuation(record)` to the native-cause fold — both
 * injectable so S2c can substitute host-computed (lh-core) values
 * without touching the state machine.
 */
export class SubscriptionRequestCycle {
	#release;
	#held = [];
	#snapshot = [];
	#seen;
	#automatic = new Set();
	#committed = false;
	#denied;
	#scope;
	#originalScope;
	#foregroundOwed;
	#inheritedBackground;
	#resumed = false;
	#userAborted = false;
	#stagedCommitted = false;
	#started = false;
	#localRejection = false;
	#rejectedContextIds = new Set();
	#anyDispatch = false;
	#firstResolved = false;
	#resolveAdmission;
	#options;

	constructor(options) {
		this.#options = options;
		// parity: cycle :52-53 — seen seeded from initial messages,
		// staged ids removed (they classify as unseen at prepare).
		this.#seen = new Set((options.initialMessages ?? []).map(idOf).filter((id) => !!id));
		for (const message of options.staged ?? []) {
			const id = idOf(message);
			if (id) this.#seen.delete(id);
		}
		this.#foregroundOwed = options.foregroundOwed;
		this.#inheritedBackground = options.purpose.background;
		this.admission = new Promise((resolve) => { this.#resolveAdmission = resolve; });
	}

	get dispatched() { return this.#anyDispatch; }
	get deniedBeforeDispatch() { return this.#denied !== undefined; }
	get locallyRejected() { return this.#localRejection; }
	get inheritedBackground() { return this.#inheritedBackground; }
	get foregroundOwed() { return this.#foregroundOwed; }

	/** parity: cycle :63-66 — a local context refusal is not provider
	 * admission or an authorization denial: restore automatic cargo,
	 * retain the SDK error, end without the foreground retry. */
	rejectLocalRequest(contextIds = new Set()) {
		this.#localRejection = true;
		for (const id of contextIds) this.#rejectedContextIds.add(id);
	}

	abort() { this.#userAborted = true; }

	bindRelease(release) {
		this.#release = release;
		return () => { this.#release = undefined; };
	}

	/** Detach + drop held events (sidecar run disposal). TS has no
	 * dispose seam — the cycle is garbage after the turn; the sidecar
	 * keeps one process for many runs, so disposal is explicit here. */
	dispose() {
		this.#release = undefined;
		this.#held = [];
	}

	/** parity: cycle :69-82, with lh-core note_prepare accounting. */
	prepare(request) {
		const classify = this.#options.classify ?? nativeInputCause;
		const needsContinuation = this.#options.needsContinuation ?? defaultNeedsContinuation;
		const messages = request.context.messages;
		this.#snapshot = [...messages];
		this.#automatic = new Set();
		let learner = false;
		for (let i = 0; i < messages.length; i++) {
			const m = messages[i];
			const id = idOf(m);
			if (!id || this.#seen.has(id)) continue;
			const cause = classify(m, messages.slice(0, i));
			if (cause === "automatic") this.#automatic.add(id);
			if (cause === "learner") learner = true;
		}
		if (this.#automatic.size > 0) this.#options.purpose.background = true;
		const retained = messages.filter((m) => !this.#automatic.has(idOf(m) ?? ""));
		this.#foregroundOwed ||= learner || (!this.#inheritedBackground && needsContinuation(retained));
	}

	/** parity: cycle :83-94 — agent_start passes once; agent_end always
	 * held (settle only after Pi clears the run); turn_start resets the
	 * per-request commit state and is held once; pre-commit events hold. */
	hold(event) {
		if (event.type === "agent_start") {
			if (this.#started) return true;
			this.#started = true;
			return false;
		}
		if (event.type === "agent_end") return true;
		if (event.type === "turn_start") {
			this.#committed = false;
			this.#denied = undefined;
			this.#scope = undefined;
			if (!this.#held.some((e) => e.type === "turn_start")) this.#held.push(event);
			return true;
		}
		if (!this.#committed) {
			this.#held.push(event);
			return true;
		}
		return false;
	}

	/** parity: cycle :95-99. */
	captured(scope) {
		if (this.#originalScope && this.#resumed && !sameScope(scope, this.#originalScope)) throw new Error("Subscription recovery scope changed");
		this.#scope = { ...scope };
		this.#originalScope ??= { ...scope };
	}

	/** parity: cycle :100-115. Async only at the commitStaged seam
	 * (awaited before release/fetch — see header). */
	async beforeDispatch(scope) {
		if (this.#userAborted || this.#denied || this.#committed || !this.#scope || !sameScope(scope, this.#scope) || !this.#options.scopeCurrent(scope)) throw new Error("Subscription admission cancelled");
		if (!this.#stagedCommitted && (this.#options.staged?.length ?? 0) > 0) {
			await this.#options.commitStaged?.(); // durable prefix, before visibility and fetch
			this.#stagedCommitted = true;
			const stagedEvents = this.#options.staged.flatMap((message) => [
				{ type: "message_start", message },
				{ type: "message_end", message },
			]);
			const boundary = this.#held.findIndex((event) => event.type === "turn_start");
			this.#held.splice(boundary < 0 ? 0 : boundary + 1, 0, ...stagedEvents);
		}
		this.#committed = true;
		this.#anyDispatch = true;
		this.#foregroundOwed = false;
		this.#inheritedBackground = this.#options.purpose.background;
		for (const m of this.#snapshot) {
			const id = idOf(m);
			if (id) this.#seen.add(id);
		}
		const events = this.#held;
		this.#held = [];
		for (const event of events) this.#release?.(event);
		this.#resolveFirst(true);
	}

	/** parity: cycle :116. */
	noDispatch(kind) {
		if (!this.#committed) this.#denied = this.#userAborted ? "all" : kind;
	}

	/** parity: cycle :117 — TS collector's second half (the ChatGPT
	 * stream never marks usage; committed is the admission fact). */
	acceptsUsage(_message) {
		return this.#committed;
	}

	#resolveFirst(value) {
		if (!this.#firstResolved) {
			this.#firstResolved = true;
			this.#resolveAdmission(value);
		}
	}

	/** parity: cycle :119-150. Async only at restoreAutomatic. */
	async finishNativeCycle(settledMessages = this.#snapshot) {
		if (this.#localRejection) {
			const messages = settledMessages.filter((m) => !this.#automatic.has(idOf(m) ?? "") && !this.#rejectedContextIds.has(idOf(m) ?? ""));
			const retainedIds = new Set(messages.map(idOf).filter((id) => !!id));
			await this.#options.restoreAutomatic?.(this.#automatic, retainedIds);
			this.#resolveFirst(this.#anyDispatch);
			for (const event of this.#held) {
				if ((event.type === "message_start" || event.type === "message_end" || event.type === "message_update") &&
					(this.#automatic.has(idOf(event.message) ?? "") || this.#rejectedContextIds.has(idOf(event.message) ?? ""))) continue;
				this.#release?.(event);
			}
			this.#held = [];
			return { action: "settle", messages };
		}
		if (!this.#denied) {
			this.#resolveFirst(this.#anyDispatch);
			return { action: "settle", messages: [] };
		}
		const messages = this.#snapshot.filter((m) => !this.#automatic.has(idOf(m) ?? ""));
		const retainedIds = new Set(messages.map(idOf).filter((id) => !!id));
		await this.#options.restoreAutomatic?.(this.#automatic, retainedIds);
		this.#resolveFirst(false); // queue deferral installed before initial fire cargo returns
		this.#held = this.#held.filter((e) =>
			e.type === "turn_start" ||
			((e.type === "message_start" || e.type === "message_end") && e.message.role !== "assistant" && !this.#automatic.has(idOf(e.message) ?? "")));
		const retry = this.#denied === "background" && !this.#userAborted && !this.#resumed && this.#foregroundOwed && this.#scope && this.#options.scopeCurrent(this.#scope);
		if (retry) {
			this.#resumed = true;
			this.#options.purpose.background = false;
			this.#seen = retainedIds;
			this.#denied = undefined;
			// Staged automatic input must not be resurrected on foreground recovery.
			this.#options.staged = undefined;
			return { action: "resumeForeground", messages };
		}
		this.#held = [];
		return { action: "settle", messages };
	}
}
