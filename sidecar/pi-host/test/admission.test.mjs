// Worker-admission pool + admitted-stream tests (offline).
// parity: learnharness/tests/worker-request-admission.test.ts — spec 03 §4.2, D2a.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import { AssistantMessageEventStream } from "@earendil-works/pi-ai/utils/event-stream";
import { WorkerAdmissionPool, validLimit, wrapStreamFn } from "../src/admission.mjs";

const tick = () => new Promise((resolve) => setImmediate(resolve));
const model = { api: "fixture", provider: "fixture", id: "synthetic" };
const context = { messages: [] };

function message(stopReason = "stop") {
	return {
		role: "assistant", api: model.api, provider: model.provider, model: model.id, timestamp: 1,
		content: [], stopReason,
		usage: { input: 3, output: 4, cacheRead: 0, cacheWrite: 0, totalTokens: 7, cost: { input: 1, output: 2, cacheRead: 0, cacheWrite: 0, total: 3 } },
	};
}

function finish(source, value = message()) {
	if (value.stopReason === "error" || value.stopReason === "aborted") {
		source.push({ type: "error", reason: value.stopReason, error: value });
	} else if (value.stopReason !== "pending") {
		source.push({ type: "done", reason: value.stopReason, message: value });
	}
	source.end();
	return value;
}

/** A wrapped fixture transport recording every invocation + signal. */
function fixture(pool) {
	const sources = [];
	const signals = [];
	const streamFn = wrapStreamFn(pool, (_model, _context, options) => {
		const source = new AssistantMessageEventStream();
		sources.push(source);
		signals.push(options.signal);
		return source;
	});
	return { streamFn, sources, signals, call: (signal, runSignal) => {
		const wrapped = runSignal === undefined ? streamFn : wrapStreamFn(pool, (_m, _c, o) => streamFn(_m, _c, o), runSignal);
		return wrapped(model, context, { signal });
	} };
}

test("invalid limits throw RangeError and leave the previous limit intact", () => {
	for (const bad of [0, -1, 1.5, NaN, Infinity, Number.MAX_SAFE_INTEGER + 1, "2", null]) {
		assert.throws(() => validLimit(bad), RangeError, String(bad));
		assert.throws(() => new WorkerAdmissionPool(bad), /positive whole integer/);
	}
	const pool = new WorkerAdmissionPool(2);
	for (const bad of [0, -3, 2.5]) assert.throws(() => pool.setLimit(bad), RangeError);
	assert.equal(pool.limit, 2, "failed setLimit preserves the last valid limit");
	assert.equal(new WorkerAdmissionPool().limit, 8, "default capacity is eight (TS DEFAULT_LIMIT)");
});

test("grants are FIFO in arrival order; release is idempotent", async () => {
	const pool = new WorkerAdmissionPool(1);
	const order = [];
	const releaseA = await pool.acquire();
	const bPromise = pool.acquire().then((r) => { order.push("b"); return r; });
	const cPromise = pool.acquire().then((r) => { order.push("c"); return r; });
	await tick();
	assert.equal(pool.active, 1);
	assert.equal(pool.queued, 2);
	releaseA();
	releaseA(); // idempotent: no double decrement, no double drain
	await tick();
	assert.deepEqual(order, ["b"]);
	assert.equal(pool.active, 1);
	const releaseB = await bPromise;
	releaseB();
	const releaseC = await cPromise;
	assert.deepEqual(order, ["b", "c"]);
	releaseC();
	assert.equal(pool.active, 0);
	assert.equal(pool.queued, 0);
});

test("limit increase drains immediately; decrease never cancels admitted work", async () => {
	const pool = new WorkerAdmissionPool(1);
	const releaseA = await pool.acquire();
	let bGranted = false;
	const bPromise = pool.acquire().then((r) => { bGranted = true; return r; });
	await tick();
	assert.equal(bGranted, false);
	pool.setLimit(2);
	const releaseB = await bPromise;
	assert.equal(pool.active, 2);
	// Decrease below active: admitted work is untouched, the next waiter
	// waits until active drops under the new limit.
	let cGranted = false;
	const cPromise = pool.acquire().then((r) => { cGranted = true; return r; });
	pool.setLimit(1);
	await tick();
	assert.equal(cGranted, false);
	releaseA();
	await tick();
	assert.equal(cGranted, false, "active (1) is not below the decreased limit (1)");
	releaseB();
	const releaseC = await cPromise;
	assert.equal(pool.active, 1);
	releaseC();
	assert.equal(pool.active, 0);
});

