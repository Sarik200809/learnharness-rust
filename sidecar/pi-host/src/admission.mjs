// Worker-request admission pool + stream wrapper for pi-host.
// parity: learnharness/src/agent/worker-request-admission.ts — spec 03 §4.2, D2a.
//
// Deliberate simplification vs the TS original: there is no Claude
// continuation handoff here. In TS, `offerWorkerContinuation` is offered
// from exactly one place — the native Claude CLI adapter
// (src/agent/claude-code/stream.ts:681), which parks a live CLI subprocess
// on authenticated MCP tool calls and hands ownership of that parked child
// to the worker scope when the turn ends on toolUse. This sidecar has no
// Claude CLI adapter: `resolveEngine` (main.mjs) returns pi-ai
// `streamSimple` (HTTP SSE providers) or the faux provider, and neither
// parks a process awaiting tool results, and nothing here calls
// `offerWorkerContinuation`. For those generic sources TS itself aborts
// the source signal after the terminal (worker-request-admission.test.ts
// "a scoped worker still aborts generic sources after successful tool
// use"), which this wrapper does too. The load-bearing TS invariants are
// kept: one process-wide FIFO pool, default limit 8, permit acquired
// before the transport is invoked, queued cancellation on abort, and the
// permit released BEFORE the terminal event is yielded to the consumer /
// the result promise resolves (so a tool executing at capacity 1 can run
// a child request).
//
// TS also marks never-invoked usage unadmitted (`markUnadmittedUsage` in
// subscription-request-cycle.ts, a TS-local WeakSet). S2a unifies the
// marking into the shared sidecar WeakSet (subscription-usage.mjs): a
// synthetic failure message fabricated before the transport was ever
// invoked (`#source` never set) has its usage marked, so the DD-2
// `lhUsageAdmitted` stamp on that message_end reads false; failures
// after invocation are never marked here (cycle/stream laws own them).
// BYOK runs carry no annotation (absent ⇒ admitted, DD-2) — the mark
// is inert unless a subscription cycle stamps it.

import { AssistantMessageEventStream } from "@earendil-works/pi-ai/utils/event-stream";
import { markUnadmittedUsage } from "./subscription-usage.mjs";

export const DEFAULT_WORKER_LIMIT = 8;

/** TS `validLimit` (worker-request-admission.ts:16-19). Throws RangeError. */
export function validLimit(value) {
	if (!Number.isSafeInteger(value) || value <= 0) {
		throw new RangeError("Worker request concurrency must be a positive whole integer");
	}
	return value;
}

function abortError() {
	// TS cancel shape (worker-request-admission.ts:209): the synthetic
	// abort error consumers see is this DOMException.
	return new DOMException("Worker model request cancelled", "AbortError");
}

/**
 * One process-wide FIFO admission pool (TS `pool()`/`acquire`/`drain`).
 * `acquire(signal?)` resolves with an idempotent release function in
 * arrival order while `active < limit`. Aborting `signal` while queued
 * removes the waiter and rejects with the TS abort error; a signal
 * aborted after the grant has no effect here (ownership moved to the
 * release function, exactly as TS transfers it to `cancelAdmission`).
 * `setLimit` validates like TS `configureWorkerRequestAdmission`:
 * invalid values throw and leave the previous limit intact, an increase
 * drains the queue immediately, a decrease never cancels admitted work.
 */
export class WorkerAdmissionPool {
	#limit;
	#active = 0;
	#queue = [];

	constructor(limit = DEFAULT_WORKER_LIMIT) {
		this.#limit = validLimit(limit);
	}

	get limit() {
		return this.#limit;
	}

	get active() {
		return this.#active;
	}

	get queued() {
		return this.#queue.length;
	}

	setLimit(n) {
		this.#limit = validLimit(n);
		this.#drain();
	}

	#drain() {
		while (this.#active < this.#limit && this.#queue.length) {
			const waiter = this.#queue.shift();
			if (waiter.state !== "queued") continue;
			waiter.state = "active";
			this.#active++;
			let released = false;
			const release = () => {
				if (released) return;
				released = true;
				waiter.state = "cancelled";
				this.#active--;
				this.#drain();
			};
			waiter.grant(release);
		}
	}

	acquire(signal) {
		return new Promise((resolve, reject) => {
			if (signal?.aborted) {
				reject(abortError());
				return;
			}
			const waiter = { state: "queued", grant: undefined, onAbort: undefined };
			waiter.grant = (release) => {
				// Installed cancellation ownership ends at the grant.
				if (signal && waiter.onAbort) signal.removeEventListener("abort", waiter.onAbort);
				resolve(release);
			};
			if (signal) {
				waiter.onAbort = () => {
					if (waiter.state !== "queued") return;
					waiter.state = "cancelled";
					const i = this.#queue.indexOf(waiter);
					if (i >= 0) this.#queue.splice(i, 1);
					reject(abortError());
				};
				signal.addEventListener("abort", waiter.onAbort, { once: true });
			}
			this.#queue.push(waiter);
			this.#drain();
		});
	}
}

