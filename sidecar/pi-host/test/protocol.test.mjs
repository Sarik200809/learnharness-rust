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
