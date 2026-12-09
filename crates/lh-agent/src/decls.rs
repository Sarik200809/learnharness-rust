//! The tool definitions the model sees: names, descriptions, JSON schemas and
//! registry order, byte for byte as the TS app sends them. Mirrors
//! `src/agent/tools.ts`, `src/agent/tools/*.ts`, `src/core/question-core.ts`,
//! `src/core/contracts/probe.ts` and `src/core/practice-problems.ts`.
//!
//! JSON key order is part of the contract (it follows TypeBox's output), and
//! `tests/fixtures/tool-decls.json`, dumped from the TS source, pins it.

use crate::{AgentKind, ToolSettings};
use lh_pi_protocol::ToolDecl;
use serde_json::{json, Map, Value};

/// Tools the TS app registers that this port cannot execute yet. Their
/// definitions are ported and pinned below, but they are not sent to the model
/// until `execute_tool` handles them (spec/parity-deviations.md D6).
const NOT_YET_EXECUTABLE: &[&str] = &["demo", "visual", "list_sessions", "list_propositions"];

/// The built-in tool declarations for one agent, in TS registry order.
/// `src/agent/teacher-agent.ts` (`baseAgentOptions`).
pub fn tool_decls(kind: AgentKind, s: &ToolSettings) -> Vec<ToolDecl> {
    let mut out = registry(kind, s);
    out.retain(|d| !NOT_YET_EXECUTABLE.contains(&d.name.as_str()));
    out
}

/// The whole TS registry with every optional tool enabled (job toggles on,
/// graph gate open). `createProberTools` / `createTeacherTools`
/// (`src/agent/tools.ts`), `practiceTools` (`src/agent/tools/practice.ts`).
fn registry(kind: AgentKind, s: &ToolSettings) -> Vec<ToolDecl> {
    match kind {
        AgentKind::Prober => {
            let mut out = vec![if s.explain { recall() } else { probe() }, ask()];
            out.extend([read(), ls(), find(), grep()]);
            // Job toggles (prober/teacher only): `filterEnabledTools`
            // on the resolved settings map (tools.ts:317-346). Practice
            // below stays unfiltered (practice.ts:217-218).
            if s.research {
                out.push(research());
            }
            if s.pdf {
                out.push(pdf());
            }
            out.extend([list_sessions(), list_propositions(), probe_done()]);
            if s.claude_family {
                out.push(send_to_user());
            }
            out
        }
        AgentKind::Teacher => {
            let mut out = vec![if s.explain { explain() } else { quiz() }, ask()];
            out.extend([read(), ls(), find(), grep(), show_image(true), plan_init()]);
            if s.research {
                out.push(research());
            }
            if s.demo {
                out.push(demo());
            }
            if s.visual {
                out.push(visual());
            }
            if s.pdf {
                out.push(pdf());
            }
            if s.claude_family {
                out.push(send_to_user());
            }
            out
        }
        // Practice uses ordinary final prose: no `send_to_user`.
        // `show_image` last, after the graph tools (practice.ts:220-222).
        AgentKind::Practice => vec![
            problem(),
            conclude(),
            read(),
            ls(),
            find(),
            grep(),
            research(),
            pdf(),
            list_sessions(),
            list_propositions(),
            show_image(false),
        ],
    }
}

// ─── schema atoms (TypeBox's JSON output) ───────────────────────────────────

fn decl(name: &str, description: impl Into<String>, parameters: Value) -> ToolDecl {
    ToolDecl {
        name: name.into(),
        label: name.into(),
        description: description.into(),
        parameters,
        execution_mode: None,
    }
}

fn sequential(mut d: ToolDecl) -> ToolDecl {
    d.execution_mode = Some("sequential".into());
    d
}

/// `Type.Object`: `required` lists the non-optional properties in property
/// order and is omitted when there are none.
fn object<const N: usize>(properties: [(&str, Value, bool); N]) -> Value {
    let mut required = Vec::new();
    let mut map = Map::new();
    for (name, schema, is_required) in properties {
        if is_required {
            required.push(Value::from(name));
        }
        map.insert(name.into(), schema);
    }
    let mut out = Map::new();
    out.insert("type".into(), "object".into());
    if !required.is_empty() {
        out.insert("required".into(), required.into());
    }
    out.insert("properties".into(), map.into());
    out.into()
}

fn described(mut schema: Value, description: &str) -> Value {
    schema["description"] = description.into();
    schema
}

fn string(description: &str) -> Value {
    json!({"type":"string","description":description})
}

fn non_empty_string(description: &str) -> Value {
    json!({"type":"string","minLength":1,"description":description})
}

fn boolean(description: &str) -> Value {
    json!({"type":"boolean","description":description})
}

fn integer(minimum: u32, description: &str) -> Value {
    json!({"type":"integer","minimum":minimum,"description":description})
}

/// `Type.Union` of string literals, optionally ending in `Type.Null()`.
fn literals(values: &[&str], nullable: bool, description: &str) -> Value {
    let mut any: Vec<Value> = values
        .iter()
        .map(|v| json!({"type":"string","const":v}))
        .collect();
    if nullable {
        any.push(json!({"type":"null"}));
    }
    json!({"anyOf":any,"description":description})
}