function zeroUsage() {
	return {
		input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0,
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 },
	};
}

/**
 * Pull-through admitted stream (simplified TS `WorkerRequestStream`):
 * acquires a permit in the constructor (queue position = streamFn call
 * order), invokes the real transport only once granted, forwards events
 * one pull at a time (no copied queue), and releases the permit in
 * `#finish` — before `super.end(message)` resolves `result()` and
 * before the terminal event is yielded. A source `result()` observer
 * (attached after the iterator is claimed, TS :194-200) finishes the
 * stream even when the consumer is paused, so a paused consumer never
 * retains a completed permit.
 */
class AdmittedStream extends AssistantMessageEventStream {
	#pool;
	#streamFn;
	#args;
	#source;
	#iterator;
	#partial;
	#final;
	#syntheticTerminal;
	#constructing = false;
	#claimed = false;
	#releasePermit;
	#ready;
	#resolveReady;
	#callerSignal;
	#admissionController = new AbortController();
	#sourceController = new AbortController();
	#onAbort = () => this.#cancel();

	constructor(pool, streamFn, args, runSignal) {
		super();
		this.#pool = pool;
		this.#streamFn = streamFn;
		this.#args = args;
		this.#ready = new Promise((resolve) => { this.#resolveReady = resolve; });
		const signals = [args[2]?.signal, runSignal].filter(Boolean);
		// AbortSignal.any composes the per-call signal Pi passes with the
		// per-run signal main.mjs aborts on `agent.abort` (TS :308).
		this.#callerSignal = signals.length
			? (typeof AbortSignal.any === "function" ? AbortSignal.any(signals) : signals[0])
			: undefined;
		this.#callerSignal?.addEventListener("abort", this.#onAbort, { once: true });
		if (this.#callerSignal?.aborted) {
			this.#cancel();
		} else {
			this.#pool.acquire(this.#admissionController.signal).then(
				(release) => {
					this.#releasePermit = release;
					if (this.#final) { release(); return; }
					if (this.#callerSignal?.aborted) { this.#cancel(); return; }
					void this.#start();
				},
				() => { /* aborted while queued; #finish already ran via #cancel */ },
			);
		}
	}

	// TS `failure` (:119-132) incl. the unadmitted-usage mark for a
	// never-invoked transport (worker-request-admission.ts:130,
	// `if (!this.invoked)`): `#source` is set only when the real
	// streamFn was called, so a synthetic message fabricated before
	// that point marks its fresh zero usage.
	#failure(aborted, error) {
		const model = this.#args[0];
		const base = this.#partial ?? {
			role: "assistant", api: model.api, provider: model.provider, model: model.id,
			content: [], timestamp: Date.now(), usage: zeroUsage(),
		};
		if (!this.#source && !this.#partial) markUnadmittedUsage(base.usage);
		return {
			...base,
			stopReason: aborted ? "aborted" : "error",
			errorMessage: aborted
				? "Worker model request cancelled"
				: error instanceof Error ? error.message : "Worker model request failed or ended without a terminal response",
		};
	}