test("aborting a queued acquire removes the waiter and rejects with the TS abort error", async () => {
	const pool = new WorkerAdmissionPool(1);
	const releaseA = await pool.acquire();
	const controller = new AbortController();
	const bPromise = pool.acquire(controller.signal);
	const cPromise = pool.acquire();
	await tick();
	assert.equal(pool.queued, 2);
	controller.abort();
	await assert.rejects(bPromise, (err) => {
		assert.equal(err.name, "AbortError");
		assert.equal(err.message, "Worker model request cancelled");
		return true;
	});
	assert.equal(pool.queued, 1, "aborted waiter removed; the next waiter keeps its place");
	// Pre-aborted signals never enqueue.
	await assert.rejects(pool.acquire(controller.signal), /cancelled/);
	assert.equal(pool.queued, 1);
	releaseA();
	const releaseC = await cPromise;
	releaseC();
	assert.equal(pool.active, 0);
});

test("wrapped stream releases the permit BEFORE the terminal reaches the consumer", async () => {
	const pool = new WorkerAdmissionPool(1);
	const f = fixture(pool);
	const stream = f.call();
	const iterator = stream[Symbol.asyncIterator]();
	await tick();
	assert.equal(f.sources.length, 1, "transport invoked once granted");
	const partial = message("pending");
	f.sources[0].push({ type: "start", partial });
	assert.equal((await iterator.next()).value.type, "start");
	assert.equal(pool.active, 1, "permit held across non-terminal yields");
	const final = message("toolUse");
	f.sources[0].push({ type: "done", reason: "toolUse", message: final });
	f.sources[0].end();
	const terminal = await iterator.next();
	assert.equal(terminal.value.type, "done");
	assert.equal(pool.active, 0, "permit already released when the consumer sees the terminal");
	assert.equal(await stream.result(), final);
	await iterator.return();
});

test("source completion releases a paused consumer's permit (result observer)", async () => {
	const pool = new WorkerAdmissionPool(1);
	const f = fixture(pool);
	const a = f.call();
	const iterator = a[Symbol.asyncIterator]();
	const first = iterator.next();
	await tick();
	f.sources[0].push({ type: "start", partial: message("pending") });
	await first;
	const b = f.call();
	const secondResult = b.result();
	await tick();
	assert.equal(f.sources.length, 1, "second request queued at capacity one");
	const final = message();
	finish(f.sources[0], final);
	await tick();
	assert.equal(f.sources.length, 2, "paused consumer does not retain the completed permit");
	assert.equal(pool.active, 1);
	finish(f.sources[1]);
	await secondResult;
	assert.equal(await a.result(), final);
	await iterator.return();
	assert.equal(pool.active, 0);
});

test("aborting a queued wrapped request never invokes the transport", async () => {
	const pool = new WorkerAdmissionPool(1);
	const occupy = await pool.acquire();
	const f = fixture(pool);
	const controller = new AbortController();
	const stream = f.call(controller.signal);
	const result = stream.result();
	await tick();
	controller.abort();
	const aborted = await result;
	assert.equal(aborted.stopReason, "aborted");
	assert.equal(aborted.errorMessage, "Worker model request cancelled");
	assert.equal(aborted.usage.totalTokens, 0, "never invoked: zero-usage synthetic abort");
	assert.equal(f.sources.length, 0);
	occupy();
	await tick();
	assert.equal(f.sources.length, 0, "granting the freed slot does not resurrect the aborted request");
	assert.equal(pool.active, 0);
});

test("per-run signal abort cancels a queued acquire through the composition", async () => {
	const pool = new WorkerAdmissionPool(1);
	const occupy = await pool.acquire();
	const f = fixture(pool);
	const runController = new AbortController();
	const stream = f.call(undefined, runController.signal);
	const result = stream.result();
	await tick();
	runController.abort();
	assert.equal((await result).stopReason, "aborted");
	assert.equal(f.sources.length, 0);
	occupy();
	assert.equal(pool.active, 0);
});