// ─── question tools (`src/core/question-core.ts`, `src/agent/tools.ts`) ─────

const OPTION_LETTERS: &str = "When single-select options are lettered, the result’s `optionOrder` maps each displayed letter to its one-based position in your original `options` array, and each selected answer includes its displayed `letter`.";

const OPTION_LABEL: &str = "Display label for the answer option — a bare claim, no reasoning";
const OPTION_VALUE: &str =
    "Optional machine-readable value returned for the option. Defaults to the label.";
const DETAILS: &str = "Optional extra context or instructions shown under the question.";

/// `askInputSchema`.
fn ask() -> ToolDecl {
    let option = object([
        ("label", string(OPTION_LABEL), true),
        ("value", string(OPTION_VALUE), false),
        (
            "description",
            string("Optional extra detail shown below the option"),
            false,
        ),
    ]);
    let parameters = object([
        (
            "question",
            string("The single question to ask the learner."),
            true,
        ),
        ("details", string(DETAILS), false),
        (
            "options",
            json!({"type":"array","items":option,"minItems":2,"description":"Optional multiple-choice options. Omit for free-form text input. The learner can always choose 'Other' and type a custom answer when options are provided."}),
            false,
        ),
        (
            "multiSelect",
            boolean("Set to true to allow multiple answers to the same question."),
            false,
        ),
    ]);
    sequential(decl(
        "ask_user_question",
        format!(
            "Ask the learner a single question. NOT graded — there is no correct answer. Use when requirements are ambiguous, preferences are needed, a decision would materially affect the lesson, or you need an open-ended response. {OPTION_LETTERS}"
        ),
        parameters,
    ))
}

/// The teach-only leading pair: `predictCheckType` and `nodeId`.
fn role_type() -> Value {
    literals(
        &["predict", "check"],
        false,
        "REQUIRED — the question's role in the teaching cycle, as a bare word (no quotes): predict = posed BEFORE you teach the step (arrives open, never collapsed); check = posed AFTER the step's teaching is complete (arrives collapsed behind the Check your understanding reveal).",
    )
}

fn node_id() -> Value {
    string(
        "REQUIRED plan-tree node id this question is about — must EXACTLY match one of this session's plan_init node slugs (validated at call time; a mismatched id is rejected back to you). The lesson's position on the map derives from these tags (the node the latest tagged question is about is where the map stands; earlier ones count as visited). A node takes as many questions as it deserves: stay on one node for as many turns as the understanding needs — one reasoning step at a time, never rush forward. For off-map checks use ask_user_question.",
    )
}

/// `quizInputBase` (probe) and `quizInputObject` (teach).
fn quiz_schema(teach: bool) -> Value {
    let option = object([
        ("label", string(OPTION_LABEL), true),
        ("value", string(OPTION_VALUE), false),
    ]);
    let base = [
        ("question", string("The single quiz question to ask."), true),
        (
            "options",
            json!({"type":"array","items":option,"minItems":2,"description":"REQUIRED. The answer options (2 or more) as a JSON ARRAY of option objects — never a JSON-encoded string. Options only — there is no free-text mode. Give each option a stable `value`; you reference the correct one by that value in correctAnswer. Never add your own 'I don't know' option — that choice is added for you."}),
            true,
        ),
        (
            "multiSelect",
            boolean(
                "Set to true when more than one option is correct and the learner must select all of them.",
            ),
            false,
        ),
        (
            "explanation",
            string(
                "REQUIRED. Explanation revealed AFTER the learner answers (shown whether they got it right or wrong). Use it to reinforce why the correct answer is correct. It is written BEFORE correctAnswer by design: reason it out first, then commit the answer the reasoning supports.",
            ),
            true,
        ),
        (
            "correctAnswer",
            json!({"anyOf":[{"type":"string"},{"type":"array","items":{"type":"string"}}],"description":"REQUIRED. The correct answer as the option value(s) — the `value` field of the option you intend. Single-select: a single string (e.g. \"mercury\"). Multi-select: an array of strings (e.g. [\"belize\", \"niue\"]); the learner is only correct if their selection matches this set exactly. Always pass the value, not a position number — this is self-checking and prevents miscounting. A value that matches no option fails validation and the call is returned to you to fix."}),
            true,
        ),
        ("details", string(DETAILS), false),
    ];
    if !teach {
        return object(base);
    }
    let [question, options, multi, explanation, correct, details] = base;
    object([
        ("type", role_type(), true),
        ("nodeId", node_id(), true),
        question,
        options,
        multi,
        explanation,
        correct,
        details,
    ])
}

/// `explainInputBase` (probe) and `explainInputObject` (teach).
fn explain_schema(teach: bool) -> Value {
    let base = [
        ("question", string("The single question to ask."), true),
        (
            "correctAnswer",
            string(
                "REQUIRED. The full correct answer in your own words, reasoning included — COMMITTED before the learner ever sees the question. The commitment is immutable: when his answer returns, grade it strictly against this text — never revise the commitment after seeing his words, and never mark a wrong answer right to be kind. It is shown to him on submit; your next reply grades the nuance of what he wrote.",
            ),
            true,
        ),
        ("details", string(DETAILS), false),
    ];
    if !teach {
        return object(base);
    }
    let [question, correct, details] = base;
    object([
        ("type", role_type(), true),
        ("nodeId", node_id(), true),
        question,
        correct,
        details,
    ])
}

