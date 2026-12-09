// Regenerates tool-decls.json from the TS oracle. Reads the TS source, writes
// only to stdout. Needs a TS checkout that already has node_modules (the build
// Codespace); never install anything into learnharness/ locally.
//
//   scripts/remote "/workspaces/learnharness/node_modules/.bin/tsx crates/lh-agent/tests/fixtures/dump-tool-decls.mjs /workspaces/learnharness"
//
// It builds the real agents, so tool selection, order and the send_to_user
// switch come from the TS code itself:
// parity: learnharness/src/agent/teacher-agent.ts:319 (baseAgentOptions)
// parity: learnharness/src/agent/tools.ts:286 (createProberTools), :433 (createTeacherTools)
// parity: learnharness/src/agent/tools/practice.ts:197 (practiceTools)
import { mkdtempSync } from "node:fs";
import { tmpdir } from "node:os";
import path from "node:path";
import { pathToFileURL } from "node:url";
import { isDeepStrictEqual } from "node:util";

const root = path.resolve(process.argv[2] ?? "learnharness");
const scratch = mkdtempSync(path.join(tmpdir(), "lh-tool-dump-"));
process.env.LH_DATA_DIR = path.join(scratch, "data");
process.env.LH_AUTH_FILE = path.join(scratch, "auth.json");

const agents = await import(pathToFileURL(path.join(root, "src/agent/teacher-agent.ts")).href);

// saveImageSnapshot present so practice carries show_image
// (practice.ts:220-222 gates on it); its canAnnotate=false description
// differs from the teacher's, pinned as show_image_practice below.
const chatStore = { getChat: () => null, saveImageSnapshot: () => {} };
const jobs = { chatId: "dump", jobStore: {}, spawn: () => {} };
const ctx = { ...jobs, chatStore, graphStore: {}, deliver: () => {}, graph: { chatStore, graphStore: {} }, jobs };
const builders = {
	prober: agents.createProberAgent,
	teacher: agents.createTeacherAgent,
	practice: agents.createPracticeAgent,
};

const defs = {};
const cases = [];
for (const [kind, build] of Object.entries(builders)) {
	for (const explain of [false, true]) {
		for (const claudeFamily of [false, true]) {
			const model = { provider: "dump", id: claudeFamily ? "claude-dump" : "dump", input: ["text"] };
			const engine = { model, level: "off", streamFn: () => {} };
			const agent = build(ctx, { engine, toolToggles: explain ? { explain: true } : undefined });
			const tools = agent.state.tools.map((tool) => {
				const def = JSON.parse(
					JSON.stringify({
						name: tool.name,
						label: tool.label,
						description: tool.description,
						parameters: tool.parameters,
						executionMode: tool.executionMode,
					}),
				);
				const defKey = kind === "practice" && def.name === "show_image" ? "show_image_practice" : def.name;
				if (defs[defKey] && !isDeepStrictEqual(defs[defKey], def)) {
					throw new Error(`tool ${def.name} differs between registries`);
				}
				defs[defKey] = def;
				return def.name;
			});
			cases.push({ kind, explain, claudeFamily, tools });
		}
	}
}

process.stdout.write(`${JSON.stringify({ cases, defs }, null, "\t")}\n`);
process.exit(0);