test("active abort preserves the source's own aborted terminal and usage", async () => {
	const pool = new WorkerAdmissionPool(1);
	const actual = message("aborted");
	actual.errorMessage = "native cancellation";
	const streamFn = wrapStreamFn(pool, (_m, _c, options) => {
		const source = new AssistantMessageEventStream();
		options.signal.addEventListener("abort", () => finish(source, actual), { once: true });
		return source;
	});
	const controller = new AbortController();
	const stream = streamFn(model, context, { signal: controller.signal });
	const iterator = stream[Symbol.asyncIterator]();
	const pending = iterator.next();
	await tick();
	controller.abort();
	const terminal = await pending;
	assert.equal(terminal.value.type, "error");
	assert.equal(terminal.value.error, actual, "native abort terminal wins over the synthetic one");
	assert.equal(await stream.result(), actual);
	assert.equal(pool.active, 0);
	await iterator.return();
});

test("early iterator return releases the permit and aborts the source", async () => {
	const pool = new WorkerAdmissionPool(1);
	const f = fixture(pool);
	const stream = f.call();
	const iterator = stream[Symbol.asyncIterator]();
	const pending = iterator.next();
	await tick();
	assert.equal(f.sources.length, 1);
	await iterator.return();
	await pending;
	assert.equal((await stream.result()).stopReason, "aborted");
	assert.equal(f.signals[0].aborted, true);
	assert.equal(pool.active, 0);
});

// ─── main.mjs integration: the wrapped path through a real Agent ──────────
const MAIN = fileURLToPath(new URL("../src/main.mjs", import.meta.url));

function startHost(handlers) {
	const child = spawn(process.execPath, [MAIN], { stdio: ["pipe", "pipe", "inherit"] });
	const rl = createInterface({ input: child.stdout });
	let nextId = 1;
	const waiters = new Map();
	const events = [];
	rl.on("line", async (line) => {
		const msg = JSON.parse(line);
		if (msg.method && msg.id !== undefined) {
			const result = await handlers[msg.method](msg.params);
			child.stdin.write(JSON.stringify({ id: msg.id, result }) + "\n");
		} else if (msg.method) {
			events.push(msg.params);
		} else {
			const w = waiters.get(msg.id);
			waiters.delete(msg.id);
			msg.error ? w.reject(new Error(msg.error.message)) : w.resolve(msg.result);
		}
	});
	return {
		events,
		call(method, params) {
			const id = nextId++;
			return new Promise((resolve, reject) => {
				waiters.set(id, { resolve, reject });
				child.stdin.write(JSON.stringify({ id, method, params }) + "\n");
			});
		},
		close: () => child.kill(),
	};
}

const passthrough = { "hook.convertToLlm": ({ messages }) => ({ messages: messages.map(({ id, ...m }) => m) }) };

test("agent.run with workerConcurrency completes a tool turn at capacity one", async () => {
	const calls = [];
	const host = startHost({
		...passthrough,
		"tool.execute": (p) => {
			calls.push(p);
			return { content: [{ type: "text", text: "done" }], details: null, isError: false };
		},
	});
	try {
		// Capacity one across BOTH model requests of the run: the second
		// request can only be admitted after the first terminal released
		// its permit before yielding (the run completing at all is the
		// release-before-tools proof at the Agent level; pool-level
		// ordering is proven above).
		const r = await host.call("agent.run", {
			runId: "w1",
			model: {
				provider: "faux", id: "faux",
				faux: {
					steps: [
						{ content: [{ type: "toolCall", id: "c1", name: "ask_user_question", arguments: { question: "Q?" } }] },
						{ content: [{ type: "text", text: "after tool" }] },
					],
				},
			},
			systemPrompt: "s",
			tools: [{ name: "ask_user_question", description: "ask", parameters: { type: "object", properties: { question: { type: "string" } }, required: ["question"] } }],
			messages: [],
			prompt: [{ role: "user", content: "go", timestamp: 1 }],
			workerConcurrency: 1,
		});
		assert.equal(calls.length, 1);
		assert.equal(r.messages.at(-1).content[0].text, "after tool");
	} finally {
		host.close();
	}
});

test("agent.run with an invalid workerConcurrency surfaces the RangeError as the run error", async () => {
	const host = startHost(passthrough);
	try {
		await assert.rejects(
			host.call("agent.run", {
				runId: "w2",
				model: { provider: "faux", id: "faux", faux: { steps: [{ content: [{ type: "text", text: "x" }] }] } },
				systemPrompt: "s",
				tools: [],
				messages: [],
				prompt: [{ role: "user", content: "go", timestamp: 1 }],
				workerConcurrency: 0,
			}),
			/Worker request concurrency must be a positive whole integer/,
		);
	} finally {
		host.close();
	}
});