/// `quizDescription`, with the canonical `quizExampleBody`.
fn quiz_description(teach: bool) -> String {
    let name = if teach { "quiz" } else { "probe" };
    let mut example = Map::new();
    if teach {
        example.insert("type".into(), "check".into());
        example.insert("nodeId".into(), "chain-rule".into());
    }
    example.insert(
        "question".into(),
        "A signal is $y=\\sin(2x)$ and $\\frac{dx}{dt}=3$. What is $\\frac{dy}{dt}$?".into(),
    );
    example.insert(
        "options".into(),
        json!([
            {"label":"$6\\cos(2x)$","value":"a"},
            {"label":"$2\\cos(2x)$","value":"b"},
            {"label":"$3\\cos(2x)$","value":"c"}
        ]),
    );
    example.insert("explanation".into(), "The phase changes twice as fast as $x$; multiply by the sine's slope:\n$$\n\\frac{dy}{dt}=\\cos(2x)\\cdot2\\cdot3=6\\cos(2x)\n$$".into());
    example.insert("correctAnswer".into(), "a".into());
    // `{:#}` is two-space pretty JSON, the same text as `JSON.stringify(x, null, 2)`.
    let example = format!("{:#}", Value::Object(example));

    let mut out = format!(
        "Ask the learner a GRADED question with a known correct answer, then instantly grade and give feedback. Unlike ask_user_question (which collects preferences/decisions with no right answer), {name} always has a correct answer supplied by you, marks the learner's selection right/wrong, reveals the correct answer, and can show an explanation. Options-only: single-select or multi-select, plus an automatic 'I don't know' choice so the learner can signal a genuine gap instead of guessing. An always-present optional thinking field lets the learner attach his reasoning to ANY answer; it reaches you only when non-empty. No free-text answers — for non-graded questions use ask_user_question instead. {OPTION_LETTERS} "
    );
    if teach {
        out.push_str("Every call declares `type` — the question's role in the teaching cycle; the field's own description says when each kind fires. Set `nodeId` (required) to the plan node this question is about — validated at call time against the session's plan map. For off-map checks use ask_user_question. ");
    }
    out.push_str("\nExample arguments — copy the escaping exactly: inside JSON strings a LaTeX backslash is \\\\ and a newline is \\n.\n```json\n");
    out.push_str(&example);
    out.push_str("\n```");
    if teach {
        out.push_str(
            " The example's nodeId is illustrative — copy an exact id from this session's plan_init.",
        );
    }
    out
}

/// `explainDescription`. The trailing space is in the TS string.
fn explain_description(teach: bool) -> String {
    let name = if teach { "explain" } else { "recall" };
    let mut out = format!(
        "Ask the learner to EXPLAIN something in his own words — a graded check with NO options: he types a free-text answer. Unlike ask_user_question (no right answer), {name} always has one. THE COMMITMENT RULE: correctAnswer is the FULL correct answer in your own words, reasoning included, COMMITTED before he ever sees the question. When his answer returns, grade it strictly against the commitment — never revise it after seeing his words. He sees the committed answer on submit. "
    );
    if teach {
        out.push_str("Set `nodeId` (required) to the plan node this question is about — validated at call time against the session's plan map. ");
    }
    out
}

fn probe() -> ToolDecl {
    sequential(decl("probe", quiz_description(false), quiz_schema(false)))
}

fn quiz() -> ToolDecl {
    sequential(decl("quiz", quiz_description(true), quiz_schema(true)))
}

fn recall() -> ToolDecl {
    sequential(decl(
        "recall",
        explain_description(false),
        explain_schema(false),
    ))
}

fn explain() -> ToolDecl {
    sequential(decl(
        "explain",
        explain_description(true),
        explain_schema(true),
    ))
}

// ─── phase tools ────────────────────────────────────────────────────────────

/// `src/agent/tools/probe.ts`, `src/core/contracts/probe.ts`.
fn probe_done() -> ToolDecl {
    let strand = object([
        (
            "strand",
            string(
                "The dependency strand (e.g. 'the derivative as a limit') — a name the plan can hang a node on.",
            ),
            true,
        ),
        (
            "assessment",
            string(
                "Describe what the learner reliably reasons from (the floor) and where their reasoning runs out (the ceiling), as supported by the evidence. Include relevant misconceptions and distinguish untested bounds from observed gaps.",
            ),
            true,
        ),
    ]);
    let assessment = object([
        (
            "strands",
            json!({"type":"array","items":strand,"minItems":1,"description":"The strands the lesson depends on, with what the evidence shows and what still needs checking."}),
            true,
        ),
        (
            "summary",
            string(
                "Optional overall synthesis: the learner's goal and where teaching should start.",
            ),
            false,
        ),
    ]);
    decl(
        "probe_done",
        "Conclude the probing phase and hand off to the teaching phase. Call this ONCE, when the learner's goal is clear and the evidence about their understanding is sufficient to choose a starting point and plan a path. A topic request alone isn't that evidence. The input IS the learner assessment: for the strands the lesson depends on, report what the learner can reason from, how they connect the ideas, where their reasoning ran out, and what still needs checking. Report bounds supported by the evidence; don't force a miss once the learner has demonstrated what the lesson needs. The assessment streams to the learner live and becomes the handoff artifact the teacher plans from. Refused while a question is still open, and after the probe is already concluded. Calling it cleanly ends your turn immediately and hands off to the teaching phase — do not send a duplicate closing summary.",
        object([(
            "assessment",
            described(
                assessment,
                "The learner assessment — the probe's distilled output.",
            ),
            true,
        )]),
    )
}

