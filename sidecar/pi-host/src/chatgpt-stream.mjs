// ChatGPT subscription stream: scope capture → lease → gated fetch.
// parity: learnharness/src/agent/chatgpt-stream.ts:85-157 (stream),
// :13-24 (error mapping), :27-40 (payload restriction), :44-72
// (image budget), :75-81 (history translation). Engine choice:
// models.ts:273 (`provider === "chatgpt"` → chatGPTStream). Design:
// spike §1.2 steps 2-4, §4 S2a. No API-key fallback exists anywhere:
// dispatch rides a synthetic `openai` transport carrying only the
// leased token, `maxRetries: 0`, second fetch after commit throws.
//
// Seam differences from TS (spike §1.4): `lifecycle.beforeDispatch`
// is awaited in the fetch wrapper (the cycle's commitStaged host
// round-trip) before the delegate fetch runs — nothing reaches the
// provider until the await resolves. `capturePreparedBackgroundPayload`
// (TS background-capture.ts:151-153, an opt-in AsyncLocal diagnostic)
// is an injected no-op seam here: the sidecar has no capture facility
// in S2a; wiring it is a diagnostics follow-up, not dispatch law.

import { streamSimple } from "@earendil-works/pi-ai/api/openai-responses";
import { transformMessages } from "@earendil-works/pi-ai/api/transform-messages";
import { AssistantMessageEventStream } from "@earendil-works/pi-ai/utils/event-stream";

const USAGE_URL = "https://chatgpt.com/settings/usage"; // chatgpt-stream.ts:9
export const CHATGPT_IMAGE_BYTE_BUDGET = 30 * 1024 * 1024; // :10
const OMITTED_IMAGE_NOTE = "[Image omitted to stay within request size limit.]"; // :11

/** parity: chatgpt-stream.ts:13-24 — provider diagnostics are mapped to
 * actionable, secret-free copy; raw provider text never surfaces. */
export function chatGPTStreamError(message) {
	if (/\b413\b|payload too large|request too large|entity too large|body too large|request_too_large/i.test(message)) return "ChatGPT request exceeded the size limit (HTTP 413). Start a new session or use smaller images. No API-key fallback was used.";
	if (/subscription_sharing_usage_limit_exceeded|quota|429/.test(message)) return `ChatGPT plan usage limit reached. Manage usage at ${USAGE_URL}. No API-key fallback was used.`;
	if (/scope|authorization_context|permission/.test(message)) return "ChatGPT plan permission is missing. Reconnect in Providers and authorize plan use. No API-key fallback was used.";
	if (/expired|invalid_grant|401|invalid_user/.test(message)) return "Your ChatGPT session expired. Reconnect in Providers. No API-key fallback was used.";
	if (/background|Background/.test(message)) return "ChatGPT background use is off in this app. Enable Allow background use for all ChatGPT accounts in Providers to run this work. No API-key fallback was used.";
	if (/eligible|403/.test(message)) return "This ChatGPT account or workspace does not permit this request. Check ChatGPT settings; reconnecting may not change eligibility.";
	if (/cancel|abort|closed|disconnect/i.test(message)) return "ChatGPT request cancelled or connection closed. No API-key fallback was used.";
	if (/catalog|model/.test(message)) return "The selected model is unavailable for this ChatGPT account. Refresh Providers and explicitly choose an available model. No API-key fallback was used.";
	if (/incomplete|terminal|interrupted|stop reason/.test(message)) return "ChatGPT returned an incomplete response. Retry when ready; no API-key fallback was used.";
	return "ChatGPT request failed. Check your connection and ChatGPT usage, then retry. No API-key fallback was used.";
}

/** parity: chatgpt-stream.ts:27-40 — restrict the body at the final
 * payload seam, even if caller samplingParams add fields. */
export function chatGPTPayload(raw, selectedModelId) {
	const payload = raw;
	const out = { model: selectedModelId, store: false, stream: true };
	for (const key of ["instructions", "reasoning", "include", "text", "tool_choice", "parallel_tool_calls", "prompt_cache_key"]) {
		if (payload[key] !== undefined) out[key] = payload[key];
	}
	if (!Array.isArray(payload.input)) throw new Error("ChatGPT requires stateless input history");
	out.input = payload.input.map((item) => item?.role === "system" ? { ...item, role: "developer" } : item);
	if (Array.isArray(payload.tools) && payload.tools.length) {
		if (payload.tools.some((tool) => tool.type !== "function" && tool.type !== "custom")) throw new Error("Unsupported ChatGPT tool capability");
		out.tools = [{ type: "namespace", name: "learnharness", description: "LearnHarness local learning tools", tools: payload.tools }];
	}
	return out;
}

/** parity: chatgpt-stream.ts:44-72 — bound base64 image data (not the
 * whole request) to a contiguous newest-first suffix. Once an image
 * does not fit, it and all older images are omitted, without altering
 * saved history. */
export function trimChatGPTImagesToBudget(messages, maxBytes = CHATGPT_IMAGE_BYTE_BUDGET) {
	let usedBytes = 0;
	let budgetExceeded = false;
	let anyChanged = false;
	const out = messages.slice();
	for (let i = messages.length - 1; i >= 0; i--) {
		const msg = out[i];
		if ((msg.role !== "user" && msg.role !== "toolResult") || !Array.isArray(msg.content)) continue;
		let msgChanged = false;
		const nextContent = msg.content.slice();
		for (let j = msg.content.length - 1; j >= 0; j--) {
			const block = nextContent[j];
			if (!block || block.type !== "image") continue;
			const bytes = Buffer.byteLength(block.data, "utf8");
			if (!budgetExceeded && usedBytes + bytes <= maxBytes) {
				usedBytes += bytes;
				continue;
			}
			budgetExceeded = true;
			msgChanged = true;
			nextContent[j] = { type: "text", text: OMITTED_IMAGE_NOTE };
		}
		if (msgChanged) {
			anyChanged = true;
			out[i] = { ...msg, content: nextContent };
		}
	}
	return anyChanged ? out : messages;
}

