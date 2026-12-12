// Main-branch protocol pins for the native leg (S2b): catalog-miss
// surface for the two native logical ids and one full
// main.mjs → file owner → bridge → cycle → stream → pi provider
// dispatch with the fetch stub (no network, temp credential file
// only). Harness mirrors subscription-protocol.test.mjs.
import { test, after } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const MAIN = fileURLToPath(new URL("../src/main.mjs", import.meta.url));
const STUB_PRELOAD = fileURLToPath(new URL("./fixtures/native-fetch-stub.mjs", import.meta.url));
const UUID = "123e4567-e89b-42d3-a456-426614174000";

// Every spawned host must die with the file: a test that fails before
// its `host.close()` otherwise leaves the child holding the pipes and
// the runner hangs on a pending promise instead of reporting.
const liveHosts = new Set();
after(() => { for (const host of liveHosts) host.close(); });

function startHost(handlers, env = {}) {
	const child = spawn(process.execPath, [MAIN], { stdio: ["pipe", "pipe", "inherit"], env: { ...process.env, ...env } });
	const rl = createInterface({ input: child.stdout });
	let nextId = 1;
	const waiters = new Map();
	const events = [];
	const callbacks = [];
	rl.on("line", async (line) => {
		const msg = JSON.parse(line);
		if (msg.method && msg.id !== undefined) {
			callbacks.push(msg.method);
			const result = await handlers[msg.method](msg.params);
			child.stdin.write(JSON.stringify({ id: msg.id, result }) + "\n");
		} else if (msg.method) {
			// Only agent.event frames carry {runId, event}; other
			// notifications (S3a `subscription.change`, empty params)
			// must not pollute the event assertions below.
			if (msg.method === "agent.event") events.push(msg.params);
		} else {
			const w = waiters.get(msg.id);
			waiters.delete(msg.id);
			msg.error ? w.reject(new Error(msg.error.message)) : w.resolve(msg.result);
		}
	});
	const host = {
		events,
		callbacks,
		call(method, params) {
			const id = nextId++;
			return new Promise((resolve, reject) => {
				waiters.set(id, { resolve, reject });
				child.stdin.write(JSON.stringify({ id, method, params }) + "\n");
			});
		},
		close: () => { liveHosts.delete(host); child.kill(); },
	};
	liveHosts.add(host);
	return host;
}

const passthrough = {
	"hook.convertToLlm": ({ messages }) => ({ messages: messages.map(({ id, ...m }) => m) }),
	"hook.commitStaged": () => ({}),
	"hook.restoreAutomatic": () => ({}),
};
const modelPassthrough = {
	...passthrough,
	"hook.convertToLlm": ({ messages }) => ({
		messages: messages.map((m) =>
			m.role === "custom"
				? { role: "user", content: m.content, timestamp: m.timestamp }
				: (({ id, ...rest }) => rest)(m)),
	}),
};

const hasAnnotation = (value) => {
	if (!value || typeof value !== "object") return false;
	if ("lhUsageAdmitted" in value) return true;
	return Object.values(value).some(hasAnnotation);
};

function xaiCredentialFile(dir, { allowBackgroundUse } = {}) {
	const file = path.join(dir, "xai-credentials.json");
	fs.writeFileSync(file, JSON.stringify({
		version: 1,
		allowBackgroundUse: allowBackgroundUse ?? true,
		connectionId: UUID,
		credential: { type: "oauth", access: "fixture-access", refresh: "fixture-refresh", expires: Date.now() + 3600_000 },
	}), { mode: 0o600 });
	return file;
}

test("native run without credentials fails with the catalog error (pre-S2b surface)", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2b-proto-"));
	try {
		const host = startHost(passthrough, {
			LH_XAI_CREDENTIALS_FILE: path.join(dir, "xai-credentials.json"),
			LH_GITHUB_COPILOT_CREDENTIALS_FILE: path.join(dir, "github-copilot-credentials.json"),
		});
		for (const [provider, id] of [["xai-subscription", "grok-4.3"], ["github-copilot-subscription", "whatever"]]) {
			await assert.rejects(
				() => host.call("agent.run", {
					runId: `miss-${provider}`,
					model: { provider, id },
					systemPrompt: "s",
					tools: [],
					messages: [],
					prompt: [{ role: "user", content: "hi", timestamp: 1 }],
				}),
				new RegExp(`${provider} catalog has no model ${id}`),
			);
		}
		assert.ok(!host.callbacks.includes("hook.commitStaged"), "catalog miss never creates a cycle/commit");
		assert.equal(fs.existsSync(path.join(dir, "xai-credentials.json")), false, "read-only owner creates no credential file");
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

test("connected native owner but unknown model id still catalog-misses identically", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2b-proto-"));
	try {
		const credFile = xaiCredentialFile(dir);
		const host = startHost(passthrough, { LH_XAI_CREDENTIALS_FILE: credFile });
		await assert.rejects(
			() => host.call("agent.run", {
				runId: "miss-unknown",
				model: { provider: "xai-subscription", id: "no-such-model" },
				systemPrompt: "s",
				tools: [],
				messages: [],
				prompt: [{ role: "user", content: "hi", timestamp: 1 }],
			}),
			/xai-subscription catalog has no model no-such-model/,
		);
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

const autoMsg = { id: "auto", role: "custom", customType: "subagent-steer", content: "Automatic result", details: { jobId: "j1" }, display: true, timestamp: 2 };
const learnerMsg = { id: "learner-late", role: "user", content: "New learner", timestamp: 3 };

test("native end-to-end: staged commit precedes dispatch; DD-2 stamp on wire only, logical provider retained", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2b-e2e-"));
	try {
		const credFile = xaiCredentialFile(dir);
		const commits = [];
		const host = startHost({
			...modelPassthrough,
			"hook.commitStaged": (p) => { commits.push(p); return {}; },
		}, {
			LH_XAI_CREDENTIALS_FILE: credFile,
			NODE_OPTIONS: `--import=${STUB_PRELOAD}`,
		});
		const r = await host.call("agent.run", {
			runId: "xai-e2e-1",
			model: { provider: "xai-subscription", id: "grok-4.3" },
			systemPrompt: "You are a tutor.",
			tools: [],
			messages: [],
			prompt: [autoMsg, learnerMsg],
		});
		assert.equal(commits.length, 1, "commitStaged fired exactly once (before dispatch)");
		assert.ok(commits[0].messages.some((m) => m.id === "auto"), "committed prefix includes staged automatic");
		assert.ok(JSON.stringify(host.events).includes('"id":"auto"'), "staged events visible after commit");
		const stamped = host.events.filter((p) => p.event.type === "message_end" && p.event.message?.role === "assistant");
		assert.equal(stamped.length, 1);
		assert.equal(stamped[0].event.message.lhUsageAdmitted, true, "committed assistant usage stamped admitted");
		assert.equal(stamped[0].event.message.provider, "xai-subscription", "logical provider on the wire");
		assert.ok(!r.messages.some(hasAnnotation), "returned transcript carries no annotation (persisted shape clean)");
		assert.equal(r.messages.at(-1).content[0].text, "Recovered answer");
		assert.equal(host.events.filter((e) => e.event.type === "agent_end").length, 1, "exactly one agent_end (synthesized at settle)");
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});