/// `src/agent/tools/plan.ts`.
fn plan_init() -> ToolDecl {
    decl(
        "plan_init",
        "Write or REWRITE this session's plan map — the dependency graph the learner follows live in the plan window. Call once right after the probe concludes, to present the map; re-call whenever the map is wrong (the new block replaces the old tree). A mermaid graph block (any direction): one node per line (`slug[Short Title]` — slugs are permanent lowercase ids: a-z, 0-9, hyphens/underscores), `-->` edges meaning 'from must be understood before to' (chains fine). 5–15 nodes: a map, not a syllabus — one reasoning step per node, compress. Every check you fire names the node it assesses via `nodeId`; where the lesson stands derives from those tags.",
        object([(
            "mermaid",
            non_empty_string(
                "A mermaid graph block (any direction), e.g.:\ngraph TD\n  primitives[Number primitives] --> operators[Arithmetic operators] --> expressions[Evaluating expressions]\nThe only strict rule: ids are permanent lowercase slugs (a-z, 0-9, hyphens/underscores) — checks reference them via nodeId. Titles are free single-line text; `-->` means 'from = prerequisite' (chains fine); no subgraphs, styles, or classes.",
            ),
            true,
        )]),
    )
}

/// `src/agent/tools/practice.ts`, `src/core/practice-problems.ts`.
fn problem() -> ToolDecl {
    let parameters = object([
        (
            "statement",
            string(
                "REQUIRED — the problem as the learner sees it (markdown + LaTeX). Must be self-contained and solvable from the session's material. NEVER announces the target proposition.",
            ),
            true,
        ),
        (
            "mode",
            literals(
                &["recall", "discrimination", "composition"],
                false,
                "REQUIRED — the demand mode: recall, discrimination, or composition (bare words, no quotes).",
            ),
            true,
        ),
        (
            "target",
            json!({"type":"array","items":{"type":"string"},"minItems":1,"description":"The proposition id(s) this problem exercises, from the session context's [id] list — include when the material is in the map; OMIT entirely when it is not (a topic session poses untagged problems). Names are normalized to ids at the seam; an unknown proposition is rejected."}),
            false,
        ),
        (
            "modelSolution",
            string(
                "REQUIRED — the full solution, moves in order, committed BEFORE the learner sees the problem. This IS the reveal — conclude shows it verbatim; never re-author it.",
            ),
            true,
        ),
    ]);
    sequential(decl(
        "problem",
        "Pose one practice problem. Ends the turn — the learner works in the thinking field; their thinking traces and answer commits arrive back as labeled messages. The modelSolution rides this call's arguments and stays hidden from the learner until you conclude (conclude shows it verbatim — the reveal needs no new field). Only one problem may be active — conclude it before posing the next.",
        parameters,
    ))
}

/// `concludeInputObject` (`src/agent/tools/practice.ts`).
fn conclude() -> ToolDecl {
    let parameters = object([
        (
            "outcome",
            literals(
                &[
                    "solved",
                    "solvedWithHints",
                    "movedOn",
                    "surrendered",
                    "dismissed",
                ],
                false,
                "REQUIRED — the outcome: solved, solvedWithHints, movedOn, or surrendered — bare words, no quotes (dismissed is synthesized, never yours).",
            ),
            true,
        ),
        (
            "verdict",
            string(
                "REQUIRED — the plain-language verdict: what was credited, where it broke. On a wrong answer: localize the break, do NOT give the correction.",
            ),
            true,
        ),
        (
            "rung",
            literals(
                &["R0", "R1", "R2", "R3", "R4", "R5"],
                true,
                "REQUIRED — the hint-ladder rung the problem needed: R0 through R5, or null = no hint was given (bare, no quotes).",
            ),
            true,
        ),
        (
            "missClass",
            literals(
                &[
                    "cue",
                    "discrimination",
                    "execution",
                    "careless",
                    "structural",
                ],
                true,
                "REQUIRED — the miss classification: cue, discrimination, execution, careless, or structural — or null = no miss (bare, no quotes).",
            ),
            true,
        ),
        (
            "retest",
            boolean(
                "REQUIRED — true marks the problem for a fresh-surface retest before the session ends.",
            ),
            true,
        ),
    ]);
    sequential(decl(
        "conclude",
        "Conclude the active problem: records the outcome + verdict, reveals the committed solution, and frees the learner's composer. After the result, say your closing words about the learner's work if useful, then END YOUR TURN — no further tool calls. The next problem is NEVER posed here: it waits for the learner's explicit go-ahead (a *Next problem* message, or their own words asking for the next one). Between problems, answer their questions about the concluded one. Nothing may conclude unless a problem is active.",
        parameters,
    ))
}

