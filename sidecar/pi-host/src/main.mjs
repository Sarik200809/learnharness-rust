// pi-host: runs Pi (pi-agent-core + pi-ai) for the LearnHarness Rust app.
//
// Transport: newline-delimited JSON on stdin/stdout, both directions.
//   request      {"id": 7, "method": "agent.run", "params": {...}}
//   response     {"id": 7, "result": ...}   or   {"id": 7, "error": {"message": "..."}}
//   notification {"method": "agent.event", "params": {...}}
// stderr is free-form diagnostics only.
//
// RULE: no LearnHarness logic lives here. Tools, hook policy (finishTurn,
// convertToLlm), persistence and ids all belong to Rust. This file only
// hosts Pi and forwards callbacks. Protocol types: crates/lh-pi-protocol.
// One deliberate exception: src/heal.mjs — Pi's prepareArguments seam is
// synchronous, so the argument heal cannot await a host round-trip there
// (see heal.mjs for the evidence).

import { createInterface } from "node:readline";
import { Agent } from "@earendil-works/pi-agent-core";
import {
	createModels,
	createProvider,
	createFauxCore,
	fauxAssistantMessage,
	getSupportedThinkingLevels,
	clampThinkingLevel,
	PI_AI_VERSION,
} from "@earendil-works/pi-ai";
import { openAICompletionsApi } from "@earendil-works/pi-ai/api/openai-completions.lazy";
import { builtinProviders } from "@earendil-works/pi-ai/providers/all";
import { healEncodedArguments } from "./heal.mjs";
import { WorkerAdmissionPool, wrapStreamFn } from "./admission.mjs";

const PROTOCOL_VERSION = 1;

// ─── transport ────────────────────────────────────────────────────────────
const out = (obj) => process.stdout.write(JSON.stringify(obj) + "\n");
const log = (...args) => process.stderr.write(`[pi-host] ${args.join(" ")}\n`);

let nextId = 1;
const pending = new Map(); // id -> {resolve, reject}

/** Call the Rust host and await its response. */
function callHost(method, params) {
	const id = nextId++;
	return new Promise((resolve, reject) => {
		pending.set(id, { resolve, reject });
		out({ id, method, params });
	});
}
const notify = (method, params) => out({ method, params });

// ─── models ───────────────────────────────────────────────────────────────
let models;
function piModels() {
	if (!models) {
		models = createModels({ identity: { userAgent: { custom: "learnharness-rs/0.1" } } });
		for (const provider of builtinProviders()) models.setProvider(provider);
	}
	return models;
}

// ─── custom OpenAI-compatible provider ────────────────────────────────────
// The host resolves the custom endpoint's readiness (settings + credential
// binding, TS server/custom-provider.ts sync) and sends the resulting spec;
// this side only installs it into pi-ai's collection. The key VALUE never
// crosses the wire: the auth resolver reads the sidecar's own environment
// (kept in sync by the host's env.set), mirroring TS's captured-key closure
// at request time. Keyless specs always resolve the placeholder — a stray
// env key is never consulted for them (TS customAuthState early return).

const CUSTOM_PROVIDER_ID = "custom";
const CUSTOM_PROVIDER_LABEL = "Custom endpoint";
const KEYLESS_PLACEHOLDER = "not-needed";
// TS CUSTOM_MODEL_DEFAULT_CONTEXT_WINDOW / _MAX_TOKENS (core/settings.ts:233-234).
const CUSTOM_DEFAULT_CONTEXT_WINDOW = 8192;
const CUSTOM_DEFAULT_MAX_TOKENS = 4096;

let customFingerprint = null;

/** Map one wire model to a pi-ai entry (TS toPiModel, custom-provider.ts:65-88):
 *  pin wins, then the model's own metadata, then the compiled defaults. */
function toPiCustomModel(model, baseUrl, overrides) {
	const pin = overrides?.[model.id];
	return {
		id: model.id,
		name: model.id,
		api: "openai-completions",
		provider: CUSTOM_PROVIDER_ID,
		baseUrl,
		reasoning: pin?.reasoning ?? Boolean(model.reasoning),
		input: model.image ? ["text", "image"] : ["text"],
		cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0 },
		contextWindow: pin?.context ?? model.context ?? CUSTOM_DEFAULT_CONTEXT_WINDOW,
		maxTokens: pin?.maxTokens ?? model.maxTokens ?? CUSTOM_DEFAULT_MAX_TOKENS,
		type: "chat",
	};
}

