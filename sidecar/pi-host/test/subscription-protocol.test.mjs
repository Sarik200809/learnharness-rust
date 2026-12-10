// Protocol-level S2a pins: BYOK wire behavior unchanged (no cycle
// callbacks, no DD-2 annotation anywhere) and the chatgpt catalog-miss
// surface when no credentials exist. Drives pi-host the way the Rust
// host does (protocol.test.mjs pattern); faux provider only, no
// network, temp credential paths.
import { test } from "node:test";
import assert from "node:assert/strict";
import { spawn } from "node:child_process";
import { createInterface } from "node:readline";
import { fileURLToPath } from "node:url";
import fs from "node:fs";
import os from "node:os";
import path from "node:path";

const MAIN = fileURLToPath(new URL("../src/main.mjs", import.meta.url));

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
			events.push(msg.params);
		} else {
			const w = waiters.get(msg.id);
			waiters.delete(msg.id);
			msg.error ? w.reject(new Error(msg.error.message)) : w.resolve(msg.result);
		}
	});
	return {
		events,
		callbacks,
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

const passthrough = {
	"hook.convertToLlm": ({ messages }) => ({ messages: messages.map(({ id, ...m }) => m) }),
	"hook.commitStaged": () => ({}),
	"hook.restoreAutomatic": () => ({}),
};

const hasAnnotation = (value) => {
	if (!value || typeof value !== "object") return false;
	if ("lhUsageAdmitted" in value) return true;
	return Object.values(value).some(hasAnnotation);
};

test("BYOK faux run: no cycle callbacks, no DD-2 annotation on wire or result", async () => {
	const host = startHost(passthrough);
	const r = await host.call("agent.run", {
		runId: "byok-1",
		model: { provider: "faux", id: "faux", faux: { steps: [{ content: [{ type: "text", text: "Hello" }] }] } },
		systemPrompt: "s",
		tools: [],
		messages: [],
		prompt: [{ role: "user", content: "hi", timestamp: 1 }],
		// Prior behavior: absent background flag ≡ foreground, identical bytes.
	});
	assert.equal(r.messages.at(-1).content[0].text, "Hello");
	assert.ok(!host.callbacks.includes("hook.commitStaged"), "BYOK never invokes commitStaged");
	assert.ok(!host.callbacks.includes("hook.restoreAutomatic"), "BYOK never invokes restoreAutomatic");
	assert.ok(!host.events.some((p) => hasAnnotation(p.event)), "no annotation on any BYOK event");
	assert.ok(!r.messages.some(hasAnnotation), "no annotation in returned transcript");
	assert.ok(host.events.some((e) => e.event.type === "agent_end"), "agent_end still delivered exactly once by Pi");
	assert.equal(host.events.filter((e) => e.event.type === "agent_end").length, 1);
	host.close();
});

test("BYOK run with background:true still creates no cycle (non-subscription provider)", async () => {
	const host = startHost(passthrough);
	const r = await host.call("agent.run", {
		runId: "byok-2",
		background: true,
		model: { provider: "faux", id: "faux", faux: { steps: [{ content: [{ type: "text", text: "bg" }] }] } },
		systemPrompt: "s",
		tools: [],
		messages: [],
		prompt: [{ role: "user", content: "hi", timestamp: 1 }],
	});
	assert.equal(r.messages.at(-1).content[0].text, "bg");
	assert.ok(!host.callbacks.includes("hook.commitStaged"));
	assert.ok(!host.events.some((p) => hasAnnotation(p.event)));
	host.close();
});

const STUB_PRELOAD = fileURLToPath(new URL("./fixtures/fetch-stub.mjs", import.meta.url));
const SCOPES = ["openid", "profile", "email", "offline_access", "resource.invoke", "chatgpt.tokens.use.direct"];

function credentialFixture(dir, { allowBackgroundUse } = {}) {
	const file = path.join(dir, "chatgpt-credentials.json");
	fs.writeFileSync(file, JSON.stringify({
		version: 1,
		hostId: "urn:uuid:00000000-0000-4000-8000-000000000001",
		...(allowBackgroundUse === undefined ? {} : { allowBackgroundUse }),
		activeId: "acct-1",
		registrations: [{
			id: "acct-1", clientId: "client-1", issuer: "https://auth.openai.com", subject: "sub-1",
			email: "learner@example.invalid",
			tokens: { idToken: "id-token", accessToken: "oauth-access-1", refreshToken: "refresh-1", scopes: SCOPES, expiresAt: Date.now() + 3600_000 },
		}],
	}));
	return file;
}

// Host convertToLlm like protocol.test.mjs sidePassthrough: markers
// flatten to user text for the model; ids strip.
const modelPassthrough = {
	...passthrough,
	"hook.convertToLlm": ({ messages }) => ({
		messages: messages.map((m) =>
			m.role === "custom"
				? { role: "user", content: m.content, timestamp: m.timestamp }
				: (({ id, ...rest }) => rest)(m)),
	}),
};

const autoMsg = { id: "auto", role: "custom", customType: "subagent-steer", content: "Automatic result", details: { jobId: "j1" }, display: true, timestamp: 2 };
const learnerMsg = { id: "learner-late", role: "user", content: "New learner", timestamp: 3 };

test("chatgpt end-to-end: staged commit precedes dispatch; DD-2 stamp on wire only, never in transcript", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2a-e2e-"));
	try {
		const credFile = credentialFixture(dir);
		const commits = [];
		const host = startHost({
			...modelPassthrough,
			"hook.commitStaged": (p) => { commits.push(p); return {}; },
		}, {
			LH_CHATGPT_CREDENTIALS_FILE: credFile,
			NODE_OPTIONS: `--import=${STUB_PRELOAD}`,
		});
		const r = await host.call("agent.run", {
			runId: "gpt-e2e-1",
			model: { provider: "chatgpt", id: "gpt-5" },
			systemPrompt: "You are a tutor.",
			tools: [],
			messages: [],
			prompt: [autoMsg, learnerMsg],
		});
		assert.equal(commits.length, 1, "commitStaged fired exactly once (before dispatch)");
		assert.ok(commits[0].messages.some((m) => m.id === "auto"), "committed prefix includes staged automatic");
		const wire = JSON.stringify(host.events);
		assert.ok(wire.includes('"id":"auto"'), "staged events visible after commit");
		const stamped = host.events.filter((p) => p.event.type === "message_end" && p.event.message?.role === "assistant");
		assert.equal(stamped.length, 1);
		assert.equal(stamped[0].event.message.lhUsageAdmitted, true, "committed assistant usage stamped admitted");
		assert.equal(stamped[0].event.message.provider, "chatgpt");
		assert.ok(!r.messages.some(hasAnnotation), "returned transcript carries no annotation (persisted shape clean)");
		assert.equal(r.messages.at(-1).content[0].text, "Recovered answer");
		assert.equal(host.events.filter((e) => e.event.type === "agent_end").length, 1, "exactly one agent_end (synthesized at settle)");
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

test("chatgpt end-to-end: consent-off background denial resumes foreground inside the same run", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2a-e2e-"));
	try {
		const credFile = credentialFixture(dir, { allowBackgroundUse: false });
		const commits = [];
		const host = startHost({
			...modelPassthrough,
			"hook.commitStaged": (p) => { commits.push(p); return {}; },
		}, {
			LH_CHATGPT_CREDENTIALS_FILE: credFile,
			NODE_OPTIONS: `--import=${STUB_PRELOAD}`,
		});
		const r = await host.call("agent.run", {
			runId: "gpt-e2e-2",
			model: { provider: "chatgpt", id: "gpt-5" },
			systemPrompt: "You are a tutor.",
			tools: [],
			messages: [],
			prompt: [autoMsg, learnerMsg],
		});
		// Oracle: tests/chatgpt-request-cycle.test.ts:126-134 — denial at
		// lease, same-agent foreground recovery, staged never replayed.
		assert.equal(commits.length, 0, "denied before dispatch: staged never committed/resurrected");
		assert.ok(!JSON.stringify(host.events).includes('"id":"auto"'), "automatic marker never visible on the wire");
		assert.equal(r.messages.at(-1).content[0].text, "Recovered answer", "foreground retry succeeded in-run");
		assert.equal(r.messages.filter((m) => m.id === "learner-late").length, 1);
		assert.equal(host.events.filter((e) => e.event.type === "agent_end").length, 1);
		const stamped = host.events.filter((p) => p.event.type === "message_end" && p.event.message?.role === "assistant");
		assert.ok(stamped.every((p) => p.event.message.lhUsageAdmitted === true), "only the admitted foreground reply is stamped");
		assert.ok(!r.messages.some(hasAnnotation));
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});

test("chatgpt run without credentials files fails with the catalog error (pre-S2a surface)", async () => {
	const dir = fs.mkdtempSync(path.join(os.tmpdir(), "lh-s2a-proto-"));
	try {
		const host = startHost(passthrough, {
			LH_AUTH_FILE: path.join(dir, "auth.json"),
			LH_CHATGPT_CREDENTIALS_FILE: path.join(dir, "chatgpt-credentials.json"),
		});
		await assert.rejects(
			() => host.call("agent.run", {
				runId: "gpt-1",
				model: { provider: "chatgpt", id: "gpt-5" },
				systemPrompt: "s",
				tools: [],
				messages: [],
				prompt: [{ role: "user", content: "hi", timestamp: 1 }],
			}),
			/chatgpt catalog has no model gpt-5/,
		);
		assert.ok(!fs.existsSync(path.join(dir, "chatgpt-credentials.json")), "read-only owner creates no credential file");
		host.close();
	} finally {
		fs.rmSync(dir, { recursive: true, force: true });
	}
});