/** parity: chatgpt-stream.ts:75-81 — only ChatGPT history is
 * translated. Mixed API-key history keeps its actual identity. */
export function chatGPTHistory(context, logicalModel) {
	const messages = trimChatGPTImagesToBudget(transformMessages(context.messages, logicalModel))
		.map((m) => m.role === "assistant" && m.provider === "chatgpt" ? { ...m, provider: "openai" } : m);
	return { ...context, messages };
}

function emptyMessage(model) {
	return { role: "assistant", api: model.api, provider: "chatgpt", model: model.id, content: [], stopReason: "error", timestamp: Date.now(), usage: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, totalTokens: 0, cost: { input: 0, output: 0, cacheRead: 0, cacheWrite: 0, total: 0 } } }; // :82-84
}

/**
 * parity: chatgpt-stream.ts:85-157. `background` is the live purpose
 * getter (read once per request, :88); `lifecycle` is the cycle
 * (captured / beforeDispatch / noDispatch) or undefined for
 * cycle-less runs (compaction summarizer, spike §3.2). `deps.bridge`
 * is required; `deps.streamSimple` / `deps.transformMessages` /
 * `deps.capturePreparedBackgroundPayload` default to the pi-ai
 * implementations / no-op and exist as test seams.
 */
export function chatGPTStream(background, lifecycle, deps = {}) {
	const bridge = deps.bridge;
	if (!bridge) throw new Error("chatGPTStream requires a bridge");
	const streamFnImpl = deps.streamSimple ?? streamSimple;
	const capture = deps.capturePreparedBackgroundPayload ?? (() => {});
	return (logicalModel, context, options) => {
		const output = new AssistantMessageEventStream();
		const purpose = background();
		const { controller, release } = bridge.abortController(purpose);
		const signal = options?.signal ? AbortSignal.any([options.signal, controller.signal]) : controller.signal;
		void (async () => {
			let partial = emptyMessage(logicalModel);
			let completed = false;
			let failure = "";
			let scope;
			let committed = false;
			let terminal = false;
			const check = () => { if (signal.aborted || !scope || !bridge.scopeCurrent(scope)) throw new Error("cancelled or catalog authority changed"); };
			try {
				if (logicalModel.provider !== "chatgpt") throw new Error("ChatGPT account catalog has no selected model");
				if (Object.keys(options?.headers ?? {}).some((key) => key.toLowerCase() === "authorization")) throw new Error("Authorization override is forbidden");
				scope = bridge.scope(logicalModel.id);
				lifecycle?.captured(scope);
				const credentials = await bridge.lease(scope, purpose);
				check();
				// NEVER dispatch through Models under openai: that would expose ambient API-key fallback.
				const transport = { ...logicalModel, api: "openai-responses", provider: "openai", baseUrl: "https://api.openai.com/v1", headers: undefined, samplingParams: undefined, compat: { ...logicalModel.compat, supportsDeveloperRole: true } };
				const delegate = options?.fetch ?? globalThis.fetch;
				const source = streamFnImpl(transport, chatGPTHistory(context, logicalModel), {
					...options,
					apiKey: credentials.accessToken,
					signal,
					maxRetries: 0,
					headers: { "OpenAI-Beta": null, ...options?.headers },
					fetch: async (input, init) => {
						check();
						if (committed) throw new Error("ChatGPT does not retry admitted requests");
						await lifecycle?.beforeDispatch(scope);
						committed = true;
						return delegate(input, init);
					},
					onPayload: async (raw, model) => {
						const replacement = await options?.onPayload?.(raw, model);
						const payload = chatGPTPayload(replacement === undefined ? raw : replacement, logicalModel.id);
						check();
						capture(payload, logicalModel);
						return payload;
					},
					onProviderStreamEvent: async (raw, model) => {
						const event = raw;
						if (event.type === "response.completed" && event.response?.status === "completed" && !event.response?.error) completed = true;
						if (["response.incomplete", "response.failed", "error"].includes(event.type ?? "") || event.response?.error) failure = event.code || event.error?.code || event.response?.error?.code || "incomplete terminal response";
						await options?.onProviderStreamEvent?.(raw, model);
					},
				});
				for await (const event of source) {
					const message = "partial" in event ? event.partial : event.type === "done" ? event.message : event.error;
					// Copy the message, not its tool/reasoning blocks: IDs/signatures remain byte-for-byte intact.
					partial = { ...message, provider: "chatgpt" };
					if (event.type === "done") {
						if (!completed || failure) throw new Error(failure || "missing terminal response.completed");
						terminal = true;
						output.push({ ...event, message: partial });
					} else if (event.type === "error") {
						throw new Error(failure || event.error.errorMessage || "ChatGPT stream error");
					} else output.push({ ...event, partial });
				}
			} catch (err) {
				if (terminal) return;
				if (!committed) lifecycle?.noDispatch(await bridge.denial(scope, controller, options?.signal?.aborted === true, purpose));
				partial = { ...partial, stopReason: signal.aborted ? "aborted" : "error", errorMessage: chatGPTStreamError(err instanceof Error ? err.message : "") };
				output.push({ type: "error", reason: partial.stopReason, error: partial });
			} finally {
				release();
				output.end();
			}
		})();
		return output;
	};
}