/** Sync the `custom` provider to `spec` (null → absent). Usable = a base URL
 *  and at least one model (host-side readiness already applied the TS rules).
 *  Fingerprinted like TS (custom-provider.ts:47-48): an unchanged spec is
 *  not rebuilt. Never throws into the caller for the delete path. */
function ensureCustomProvider(spec) {
	const usable =
		!!spec &&
		typeof spec.baseUrl === "string" &&
		spec.baseUrl.length > 0 &&
		Array.isArray(spec.models) &&
		spec.models.length > 0;
	const m = piModels();
	if (!usable) {
		if (customFingerprint !== null || m.getProvider?.(CUSTOM_PROVIDER_ID)) {
			m.deleteProvider(CUSTOM_PROVIDER_ID);
		}
		customFingerprint = null;
		return;
	}
	const fingerprint = JSON.stringify(spec);
	if (fingerprint === customFingerprint) return;
	const apiKeyEnv = spec.apiKeyEnv || "CUSTOM_OPENAI_API_KEY";
	const keyless = !!spec.keyless;
	m.setProvider(
		createProvider({
			id: CUSTOM_PROVIDER_ID,
			name: CUSTOM_PROVIDER_LABEL,
			baseUrl: spec.baseUrl,
			auth: {
				apiKey: {
					name: `${CUSTOM_PROVIDER_LABEL} API key`,
					resolve: async () => {
						if (keyless) return { auth: { apiKey: KEYLESS_PLACEHOLDER }, source: "keyless" };
						const key = process.env[apiKeyEnv];
						return {
							auth: { apiKey: key || KEYLESS_PLACEHOLDER },
							source: key ? apiKeyEnv : "keyless",
						};
					},
				},
			},
			models: spec.models.map((model) => toPiCustomModel(model, spec.baseUrl, spec.overrides ?? {})),
			api: openAICompletionsApi(),
		}),
	);
	customFingerprint = fingerprint;
}

/** A scripted fake provider for tests. Steps are plain JSON content blocks. */
function fauxEngine(spec) {
	const faux = createFauxCore({ tokenSize: { min: 64, max: 64 } });
	const steps = (spec.steps ?? []).map((step) =>
		fauxAssistantMessage(step.content ?? [], {
			stopReason: step.stopReason,
			errorMessage: step.errorMessage,
		}),
	);
	faux.setResponses(steps);
	return { model: faux.getModel(), streamFn: faux.streamSimple, level: "off" };
}

function resolveEngine(spec) {
	if (spec.provider === "faux") return fauxEngine(spec.faux ?? {});
	const m = piModels();
	const registered = m.getModel(spec.provider, spec.id);
	if (!registered) throw new Error(`${spec.provider} catalog has no model ${spec.id}`);
	// TS piEngineForSpec (agent/models.ts:223-226): custom endpoint owners
	// authorize image attempts independently of discovery metadata — the
	// registered catalog entry keeps its own `input` for models.list.
	const model = spec.provider === CUSTOM_PROVIDER_ID ? { ...registered, input: ["text", "image"] } : registered;
	const supported = getSupportedThinkingLevels(model);
	const level = spec.thinkingLevel
		? clampThinkingLevel(model, spec.thinkingLevel)
		: (["medium", "low", "high", "minimal", "xhigh", "max"].find((l) => supported.includes(l)) ?? supported[0] ?? "off");
	return {
		model,
		level,
		streamFn: (requestModel, context, options) =>
			m.streamSimple(requestModel, context, { ...options, reasoning: level === "off" ? undefined : level }),
	};
}

// ─── agent runs ───────────────────────────────────────────────────────────
// One process-wide worker-admission pool (spec 03 §4.2, D2a; TS
// worker-request-admission.ts). Only runs the host marks as worker runs
// (workerConcurrency set, or bypassWorkerAdmission explicitly false) are
// wrapped; bypass/absent runs keep the bare engine streamFn unchanged.
const workerPool = new WorkerAdmissionPool();
const runs = new Map(); // runId -> { agent, controller }

