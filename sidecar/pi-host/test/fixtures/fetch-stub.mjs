// Test-only fetch stub, loaded into the pi-host child via
// NODE_OPTIONS=--import (subscription-protocol.test.mjs). Replaces
// global fetch for the two ChatGPT endpoints the S2a owner/stream
// call, so the full main.mjs → file owner → bridge → cycle → stream
// path runs end-to-end with zero network (spike DD-8). Any other URL
// falls through to the real fetch (and would fail the test loudly
// offline). The responses endpoint asserts the leased bearer token —
// a mismatch throws, surfacing as a stream error instead of success.
const realFetch = globalThis.fetch;

const usage = { input_tokens: 10, output_tokens: 4, total_tokens: 14, input_tokens_details: { cached_tokens: 0 }, output_tokens_details: { reasoning_tokens: 0 } };
const textEvents = (text) => {
	const item = { id: "msg_e2e", type: "message", role: "assistant", content: [{ type: "output_text", text, annotations: [] }] };
	return [
		{ type: "response.created", response: { id: "resp_e2e" } },
		{ type: "response.output_item.added", output_index: 0, item: { ...item, content: [] } },
		{ type: "response.content_part.added", output_index: 0, content_index: 0, part: { type: "output_text", text: "", annotations: [] } },
		{ type: "response.output_text.delta", output_index: 0, content_index: 0, delta: text },
		{ type: "response.output_item.done", output_index: 0, item },
		{ type: "response.completed", response: { id: "resp_e2e", status: "completed", output: [item], usage } },
	];
};

globalThis.fetch = async (input, init) => {
	const url = typeof input === "string" ? input : input.url;
	if (url === "https://api.openai.com/v1/models") {
		return Response.json({ models: [{ slug: "gpt-5", display_name: "GPT-5", visibility: "list" }] });
	}
	if (url === "https://api.openai.com/v1/responses") {
		const headers = new Headers(init?.headers ?? (typeof input !== "string" ? input.headers : undefined));
		if (headers.get("authorization") !== "Bearer oauth-access-1") {
			throw new Error(`fetch-stub: unexpected authorization ${headers.get("authorization")}`);
		}
		const body = JSON.parse(init.body);
		if (body.store !== false || body.stream !== true || body.model !== "gpt-5") {
			throw new Error(`fetch-stub: payload law violated ${JSON.stringify({ model: body.model, store: body.store, stream: body.stream })}`);
		}
		return new Response(textEvents("Recovered answer").map((e) => `data: ${JSON.stringify(e)}\n\n`).join(""), {
			headers: { "content-type": "text/event-stream" },
		});
	}
	return realFetch(input, init);
};