// ─── learner-file tools (`src/agent/tools/{read,ls,find,grep}.ts`) ──────────

fn read() -> ToolDecl {
    decl(
        "read",
        "Read the contents of a file. Supports text files and images (jpg, png, gif, webp, bmp). Images are sent as attachments. For text files, output is truncated to 2000 lines or 50.0KB (whichever is hit first). Use offset/limit for large files. When you need the full file, continue with offset until complete. File access settings and protected-location denials apply; use ls without a path to discover allowed folders when restricted.",
        object([
            (
                "path",
                non_empty_string("Path to the file to read (relative or absolute)"),
                true,
            ),
            (
                "offset",
                integer(1, "Line number to start reading from (1-indexed)"),
                false,
            ),
            (
                "limit",
                integer(1, "Maximum number of lines to read"),
                false,
            ),
        ]),
    )
}

fn ls() -> ToolDecl {
    decl(
        "ls",
        "List directory contents, or list the allowed folder paths when restriction is enabled and no path is supplied. Inspect a listed folder by supplying its path. Returns entries sorted alphabetically, with '/' suffix for directories. Includes dotfiles. Output is truncated to 500 entries or 50.0KB (whichever is hit first).",
        object([
            (
                "path",
                string(
                    "Directory to list. Default: home when unrestricted, the allowed folder paths when restricted. Explicit relative paths are home-relative.",
                ),
                false,
            ),
            (
                "limit",
                integer(1, "Maximum number of entries to return (default: 500)"),
                false,
            ),
        ]),
    )
}

fn find() -> ToolDecl {
    decl(
        "find",
        "Search for files by glob pattern. Returns paths relative to an explicit search directory, or absolute paths when searching the allowed folders by default. Use ls without a path to discover allowed roots. Ignores node_modules, .git, and Library directories, and skips known sensitive locations (including agent transcripts, credential stores and browser profiles), plus .env/.env.* files. Output is truncated to 1000 total results or 50.0KB (whichever is hit first).",
        object([
            (
                "pattern",
                non_empty_string(
                    "Glob pattern, e.g. '*.ts', '**/*.json', or 'src/**/*.spec.ts'; matched relative to each search root",
                ),
                true,
            ),
            (
                "path",
                string(
                    "Directory to search. Default: home when unrestricted, all allowed folders when restricted. Explicit relative paths are home-relative.",
                ),
                false,
            ),
            (
                "limit",
                integer(1, "Maximum total results across all roots (default: 1000)"),
                false,
            ),
        ]),
    )
}

fn grep() -> ToolDecl {
    decl(
        "grep",
        "Search file contents for a pattern. Returns matching lines with file paths and line numbers; default searches of allowed folders use absolute paths. Use ls without a path to discover allowed roots. Ignores node_modules, .git, and Library directories, and skips known sensitive locations (e.g. ~/.ssh, ~/.aws, ~/.claude, browser profiles and LearnHarness credential stores), plus .env/.env.* files. Output is truncated to 100 matches or 50.0KB (whichever is hit first). Long lines are truncated to 500 chars.",
        object([
            (
                "pattern",
                non_empty_string("Search pattern (regex or literal string)"),
                true,
            ),
            (
                "path",
                string(
                    "Directory or file to search. Default: home when unrestricted, all allowed folders when restricted. Explicit relative paths are home-relative.",
                ),
                false,
            ),
            (
                "glob",
                string("Filter files by glob pattern, e.g. '*.ts' or '**/*.spec.ts'"),
                false,
            ),
            (
                "ignoreCase",
                boolean("Case-insensitive search (default: false)"),
                false,
            ),
            (
                "literal",
                boolean("Treat pattern as literal string instead of regex (default: false)"),
                false,
            ),
            (
                "context",
                integer(
                    0,
                    "Number of lines to show before and after each match (default: 0)",
                ),
                false,
            ),
            (
                "limit",
                integer(1, "Maximum number of matches to return (default: 100)"),
                false,
            ),
        ]),
    )
}

// ─── Claude output channel (`src/agent/tools/send-to-user.ts`) ──────────────

fn send_to_user() -> ToolDecl {
    sequential(decl(
        "send_to_user",
        "## REQUIRED OUTPUT CHANNEL — ALWAYS USE THIS TOOL\n\n**ALL learner-facing messages MUST be sent using this tool.** This includes explanations, teaching, feedback, corrections, hints, introductions, progress messages, and final responses. There is no exception for short messages or the end of a turn.\n\nOrdinary response text may be converted into summarized thinking instead of reaching the learner. **Never rely on ordinary response text to communicate with the learner. Thinking is not delivery.**\n\nPut the complete message in `message`. Markdown and LaTeX are supported. Do not duplicate it in ordinary response text.\n\nQuestion content still belongs in the appropriate question tool; send any accompanying teaching or commentary through this tool before calling that tool.\n\nThis tool does not pause or end your turn. Continue with other tools when needed. After delivering your final message, end the turn without additional ordinary response text.",
        object([(
            "message",
            json!({"type":"string","minLength":1,"pattern":"\\S","description":"The complete content to display to the learner. Markdown and LaTeX are supported."}),
            true,
        )]),
    ))
}