/** message_update carries the full partial message; drop the duplicate delta event. */
function slimEvent(event) {
	if (event.type === "message_update") {
		return { type: "message_update", message: event.message, delta: event.assistantMessageEvent?.type };
	}
	return event;
}

async function agentRun(p) {
	// Re-limit the shared pool for this run; an invalid limit throws and
	// surfaces as the run error (TS configureWorkerRequestAdmission).
	if (p.workerConcurrency != null) workerPool.setLimit(p.workerConcurrency);
	// Sync the custom provider BEFORE resolving the engine (TS piModels()
	// sync inside piEngineForSpec): the spec rides the model pin, and a
	// top-level customProvider is accepted for symmetry with models.list.
	if (p.model?.customProvider !== undefined) ensureCustomProvider(p.model.customProvider);
	else if (p.customProvider !== undefined) ensureCustomProvider(p.customProvider);
	const runAbort = new AbortController();
	const engine = resolveEngine(p.model);
	const admitted =
		!p.bypassWorkerAdmission &&
		(p.workerConcurrency != null || p.bypassWorkerAdmission === false);
	const streamFn = admitted ? wrapStreamFn(workerPool, engine.streamFn, runAbort.signal) : engine.streamFn;
	const tools = (p.tools ?? []).map((t) => ({
		name: t.name,
		label: t.label ?? t.name,
		description: t.description,
		parameters: t.parameters,
		executionMode: t.executionMode,
		// Synchronous by necessity: Pi calls prepareArguments without await
		// (see heal.mjs). Heals string-encoded argument values against this
		// tool's own schema before Pi validates them.
		...(p.hooks?.prepareArguments
			? { prepareArguments: (args) => healEncodedArguments(args, t.parameters) }
			: {}),
		execute: async (toolCallId, args, signal) => {
			const result = await callHost("tool.execute", { runId: p.runId, toolCallId, toolName: t.name, args });
			return {
				content: result.content ?? [],
				details: result.details,
				isError: result.isError ?? false,
				terminate: result.terminate,
			};
		},
	}));

	const agent = new Agent({
		initialState: {
			systemPrompt: p.systemPrompt,
			model: engine.model,
			thinkingLevel: engine.level ?? "off",
			tools,
			messages: p.messages ?? [],
		},
		streamFn,
		sessionId: p.sessionId,
		steeringMode: "all",
		toolExecution: p.toolExecution ?? "parallel",
		convertToLlm: async (messages) => {
			const r = await callHost("hook.convertToLlm", { runId: p.runId, messages });
			return r.messages;
		},
		finishTurn: p.hooks?.finishTurn
			? async (turn) => {
					const r = await callHost("hook.finishTurn", {
						runId: p.runId,
						message: turn.message,
						toolResults: turn.toolResults,
					});
					return r?.action ? { action: r.action } : undefined;
				}
			: undefined,
		// Side-chat delivery (faithful Q1=a): Pi's prepareNextTurnWithContext
		// seam fires after a completed turn, before the next request; the
		// AgentLoopTurnUpdate return shape is {messages} (append-only) or
		// undefined — see @earendil-works/pi-agent-core types.d.ts
		// AgentLoopTurnUpdate. Mirrors TS teacher-agent.ts:403-407.
		prepareNextTurnWithContext: p.hooks?.contextUpdates
			? async (turn) => {
					const r = await callHost("hook.contextUpdates", {
						runId: p.runId,
						messages: turn.context.messages,
					});
					return r?.messages?.length ? { messages: r.messages } : undefined;
				}
			: undefined,
		// Final request validation (TS validateContext via prepareRequest,
		// teacher-agent.ts:410-429): runs before EVERY request incl. the
		// first, after prepared/queued messages joined. A host {error}
		// throws here; Pi's runWithLifecycle synthesizes the zero-usage
		// error assistant (handleRunFailure) — verified empirically.
		prepareRequest: p.hooks?.validateContext
			? async (request) => {
					const r = await callHost("hook.validateContext", {
						runId: p.runId,
						messages: request.context.messages,
					});
					if (r?.error) throw new Error(r.error);
					return undefined;
				}
			: undefined,
	});
	runs.set(p.runId, { agent, controller: runAbort });

	agent.subscribe((event) => {
		notify("agent.event", { runId: p.runId, event: slimEvent(event) });
	});

	try {
		if (p.prompt && p.prompt.length) await agent.prompt(p.prompt);
		else await agent.continue();
		await agent.waitForIdle();
		const messages = agent.state.messages.filter((m) => m.role !== "system");
		return { messages, errorMessage: agent.state.errorMessage ?? null };
	} finally {
		runs.delete(p.runId);
		// Retire the run scope (TS createWorkerRequestScope close, pi-run.ts):
		// cancels any still-queued acquire for this run.
		runAbort.abort();
	}
}

