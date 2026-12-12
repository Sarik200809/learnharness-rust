// Test-only fetch stub for the native (xai) e2e, loaded into the
// pi-host child via NODE_OPTIONS=--import (native-protocol.test.mjs).
// Intercepts only the xAI responses endpoint the real pi-ai xai
// provider dispatches to, asserting the leased bearer token — a
// mismatch throws, surfacing as a stream error instead of success.
// Any other URL falls through to the real fetch (fails loudly
// offline). The xai oauth toAuth in pi-ai_lite returns {apiKey:
// access} with no baseUrl, so the transport endpoint is the native
// model's own https://api.x.ai/v1.
const realFetch = globalThis.fetch;

const usage = { input_tokens: 10, output_tokens: 4, total_tokens: 14, input_tokens_details: { cached_tokens: 0 }, output_tokens_details: { reasoning_tokens: 0 } };
const textEvents = (text) => {
	const item = { id: "msg_native_e2e", type: "message", role: "assistant", content: [{ type: "output_text", text, annotations: [] }] };
	return [
		{ type: "response.created", response: { id: "resp_native_e2e" } },
		{ type: "response.output_item.added", output_index: 0, item: { ...item, content: [] } },
		{ type: "response.content_part.added", output_index: 0, content_index: 0, part: { type: "output_text", text: "", annotations: [] } },
		{ type: "response.output_text.delta", output_index: 0, content_index: 0, delta: text },
		{ type: "response.output_item.done", output_index: 0, item },
		{ type: "response.completed", response: { id: "resp_native_e2e", status: "completed", output: [item], usage } },
	];
};

globalThis.fetch = async (input, init) => {
	const url = typeof input === "string" ? input : input.url;
	if (url === "https://api.x.ai/v1/responses") {
		const headers = new Headers(init?.headers ?? (typeof input !== "string" ? input.headers : undefined));
		if (headers.get("authorization") !== "Bearer fixture-access") {
			throw new Error(`native-fetch-stub: unexpected authorization ${headers.get("authorization")}`);
		}
		const body = JSON.parse(init.body);
		if (body.stream !== true || body.model !== "grok-4.3") {
			throw new Error(`native-fetch-stub: payload law violated ${JSON.stringify({ model: body.model, stream: body.stream })}`);
		}
		return new Response(textEvents("Recovered answer").map((e) => `data: ${JSON.stringify(e)}\n\n`).join(""), {
			headers: { "content-type": "text/event-stream" },
		});
	}
	return realFetch(input, init);
};