// ─── job-dispatch + not yet executable (see NOT_YET_EXECUTABLE) ─────────────

/// `src/agent/tools/jobs.ts`.
fn research() -> ToolDecl {
    decl(
        "research",
        "Dispatch a background web-research agent: fact verification, current data, or niche specifics you are not certain about. The call is ASYNC and fire-and-forget — it resolves immediately and your turn continues; the research brief arrives later as a new message and the lesson resumes from it. Cite the brief's sources when you use them. NEVER use it for things you know cold, internal reasoning, or math.",
        object([
            (
                "question",
                string(
                    "The single research question to answer. Make it specific — the researcher sees nothing else of the lesson.",
                ),
                true,
            ),
            (
                "context",
                string(
                    "Why you need this / what the lesson needs it for — focuses the brief. One or two sentences.",
                ),
                false,
            ),
        ]),
    )
}

// ─── researcher web tools (`src/agent/tools/web.ts`) ────────────────────────
// Sub-agent-only declarations: deliberately NOT part of any teacher
// registry above (the researcher loop is the only carrier).

/// `webSearchInput` + the `web_search` tool (`web.ts:127-146`).
fn web_search() -> ToolDecl {
    decl(
        "web_search",
        "Search the web. One search per call — use one call per search angle. Returns an array of results with title, url, and snippet.",
        object([
            (
                "query",
                string("The search query (a normal search string, phrases included)"),
                true,
            ),
            (
                "count",
                json!({"type":"integer","minimum":1,"maximum":10,"description":"Number of results (default 5, max 10)"}),
                false,
            ),
        ]),
    )
}

/// `webFetchInput` + the `web_fetch` tool (`web.ts:134-168`).
fn web_fetch() -> ToolDecl {
    decl(
        "web_fetch",
        "Fetch a web page and extract its readable content as markdown (Readability). Handles HTML pages and plain text; JS-rendered pages fall back to a reader service.",
        object([("url", string("The URL to fetch"), true)]),
    )
}

/// The researcher's web tool set. TS: `createWebTools`
/// (`web.ts:138-189`), consumed by `runResearcherAgent`
/// (`researcher.ts:94-96`).
pub fn web_tool_decls() -> Vec<ToolDecl> {
    vec![web_search(), web_fetch()]
}

/// Bounded integer schema (`Type.Integer({minimum, maximum, description})`).
fn bounded_integer(minimum: u32, maximum: u32, description: &str) -> Value {
    json!({"type":"integer","minimum":minimum,"maximum":maximum,"description":description})
}

// ─── pdf-reader sub-agent tools (`pdf-reader.ts createPdfTools`) ────────────
// Sub-agent-only declarations: the pdf job's driver loop is the only
// carrier (the tools take no path — the loop binds the job's PDF).
// TS: `createPdfTools` (pdf-reader.ts:88-125).

/// `pdf_info` (reader form: no arguments).
fn reader_pdf_info() -> ToolDecl {
    decl(
        "pdf_info",
        "Metadata + per-page triage signals for the PDF (page count, text length, image count, math density). ALWAYS call this first.",
        object([]),
    )
}

/// `pdf_extract` (reader form).
fn reader_pdf_extract() -> ToolDecl {
    decl(
        "pdf_extract",
        "Extract text from pages (spec: 'all', '1-5', '1,3,7', '3'). Use pdf_info first; narrow the spec for big documents.",
        object([(
            "pages",
            string("Page spec, e.g. 'all', '1-5', '1,3,7'"),
            true,
        )]),
    )
}

/// `pdf_render` (reader form).
fn reader_pdf_render() -> ToolDecl {
    decl(
        "pdf_render",
        "Render pages to images and show them to you for visual reading (equations, diagrams, layout). DPI: 100 text, 150 default, 200 dense small print. Max 6 pages per call.",
        object([
            (
                "pages",
                string("Page spec, e.g. '1-3' or '2,5,8'"),
                true,
            ),
            (
                "dpi",
                bounded_integer(72, 300, "Render DPI (100 text / 150 default / 200 dense)"),
                false,
            ),
        ]),
    )
}

/// `pdf_search` (reader form).
fn reader_pdf_search() -> ToolDecl {
    decl(
        "pdf_search",
        "Search the PDF's text by keyword or regex (case-insensitive); returns hits with context lines. Use for long documents before reading anything at length.",
        object([
            ("query", string("Keyword or regex"), true),
            (
                "context_lines",
                bounded_integer(0, 8, "Context lines around each hit (default 3)"),
                false,
            ),
            (
                "literal",
                boolean("true = treat the query literally (no regex; default false)"),
                false,
            ),
        ]),
    )
}

