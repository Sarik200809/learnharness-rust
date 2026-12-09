// healEncodedArguments — the synchronous mirror applied at Pi's
// prepareArguments seam (parity: learnharness/src/core/argument-heal.ts:58 —
// spec 02 §2.5; D10). Canonical Rust implementation:
// crates/lh-agent/src/heal.rs. Keep the two behaviour-identical; both are
// pinned by tests with the same cases.
//
// Why a local copy instead of forwarding to the Rust host: Pi 1.7's
// prepareArguments seam is SYNCHRONOUS — its type is
// `(args: unknown) => params` (pi-agent-core types.d.ts) and agent-loop.js
// calls it without await, then structuredClone()s the result for schema
// validation. An async prepareArguments awaiting a `hook.prepareArguments`
// host round-trip hands validation a Promise, structuredClone throws
// ("#<Promise> could not be cloned"), and EVERY tool call fails before
// execute (verified against pi-agent-core 1.7.0). The Rust host therefore
// cannot be in this loop today. Until Pi awaits the seam, this pure
// function — the TS oracle's own
// algorithm, already JavaScript — runs locally. This is the one deliberate
// exception to "no LearnHarness logic in the sidecar": the seam itself
// forces it. Infallibility matches the Rust port: malformed-schema throw
// paths in the TS original are treated as "no literals" (schemas are the
// app's own declarations, always well-formed).

function literalsOf(prop, out) {
	if (!prop || typeof prop !== "object") return;
	if (prop.anyOf) {
		if (Array.isArray(prop.anyOf)) {
			for (const m of prop.anyOf) literalsOf(m, out);
		}
		return;
	}
	if ("const" in prop) out.push(prop.const);
}

function acceptsNull(prop) {
	if (!prop || typeof prop !== "object") return false;
	if (prop.type === "null") return true;
	return Array.isArray(prop.anyOf) && prop.anyOf.some((m) => m?.type === "null");
}

function tryParse(raw) {
	try {
		return JSON.parse(raw);
	} catch {
		return undefined;
	}
}

export function healEncodedArguments(args, schema) {
	if (typeof args !== "object" || args === null || Array.isArray(args)) return args;
	if (!schema || typeof schema !== "object") return args;
	const properties = schema.properties;
	if (!properties) return args;
	let healed = null;
	for (const [key, prop] of Object.entries(properties)) {
		const raw = args[key];
		if (typeof raw !== "string") continue;
		const parsed = tryParse(raw);
		let fixed;
		const literals = [];
		literalsOf(prop, literals);
		if (literals.length > 0) {
			if (literals.includes(raw)) continue; // already a valid member
			if (literals.includes(parsed)) fixed = parsed;
		}
		// The literal branch does not cover null (Type.Null carries no const).
		if (fixed === undefined && acceptsNull(prop) && parsed === null) fixed = null;
		const type = prop && typeof prop === "object" ? prop.type : undefined;
		if (fixed === undefined && type === "boolean" && typeof parsed === "boolean") fixed = parsed;
		if (
			fixed === undefined &&
			(type === "number" || type === "integer") &&
			typeof parsed === "number"
		) {
			fixed = parsed;
		}
		if (fixed === undefined && type === "array" && Array.isArray(parsed)) fixed = parsed;
		if (fixed !== undefined) {
			healed ??= { ...args };
			healed[key] = fixed;
		}
	}
	return healed ?? args;
}
