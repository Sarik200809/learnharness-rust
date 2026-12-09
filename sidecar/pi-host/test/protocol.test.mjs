// Protocol smoke tests: drive pi-host the way the Rust host does, with the
// scripted faux provider (no network, no keys).
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";

const MAIN = fileURLToPath(new URL("../src/main.mjs", import.meta.url));

/** A minimal host: answers callbacks with `handlers`, collects notifications. */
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

test("hello reports versions", async () => {
	const host = startHost(passthrough);
	const r = await host.call("hello", {});
	assert.equal(r.protocolVersion, 1);
	assert.match(r.piAiVersion, /^1\.7\./);
	host.close();
});

test("text-only run returns user + assistant messages", async () => {
	const host = startHost(passthrough);
	const r = await host.call("agent.run", {
		runId: "r1",
		model: { provider: "faux", id: "faux", faux: { steps: [{ content: [{ type: "text", text: "Hello learner" }] }] } },
		systemPrompt: "You are a tutor.",
		tools: [],
		messages: [],
		prompt: [{ role: "user", content: "hi", timestamp: 1 }],
	});
	assert.equal(r.messages.length, 2);
	assert.equal(r.messages[1].role, "assistant");
	assert.equal(r.messages[1].content[0].text, "Hello learner");
	assert.ok(host.events.some((e) => e.event.type === "agent_end"));
	host.close();
});

test("tool calls go to the host and finishTurn can end the run", async () => {
	const calls = [];
	const host = startHost({
		...passthrough,
		"tool.execute": (p) => {
			calls.push(p);
			return { content: [{ type: "text", text: "Question posed" }], details: null, isError: false };
		},
		"hook.finishTurn": () => ({ action: "end" }),
	});
	const r = await host.call("agent.run", {
		runId: "r2",
		model: {
			provider: "faux",
			id: "faux",
			faux: {
				steps: [
					{ content: [{ type: "toolCall", id: "call_1", name: "ask_user_question", arguments: { question: "Q?", options: [{ label: "a" }, { label: "b" }] } }] },
					{ content: [{ type: "text", text: "should not be reached" }] },
				],
			},
		},
		systemPrompt: "s",
		tools: [{ name: "ask_user_question", description: "ask", parameters: { type: "object", properties: { question: { type: "string" }, options: { type: "array" } }, required: ["question"] } }],
		messages: [],
		prompt: [{ role: "user", content: "go", timestamp: 1 }],
		hooks: { finishTurn: true },
	});
	assert.equal(calls.length, 1);
	assert.equal(calls[0].toolName, "ask_user_question");
	assert.equal(calls[0].toolCallId, "call_1");
	const roles = r.messages.map((m) => m.role);
	assert.deepEqual(roles, ["user", "assistant", "toolResult"]);
	host.close();
});

// Side-chat delivery hooks (S2): prepareNextTurnWithContext appends
// host entries mid-run; a validateContext {error} throws through Pi's
// failed-response lifecycle, synthesizing the exact local-refusal
// assistant (empty text, zero usage, exact errorMessage).
const sidePassthrough = {
	"hook.convertToLlm": ({ messages }) =>
		({
			messages: messages.map((m) =>
				m.role === "custom"
					? { role: "user", content: m.content, timestamp: m.timestamp }
					: (({ id, ...rest }) => rest)(m),
			),
		}),
	"tool.execute": () => ({ content: [{ type: "text", text: "ok" }], details: null, isError: false }),
};

test("contextUpdates entries append mid-run via prepareNextTurnWithContext", async () => {
	const entry = {
		id: "exchange_side_x_update_1",
		role: "custom",
		customType: "side-question",
		content: "ENTRY-TEXT",
		display: false,
		timestamp: 5,
		details: { threadId: "side_x", updates: [] },
	};
	let updatesCalls = 0;
	const host = startHost({
		...sidePassthrough,
		"hook.contextUpdates": ({ messages }) => {
			updatesCalls++;
			assert.ok(messages.some((m) => m.role === "toolResult"), "live messages incl. tool result");
			return { messages: [entry] };
		},
		"hook.validateContext": ({ messages }) => {
			assert.ok(messages.length >= 2);
			return {};
		},
	});
	const r = await host.call("agent.run", {
		runId: "r-side-1",
		model: {
			provider: "faux",
			id: "faux",
			faux: {
				steps: [
					{ content: [{ type: "toolCall", id: "call_1", name: "noop", arguments: {} }] },
					{ content: [{ type: "text", text: "after entry" }] },
				],
			},
		},
		systemPrompt: "s",
		tools: [{ name: "noop", description: "n", parameters: { type: "object", properties: {} } }],
		messages: [],
		prompt: [{ role: "user", content: "go", timestamp: 1 }],
		hooks: { contextUpdates: true, validateContext: true },
	});
	assert.equal(updatesCalls, 1);
	const ids = r.messages.map((m) => m.id);
	assert.ok(ids.includes("exchange_side_x_update_1"), "entry in transcript");
	const entryAt = r.messages.findIndex((m) => m.id === "exchange_side_x_update_1");
	const replyAt = r.messages.findIndex((m) => m.content?.[0]?.text === "after entry");
	assert.ok(entryAt >= 0 && replyAt > entryAt, "entry precedes the reply that saw it");
	host.close();
});

test("validateContext error synthesizes the zero-usage budget failure", async () => {
	const BUDGET = "New side-chat exchanges exceed the selected model's context budget.";
	const host = startHost({
		...sidePassthrough,
		"hook.validateContext": () => ({ error: BUDGET }),
	});
	const r = await host.call("agent.run", {
		runId: "r-side-2",
		model: {
			provider: "faux",
			id: "faux",
			faux: { steps: [{ content: [{ type: "text", text: "never reached" }] }] },
		},
		systemPrompt: "s",
		tools: [],
		messages: [],
		prompt: [{ role: "user", content: "go", timestamp: 1 }],
		hooks: { validateContext: true },
	});
	const last = r.messages.at(-1);
	assert.equal(last.role, "assistant");
	assert.equal(last.stopReason, "error");
	assert.equal(last.errorMessage, BUDGET);
	assert.deepEqual(last.content, [{ type: "text", text: "" }]);
	assert.equal(last.usage.input, 0);
	assert.equal(last.usage.output, 0);
	assert.equal(last.usage.totalTokens, 0);
	assert.equal(last.usage.cost.total, 0);
	assert.equal(r.errorMessage, BUDGET);
	host.close();
});