/// The pdf-reader's four tools, in TS declaration order.
/// parity: learnharness/src/agent/subagents/pdf-reader.ts:88-125 — spec 03 §4
pub fn pdf_reader_tool_decls() -> Vec<ToolDecl> {
    vec![
        reader_pdf_info(),
        reader_pdf_extract(),
        reader_pdf_render(),
        reader_pdf_search(),
    ]
}

// ─── researcher PDF tools (`pdf-read.ts createPdfReadTools`) ────────────────
// Appended to the researcher's web set when the runner's per-job temp dir
// exists (runner.ts always creates it). Every path-taking tool is scoped
// to that dir at execute time. TS: `createPdfReadTools` (pdf-read.ts:79-214).

const PDF_PATH_DESC: &str = "The local PDF path returned by web_fetch_pdf";

/// `web_fetch_pdf` (`pdf-read.ts:98-154`).
fn web_fetch_pdf() -> ToolDecl {
    decl(
        "web_fetch_pdf",
        "Download a PDF from the web and triage it: returns its local path, page count, size class (short ≤10 pages, medium ≤40, long), and flagged (math/image-heavy) pages. Then read it with pdf_extract / pdf_search. Use when web_fetch reports a URL is a PDF.",
        object([("url", string("The PDF URL to download"), true)]),
    )
}

/// `pdf_info` (researcher form: path-scoped).
fn research_pdf_info() -> ToolDecl {
    decl(
        "pdf_info",
        "Triage a downloaded PDF: page count plus per-page signals (text_length, image_count, math_density).",
        object([("path", string(PDF_PATH_DESC), true)]),
    )
}

/// `pdf_extract` (researcher form: path-scoped).
fn research_pdf_extract() -> ToolDecl {
    decl(
        "pdf_extract",
        "Extract text from pages of a downloaded PDF (spec: 'all', '1-5', '1,3,7', '3'). Use pdf_info first; narrow the spec for big documents.",
        object([
            ("path", string(PDF_PATH_DESC), true),
            (
                "pages",
                string("Pages to extract: 'all', '1-5', '1,3,7', or '3'. Use pdf_info first; narrow the spec for big documents."),
                true,
            ),
        ]),
    )
}

/// `pdf_search` (researcher form: literal substring, path-scoped).
fn research_pdf_search() -> ToolDecl {
    decl(
        "pdf_search",
        "Find text in a downloaded PDF — returns the pages and contexts that hit.",
        object([
            ("path", string(PDF_PATH_DESC), true),
            (
                "query",
                string("Text to find (case-insensitive substring)"),
                true,
            ),
        ]),
    )
}

/// The researcher PDF tool set, in TS declaration order.
/// parity: learnharness/src/agent/tools/pdf-read.ts:79-214 — spec 03 §4
pub fn researcher_pdf_tool_decls() -> Vec<ToolDecl> {
    vec![
        web_fetch_pdf(),
        research_pdf_info(),
        research_pdf_extract(),
        research_pdf_search(),
    ]
}

/// `src/agent/tools/jobs.ts`.
fn demo() -> ToolDecl {
    decl(
        "demo",
        "Dispatch a background sub-agent that BUILDS and headlessly TESTS an interactive teaching instrument — a single-file HTML demo (parameter sweep, simulation, animation, sampling) rendered live in the lesson. Use it when the concept is DYNAMIC: something to sweep, animate, or sample is better experienced than described. The call is ASYNC and fire-and-forget — it resolves immediately and your turn continues; the tested demo arrives later as a new message. Write a precise brief: concept, controls, interactions, style.",
        object([
            (
                "title",
                string("Short title for the demo card, e.g. 'Damped harmonic oscillator'."),
                true,
            ),
            (
                "brief",
                string(
                    "Precise brief for the builder: the concept, the parameters/controls and what each does, the interactions, and the visual style. The builder sees NOTHING else of the lesson — include everything it needs, including necessary formulas and constants.",
                ),
                true,
            ),
        ]),
    )
}

/// `src/agent/tools/jobs.ts`.
fn visual() -> ToolDecl {
    let pdf_page = object([
        (
            "path",
            non_empty_string(
                "Path to the learner's PDF (relative or absolute), exactly as they gave it.",
            ),
            true,
        ),
        (
            "page",
            integer(1, "The 1-based page that holds the figure."),
            true,
        ),
    ]);
    decl(
        "visual",
        "Dispatch a background sub-agent that hand-authors ONE precise SVG figure, renders it, LOOKS at the render, and iterates until correct. Use it for exact spatial pictures auto-layout diagrams can't do: coordinate geometry, number lines, vectors, function plots, physical layouts. For flows/relations/taxonomies write mermaid inline instead. Pass `image` (a learner image file) to have the maker annotate that picture — arrows, outlines, labels — instead. Pass `pdf` ({ path, page }) to annotate a figure on one page of a learner's PDF: the maker crops it from that page itself; name the exact page and describe the figure in the brief so the maker can find it. Local image and PDF paths follow File access settings; use ls to discover allowed folders. The call is ASYNC and fire-and-forget — it resolves immediately and your turn continues; the verified figure arrives later as a new message.",
        object([
            (
                "brief",
                string(
                    "Precise brief for ONE static figure: exactly what it must show — coordinates, labels, proportions, orientation. The maker sees NOTHING else of the lesson; a wrong or vague brief produces a wrong figure. With an image: which features to mark and what each label says.",
                ),
                true,
            ),
            (
                "image",
                string(
                    "Path to one of the learner's image files (jpg, png, gif, webp, bmp) to annotate — the maker draws on top of it instead of drawing from scratch.",
                ),
                false,
            ),
            (
                "pdf",
                described(
                    pdf_page,
                    "A figure on one page of the learner's PDF (lecture slides, a textbook chapter) to annotate — the maker crops it from that page and draws on the crop. Never together with image.",
                ),
                false,
            ),
        ]),
    )
}