	#finish(message, synthetic = false) {
		if (this.#final) return;
		this.#final = message;
		if (synthetic) {
			this.#syntheticTerminal = {
				type: "error",
				reason: message.stopReason === "aborted" ? "aborted" : "error",
				error: message,
			};
		}
		// Cancel a still-queued admission (no-op once granted), then
		// release BEFORE resolving the result or yielding any terminal.
		this.#admissionController.abort();
		this.#releasePermit?.();
		this.#callerSignal?.removeEventListener("abort", this.#onAbort);
		super.end(message);
		this.#resolveReady();
	}

	#stopSource() {
		this.#sourceController.abort();
		try { this.#source?.end?.(this.#final); } catch { /* cancellation is best effort */ }
		try { void Promise.resolve(this.#iterator?.return?.()).catch(() => {}); } catch { /* likewise */ }
	}

	#cancel() {
		if (this.#constructing && !this.#final) {
			// A synchronous factory can abort its caller before returning
			// the source (TS :157-163): deliver abort now, observe the
			// returned source's native result in #start, cancel after.
			this.#sourceController.abort();
			return;
		}
		const complete = () => {
			if (!this.#final) this.#finish(this.#failure(true), true);
			this.#stopSource();
			this.#resolveReady();
		};
		if (this.#source && !this.#final) {
			// Give a native abort handler's synchronously supplied
			// terminal/result first refusal (TS :169-173).
			this.#sourceController.abort();
			queueMicrotask(complete);
		} else {
			complete();
		}
	}

	async #start() {
		try {
			if (this.#final) return;
			const [model, context, options] = this.#args;
			let source;
			this.#constructing = true;
			try {
				source = this.#streamFn(model, context, { ...options, signal: this.#sourceController.signal });
			} finally {
				this.#constructing = false;
			}
			// Runtime thenables tolerated, as in TS :182-192.
			if (source && typeof source.then === "function") source = await source;
			this.#source = source;
			if (this.#final) { this.#stopSource(); return; }
			// Claim the iterator FIRST; only then is `result()` a passive
			// observer rather than a competing drain (TS :194-195).
			this.#iterator = source[Symbol.asyncIterator]();
			if (typeof source.result === "function") {
				try {
					void Promise.resolve(source.result()).then(
						(message) => this.#finish(message),
						(error) => { this.#finish(this.#failure(false, error), true); this.#stopSource(); },
					).catch(() => {});
				} catch (error) {
					this.#finish(this.#failure(this.#sourceController.signal.aborted, error), true);
					this.#stopSource();
				}
			}
			if (this.#sourceController.signal.aborted) this.#cancel();
		} catch (error) {
			this.#finish(this.#failure(this.#sourceController.signal.aborted, error), true);
			this.#stopSource();
		} finally {
			this.#resolveReady();
		}
	}

	async #next() {
		const signal = this.#sourceController.signal;
		if (signal.aborted) throw abortError();
		let onAbort;
		const cancelled = new Promise((_resolve, reject) => {
			onAbort = () => reject(abortError());
			signal.addEventListener("abort", onAbort, { once: true });
		});
		try {
			// Race attaches handlers to the source next() even if it
			// settles after cancellation (TS :216-220).
			return await Promise.race([this.#iterator.next(), cancelled]);
		} finally {
			signal.removeEventListener("abort", onAbort);
		}
	}

	async *#events() {
		let terminal = false;
		try {
			await this.#ready;
			if (!this.#iterator) {
				terminal = true;
				if (this.#syntheticTerminal) yield this.#syntheticTerminal;
				return;
			}
			while (true) {
				const next = await this.#next();
				if (next.done) break;
				const event = next.value;
				if (event && "partial" in event) this.#partial = event.partial;
				if (event?.type === "done" || event?.type === "error") {
					// #finish releases the permit before this yield.
					this.#finish(event.type === "done" ? event.message : event.error);
					terminal = true;
				}
				yield event;
				if (terminal) return;
			}
			// end(message) is a valid result-only completion (the result
			// observer already finished); end() without a message is not.
			if (!this.#final) this.#finish(this.#failure(false), true);
			terminal = true;
			if (this.#syntheticTerminal) yield this.#syntheticTerminal;
		} catch (error) {
			if (!this.#final) this.#finish(this.#failure(this.#sourceController.signal.aborted, error), true);
			terminal = true;
			if (this.#syntheticTerminal) yield this.#syntheticTerminal;
			else if (this.#final?.stopReason === "error" || this.#final?.stopReason === "aborted") {
				// A native abort result can win before the bounded next()
				// unwinds; retain the actual message (TS :253-257).
				yield { type: "error", reason: this.#final.stopReason, error: this.#final };
			}
		} finally {
			if (!terminal) this.#cancel();
			else this.#stopSource();
		}
	}

	[Symbol.asyncIterator]() {
		if (this.#claimed) throw new Error("Worker request streams support one consumer");
		this.#claimed = true;
		const iterator = this.#events();
		// An unstarted generator's return() skips its finally block;
		// cancel BEFORE delegating, as in TS :271-277.
		const originalReturn = iterator.return.bind(iterator);
		iterator.return = (value) => {
			this.#cancel();
			return originalReturn(value);
		};
		return iterator;
	}

	/** Public cancellation seam (TS :282-287): finish, release, stop source. */
	end(message) {
		if (!this.#final) this.#finish(message ?? this.#failure(true), message === undefined);
		this.#stopSource();
		this.#resolveReady();
	}

	result() {
		if (!this.#claimed) {
			void (async () => {
				for await (const _event of this) { /* bounded: discard, never retain */ }
			})().catch(() => {});
		}
		return super.result();
	}
}

/**
 * Wrap a Pi `streamFn` so each model request holds a pool permit from
 * call until its terminal event, released before that terminal reaches
 * the consumer. `runSignal` (the per-run abort signal) composes with the
 * per-call `options.signal` Pi passes: aborting either cancels a queued
 * acquire or aborts the source.
 */
export function wrapStreamFn(pool, streamFn, runSignal) {
	return (model, context, options) => new AdmittedStream(pool, streamFn, [model, context, options], runSignal);
}
