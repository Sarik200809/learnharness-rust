// healEncodedArguments mirror tests — same cases as the canonical Rust
// implementation (crates/lh-agent/src/heal.rs). Keep the two in step.
// parity: learnharness/src/core/argument-heal.ts:58 — spec 02 §2.5; D10.
import { test } from "node:test";
import assert from "node:assert/strict";
import { healEncodedArguments } from "../src/heal.mjs";

const schema = (properties) => ({ type: "object", properties });

test("string-encoded enum literal heals; valid member passes through", () => {
	const s = schema({ mode: { anyOf: [{ type: "string", const: "recall" }, { type: "string", const: "discrimination" }] } });
	assert.deepEqual(healEncodedArguments({ mode: '"recall"' }, s), { mode: "recall" });
	assert.deepEqual(healEncodedArguments({ mode: "recall" }, s), { mode: "recall" });
	assert.deepEqual(healEncodedArguments({ mode: '"other"' }, s), { mode: '"other"' });
});

test("bare const, nested anyOf flatten, empty/falsy anyOf", () => {
	assert.deepEqual(
		healEncodedArguments({ kind: '"predict"' }, schema({ kind: { const: "predict" } })),
		{ kind: "predict" },
	);
	const nested = schema({ kind: { anyOf: [{ anyOf: [{ const: "a" }, { const: 7 }] }, { const: "b" }] } });
	assert.deepEqual(healEncodedArguments({ kind: '"b"' }, nested), { kind: "b" });
	assert.deepEqual(healEncodedArguments({ kind: "7" }, nested), { kind: 7 });
	// Empty anyOf is truthy: no literals, sibling const not consulted.
	assert.deepEqual(
		healEncodedArguments({ kind: '"a"' }, schema({ kind: { anyOf: [], const: "a" } })),
		{ kind: '"a"' },
	);
	// Falsy anyOf falls through to the bare const.
	assert.deepEqual(
		healEncodedArguments({ kind: '"a"' }, schema({ kind: { anyOf: null, const: "a" } })),
		{ kind: "a" },
	);
});

test("null union, boolean, number/integer, array branches", () => {
	const union = schema({ rung: { anyOf: [{ type: "string", const: "R0" }, { type: "null" }] } });
	assert.deepEqual(healEncodedArguments({ rung: "null" }, union), { rung: null });
	assert.deepEqual(healEncodedArguments({ rung: "null" }, schema({ rung: { type: "null" } })), { rung: null });
	assert.deepEqual(healEncodedArguments({ rung: "null" }, schema({ rung: { type: "string" } })), { rung: "null" });

	const s = schema({
		flag: { type: "boolean" },
		count: { type: "integer" },
		ratio: { type: "number" },
		items: { type: "array" },
	});
	assert.deepEqual(
		healEncodedArguments({ flag: "true", count: "3", ratio: "3.5", items: "[1,2]" }, s),
		{ flag: true, count: 3, ratio: 3.5, items: [1, 2] },
	);
	assert.deepEqual(healEncodedArguments({ count: "3.5" }, s), { count: 3.5 }); // validation rejects later, as in TS
	assert.deepEqual(healEncodedArguments({ flag: '"true"' }, s), { flag: '"true"' });
	assert.deepEqual(healEncodedArguments({ items: '{"a":1}' }, s), { items: '{"a":1}' });
});

test("non-object args/schema/properties and malformed props pass through", () => {
	const s = schema({ mode: { anyOf: [{ const: "recall" }] } });
	for (const args of ['"recall"', null, 42, ["x"]]) {
		assert.equal(healEncodedArguments(args, s), args);
	}
	for (const bad of [null, "object", 42, {}, { properties: null }, { properties: 0 }]) {
		assert.deepEqual(healEncodedArguments({ mode: '"recall"' }, bad), { mode: '"recall"' });
	}
	for (const prop of [5, "recall", null, true]) {
		assert.deepEqual(
			healEncodedArguments({ mode: '"recall"' }, schema({ mode: prop })),
			{ mode: '"recall"' },
		);
	}
	// type:"string" never heals; non-string raw values are skipped.
	assert.deepEqual(healEncodedArguments({ q: '"hi"' }, schema({ q: { type: "string" } })), { q: '"hi"' });
	assert.deepEqual(healEncodedArguments({ mode: 3 }, s), { mode: 3 });
});

test("array/object literals never match by value (SameValueZero identity)", () => {
	const s = schema({ v: { anyOf: [{ const: [1, 2] }, { const: { a: 1 } }] } });
	assert.deepEqual(healEncodedArguments({ v: "[1,2]" }, s), { v: "[1,2]" });
	assert.deepEqual(healEncodedArguments({ v: '{"a":1}' }, s), { v: '{"a":1}' });
});