// ─── methods ──────────────────────────────────────────────────────────────
const methods = {
	async hello() {
		return { protocolVersion: PROTOCOL_VERSION, piAiVersion: PI_AI_VERSION, node: process.version };
	},
	async "env.set"({ vars }) {
		for (const [k, v] of Object.entries(vars ?? {})) {
			if (v === null || v === undefined) delete process.env[k];
			else process.env[k] = v;
		}
		return { ok: true };
	},
	async "models.list"(params = {}) {
		// Explicit sync (host marks it): install the ready spec or delete the
		// provider — TS syncs on every piModels() access (models.ts:123).
		if (params.customProviderSynced) ensureCustomProvider(params.customProvider ?? null);
		const { provider } = params;
		const m = piModels();
		const list = m.getModels(provider);
		const auth = new Map();
		for (const pid of new Set(list.map((x) => x.provider))) {
			try {
				auth.set(pid, !!(await m.checkAuth(pid)));
			} catch {
				auth.set(pid, false);
			}
		}
		return list.map((model) => ({
			provider: model.provider,
			id: model.id,
			name: model.name,
			api: model.api,
			reasoning: !!model.reasoning,
			input: model.input,
			contextWindow: model.contextWindow,
			maxTokens: model.maxTokens,
			thinkingLevels: getSupportedThinkingLevels(model),
			keyPresent: auth.get(model.provider) ?? false,
			cost: model.cost,
			inputLimits: model.inputLimits,
		}));
	},
	async "agent.run"(params) {
		return agentRun(params);
	},
	async "agent.abort"({ runId }) {
		const entry = runs.get(runId);
		// Cancel queued worker acquires first (the per-run signal the
		// admitted streamFn composes), then abort the Agent itself.
		entry?.controller.abort();
		entry?.agent.abort();
		return { ok: !!entry };
	},
	async "agent.steer"({ runId, message }) {
		const agent = runs.get(runId)?.agent;
		if (!agent) return { ok: false };
		agent.steer(message);
		return { ok: true };
	},
};

// ─── dispatch ─────────────────────────────────────────────────────────────
const rl = createInterface({ input: process.stdin, crlfDelay: Infinity });
rl.on("line", (line) => {
	if (!line.trim()) return;
	let msg;
	try {
		msg = JSON.parse(line);
	} catch {
		log("bad json line");
		return;
	}
	if (msg.method) {
		const fn = methods[msg.method];
		if (!fn) {
			if (msg.id !== undefined) out({ id: msg.id, error: { message: `unknown method ${msg.method}` } });
			return;
		}
		Promise.resolve()
			.then(() => fn(msg.params ?? {}))
			.then(
				(result) => msg.id !== undefined && out({ id: msg.id, result: result ?? null }),
				(err) => msg.id !== undefined && out({ id: msg.id, error: { message: String(err?.message ?? err) } }),
			);
	} else if (msg.id !== undefined) {
		const waiter = pending.get(msg.id);
		if (!waiter) return;
		pending.delete(msg.id);
		if (msg.error) waiter.reject(new Error(msg.error.message));
		else waiter.resolve(msg.result);
	}
});
rl.on("close", () => process.exit(0));
process.stdout.on("error", () => process.exit(0));
log(`ready protocol=${PROTOCOL_VERSION}`);