/// `src/agent/tools/jobs.ts`.
fn pdf() -> ToolDecl {
    decl(
        "pdf",
        "Dispatch a background sub-agent that READS a learner-provided PDF on your behalf (triage, targeted extraction, visual page reading for equations and diagrams) and returns a brief with page citations. Use it when the learner gives you a PDF path and you need its CONTENT for the lesson. The call is ASYNC and fire-and-forget — it resolves immediately and your turn continues; the brief arrives later as a new message. For quick looks at plain text or image files, use the read tool directly instead of dispatching. Local PDF paths follow File access settings; use ls to discover allowed folders.",
        object([
            (
                "path",
                string(
                    "Path to the learner's PDF (relative or absolute), exactly as they gave it.",
                ),
                true,
            ),
            (
                "question",
                string(
                    "What you need from the document — the specific content, explanation, or answer to extract and brief. The reader sees NOTHING else of the lesson.",
                ),
                true,
            ),
        ]),
    )
}

/// `src/agent/tools/show-image.ts` (`createShowImageTool`, :29-35): the
/// visual-annotation sentence joins only when `can_annotate` (teacher);
/// practice carries `canAnnotate: false` and omits it (practice.ts:221).
fn show_image(can_annotate: bool) -> ToolDecl {
    let mut description =
        "Show one of the learner's image files (jpg, png, gif, webp, bmp) in the lesson as-is, with an optional caption. Instant. The result only confirms what was shown — the image is not sent back to you; use read to look at it. ".to_string();
    if can_annotate {
        description.push_str("To draw marks on the image, call visual with its path instead. Visual results display automatically: do not repeat a newly delivered result. ");
    }
    description.push_str("Show a picture again only when resurfacing it meaningfully helps the current explanation. Local paths follow File access settings; use ls to discover allowed folders.");
    decl(
        "show_image",
        description,
        object([
            (
                "path",
                non_empty_string("Path to the learner's image file (relative or absolute)"),
                true,
            ),
            (
                "caption",
                string("One short line shown under the image"),
                false,
            ),
        ]),
    )
}

/// `src/agent/tools/graph.ts`.
fn list_sessions() -> ToolDecl {
    decl(
        "list_sessions",
        "List the sessions of the learner's persistent knowledge graph — every chat or imported-notes file that ever contributed a proposition, most recent first. The map is organized into birth-session clusters (propositions grouped by the session they were first learned in), and session names are those clusters' labels. Each line: the session's name, kind (chat/file), how many propositions were born in it, its dates, and its id — use that id with list_propositions. Reading this first shows what he has already covered and when, before you probe anything.",
        object([]),
    )
}

/// `src/agent/tools/graph.ts`.
fn list_propositions() -> ToolDecl {
    decl(
        "list_propositions",
        "List the propositions BORN in one knowledge-graph session — what was covered there. Names only — no statement text, no session contents (owner ruling 2026-09-23: the map's ORGANIZATION is your business, its prose is not).",
        object([(
            "session",
            non_empty_string(
                "The session's id exactly as list_sessions reported it (a chat id or a notes source id)",
            ),
            true,
        )]),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Pins every definition, including the ones not sent to the model yet.
    // parity: learnharness/src/agent/tools.ts:286 — spec 02
    #[test]
    fn full_registry_matches_the_ts_dump() {
        let fixture: Value =
            serde_json::from_str(include_str!("../tests/fixtures/tool-decls.json")).unwrap();
        for case in fixture["cases"].as_array().unwrap() {
            let kind = match case["kind"].as_str().unwrap() {
                "prober" => AgentKind::Prober,
                "teacher" => AgentKind::Teacher,
                _ => AgentKind::Practice,
            };
            let settings = ToolSettings {
                explain: case["explain"] == true,
                claude_family: case["claudeFamily"] == true,
                ..Default::default()
            };
            let actual = registry(kind, &settings);
            let names: Vec<&str> = actual.iter().map(|d| d.name.as_str()).collect();
            assert_eq!(json!(names), case["tools"], "{case}");
            for d in &actual {
                // The practice `show_image` carries the canAnnotate=false
                // description, pinned under its own fixture key.
                let def_key = if kind == AgentKind::Practice && d.name == "show_image" {
                    "show_image_practice"
                } else {
                    d.name.as_str()
                };
                // String comparison: key order is part of the wire format.
                assert_eq!(
                    serde_json::to_string(d).unwrap(),
                    fixture["defs"][def_key].to_string(),
                    "{}",
                    d.name
                );
            }
        }
    }
}
