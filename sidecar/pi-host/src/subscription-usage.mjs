// Transient usage-admission identity + the DD-2 wire annotation.
// parity: learnharness/src/agent/subscription-request-cycle.ts:7-12 —
// the TS `WeakSet` of never-dispatched usage objects. In TS the usage
// object flows by reference from provider stream to subscriber in one
// process; across this sidecar's JSON seam that identity cannot cross,
// so the sidecar stamps `lhUsageAdmitted` on outgoing `message_end`
// notifications (spike DD-2, spec/spikes/subscription-cycle.md §5) and
// the Rust host strips it at ingestion — it is never persisted. The
// field name is pinned by crates/lh-pi-protocol
// (`LH_USAGE_ADMITTED_ANNOTATION`); absent annotation ⇒ admitted (BYOK).
//
// S2a scope: the stamp is written ONLY on copied notifications at the
// sidecar seam (see `stampMessageEnd`). The objects Pi holds (and the
// transcript `agent.run` returns) are never mutated, so no persisted
// shape the sidecar writes can carry the annotation.

/** DD-2 annotation field name. Keep identical to lh-pi-protocol's
 * `LH_USAGE_ADMITTED_ANNOTATION` (pinned by protocol tests). */
export const LH_USAGE_ADMITTED_ANNOTATION = "lhUsageAdmitted";

const USAGE_KEY = Symbol.for("lh.subscription.unadmittedUsage");
const usageGlobal = globalThis;
const unadmittedUsage = usageGlobal[USAGE_KEY] ??= new WeakSet();

/** parity: subscription-request-cycle.ts:11 — mark a usage object whose
 * request never reached the provider. */
export function markUnadmittedUsage(usage) {
	if (usage && (typeof usage === "object" || typeof usage === "function")) unadmittedUsage.add(usage);
}

/** parity: subscription-request-cycle.ts:12 — admitted unless positively marked. */
export function usageWasAdmitted(usage) {
	return !unadmittedUsage.has(usage);
}

/**
 * The DD-2 stamp for one outgoing `message_end` event (teacher-agent.ts:437
 * collector law, minus the aborted check which stays Rust-side): admitted
 * iff the usage was not marked unadmitted AND the cycle accepted it
 * (committed). Returns a shallow copy with the annotation on assistant
 * messages carrying a usage object; anything else passes through
 * untouched (same reference). Never mutates the input message.
 */
export function stampMessageEnd(event, admitted) {
	if (!event || event.type !== "message_end") return event;
	const message = event.message;
	if (!message || message.role !== "assistant" || !message.usage || typeof message.usage !== "object") return event;
	return { ...event, message: { ...message, [LH_USAGE_ADMITTED_ANNOTATION]: admitted } };
}

/** Remove the DD-2 annotation from a message copy (defensive seam for any
 * shape the sidecar itself serializes back to the host as a transcript). */
export function stripUsageAnnotation(message) {
	if (!message || typeof message !== "object" || !(LH_USAGE_ADMITTED_ANNOTATION in message)) return message;
	const { [LH_USAGE_ADMITTED_ANNOTATION]: _stripped, ...rest } = message;
	return rest;
}
