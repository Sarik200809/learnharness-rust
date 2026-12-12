// S3a substrate-wire pins: `agent.clearSteeringQueue` semantics and the
// `subscription.change` notification (bridge onChange → host).
// Oracle: learnharness/src/server/jobs.ts:389-399 (restore leg),
// :656-671 (onSubscriptionChange listener), and
// src/agent/subscription-connections.ts:20-23 (no-arg listener).
// Faux provider / stub fetch only; temp 0600 credential fixture for the
// native leg; no network.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";
import { ChatGPTBridge } from "../src/chatgpt-bridge.mjs";
import { NativeSubscriptionBridge } from "../src/native-bridge.mjs";
import { wireSubscriptionChanges } from "../src/subscription-change.mjs";

const MAIN = fileURLToPath(new URL("../src/main.mjs", import.meta.url));
const NATIVE_STUB_PRELOAD = fileURLToPath(new URL("./fixtures/native-fetch-stub.mjs", import.meta.url));
const UUID = "123e4567-e89b-42d3-a456-426614174000";

function startHost(handlers, env = {}) {
	const child = spawn(process.execPath, [MAIN], { stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, ...env } });
	const rl = createInterface({ input: child.stdout });
	let nextId = 1;
	const waiters = new Map();
	const events = [];
	const notifications = [];
	rl.on("line", async (line) => {
		const msg = JSON.parse(line);
		if (msg.method && msg.id !== undefined) {
			const result = await handlers[msg.method](msg.params);
			child.stdin.write(JSON.stringify({ id: msg.id, result }) + "\n");
		} else if (msg.method) {
			notifications.push({ method: msg.method, params: msg.params });
			if (msg.method === "agent.event") events.push(msg.params);
		} else {
			const w = waiters.get(msg.id);
			waiters.delete(msg.id);
			msg.error ? w.reject(new Error(msg.error.message)) : w.resolve(msg.result);
		}
	});
	return {
		events,
		notifications,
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

const changes = (host) => host.notifications.filter((n) => n.method === "subscription.change");

async function waitFor(predicate, what) {
	const deadline = Date.now() + 5000;
	while (!predicate()) {
		if (Date.now() > deadline) throw new Error(`timed out waiting for ${what}`);
		await new Promise((r) => setTimeout(r, 10));
	}
}

test("agent.clearSteeringQueue drops queued steers; a re-steer after the clear still delivers", async () => {
	let releaseTool;
	let toolEntered = false;
	const llmRequests = [];
	const host = startHost({
		"hook.convertToLlm": ({ messages }) => {
			llmRequests.push(messages);
			return { messages: messages.map(({ id, ...m }) => m) };
		},
		"tool.execute": () => {
			toolEntered = true;
			return new Promise((r) => { releaseTool = r; });
		},
	});
	try {
		const run = host.call("agent.run", {
			runId: "clear-1",
			model: {
				provider: "faux", id: "faux",
				faux: { steps: [
					{ content: [{ type: "toolCall", id: "call_1", name: "noop", arguments: {} }] },
					{ content: [{ type: "text", text: "done" }] },
				] },
			},
			systemPrompt: "s",
			tools: [{ name: "noop", description: "n", parameters: { type: "object", properties: {} } }],
			messages: [],
			prompt: [{ role: "user", content: "go", timestamp: 1 }],
		});
		await waitFor(() => toolEntered, "tool execution to block the first turn");
		const autoCleared = { id: "auto-cleared", role: "user", content: "Automatic result", timestamp: 2 };
		const learnerCleared = { id: "learner-cleared", role: "user", content: "Cleared learner", timestamp: 3 };
		const learnerKept = { id: "learner-kept", role: "user", content: "Kept learner", timestamp: 4 };
		assert.deepEqual(await host.call("agent.steer", { runId: "clear-1", message: autoCleared }), { ok: true });
		assert.deepEqual(await host.call("agent.steer", { runId: "clear-1", message: learnerCleared }), { ok: true });
		// TS jobs.ts:663/:395 — clear drops the whole steering queue.
		assert.deepEqual(await host.call("agent.clearSteeringQueue", { runId: "clear-1" }), { ok: true });
		// The learner re-steer leg (jobs.ts:397,666) happens after the clear.
		assert.deepEqual(await host.call("agent.steer", { runId: "clear-1", message: learnerKept }), { ok: true });
		releaseTool({ content: [{ type: "text", text: "ok" }], details: null, isError: false });
		const r = await run;
		const transcriptIds = r.messages.map((m) => m.id);
		assert.ok(!transcriptIds.includes("auto-cleared"), "cleared automatic steer never injected");
		assert.ok(!transcriptIds.includes("learner-cleared"), "cleared learner copy never injected (only the re-steer rides)");
		assert.ok(transcriptIds.includes("learner-kept"), "post-clear re-steer injected");
		// The second model request saw the kept steer and not the cleared ones.
		const second = llmRequests.at(-1).map((m) => m.content);
		assert.ok(JSON.stringify(second).includes("Kept learner"));
		assert.ok(!JSON.stringify(second).includes("Automatic result"));
		assert.ok(!JSON.stringify(second).includes("Cleared learner"));
		// Unknown / settled runs report ok:false (agent.steer parity).
		assert.deepEqual(await host.call("agent.clearSteeringQueue", { runId: "clear-1" }), { ok: false });
		assert.deepEqual(await host.call("agent.clearSteeringQueue", { runId: "no-such-run" }), { ok: false });
	} finally {
		host.close();
	}
});

test("subscription.change fires when a native run first accepts a changed snapshot, not on an unchanged re-read, never for BYOK", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s3a-change-"));
	try {
		const credFile = path.join(dir, "xai-credentials.json");
		fs.writeFileSync(credFile, JSON.stringify({
			version: 1,
			allowBackgroundUse: true,
			connectionId: UUID,
			credential: { type: "oauth", access: "fixture-access", refresh: "fixture-refresh", expires: Date.now() + 3600_000 },
		}), { mode: 0o600 });
		const host = startHost({
			"hook.convertToLlm": ({ messages }) => ({
				messages: messages.map((m) =>
					m.role === "custom"
						? { role: "user", content: m.content, timestamp: m.timestamp }
						: (({ id, ...rest }) => rest)(m)),
			}),
			"hook.commitStaged": () => ({}),
			"hook.restoreAutomatic": () => ({}),
		}, {
			LH_XAI_CREDENTIALS_FILE: credFile,
			NODE_OPTIONS: `--import=${NATIVE_STUB_PRELOAD}`,
		});
		const runParams = (runId) => ({
			runId,
			model: { provider: "xai-subscription", id: "grok-4.3" },
			systemPrompt: "s",
			tools: [],
			messages: [],
			prompt: [{ role: "user", content: "hi", timestamp: 1 }],
		});
		await host.call("agent.run", runParams("change-1"));
		assert.ok(changes(host).length >= 1, "first snapshot acceptance notifies the host");
		assert.deepEqual(changes(host)[0].params, {}, "TS listener takes no payload (subscription-connections.ts:20)");
		const afterFirst = changes(host).length;
		await host.call("agent.run", runParams("change-2"));
		assert.equal(changes(host).length, afterFirst, "unchanged snapshot (same revision) does not re-notify — TS changed flag");
		host.close();

		const byok = startHost({
			"hook.convertToLlm": ({ messages }) => ({ messages: messages.map(({ id, ...m }) => m) }),
		});
		await byok.call("agent.run", {
			runId: "byok-change",
			model: { provider: "faux", id: "faux", faux: { steps: [{ content: [{ type: "text", text: "hi" }] }] } },
			systemPrompt: "s",
			tools: [],
			messages: [],
			prompt: [{ role: "user", content: "hi", timestamp: 1 }],
		});
		assert.equal(changes(byok).length, 0, "BYOK runs never touch the bridges");
		byok.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

test("forwarder: chatgpt state packets and native changed snapshots notify synchronously; stale packets do not", () => {
	let calls = 0;
	const chatGPT = new ChatGPTBridge({ owner: null });
	const native = new NativeSubscriptionBridge({ owner: null });
	const stop = wireSubscriptionChanges([chatGPT, native], () => { calls++; });

	const status = {
		available: true, pending: false, allowBackgroundUse: true, activeId: "acct",
		accounts: [{ id: "acct", email: "a@example.invalid", registration: "reg-1", connected: true, planEnabled: true }],
		error: null,
	};
	chatGPT.applyStatePacket({ kind: "state", stamp: { epoch: 1, authorityRevision: 1, revision: 1 }, status });
	assert.equal(calls, 1, "chatgpt state packet notifies (chatgpt-bridge.ts:40)");
	chatGPT.applyStatePacket({ kind: "state", stamp: { epoch: 1, authorityRevision: 1, revision: 0 }, status });
	assert.equal(calls, 1, "stale-revision packet is dropped by the bridge (:34)");

	const entry = {
		providerId: "xai", available: true, connected: true, pending: false,
		allowBackgroundUse: true, connectionId: "conn-1", epoch: 1, authorityRevision: 1, revision: 1,
	};
	native.acceptSnapshot({ statuses: [entry], models: { xai: [] } });
	assert.equal(calls, 2, "first native acceptance notifies");
	native.acceptSnapshot({ statuses: [entry], models: { xai: [] } });
	assert.equal(calls, 2, "unchanged native snapshot stays silent (subscription-bridge.ts:45-47)");
	native.acceptSnapshot({ statuses: [{ ...entry, revision: 2, allowBackgroundUse: false }], models: { xai: [] } });
	assert.equal(calls, 3, "consent change at a new revision notifies");

	stop();
	chatGPT.applyStatePacket({ kind: "state", stamp: { epoch: 1, authorityRevision: 1, revision: 2 }, status });
	assert.equal(calls, 3, "unsubscribe stops forwarding");
});
