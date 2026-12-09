//! The extraction pipeline's model-facing surface: the extractor/auditor
//! system prompts, the `submit_findings`/`submit_review` tool declarations,
//! the weak-model stringified-array heal, the submit-seam fills, and the
//! submit-seam validators.
//!
//! TS: `src/agent/subagents/extraction.ts` (prompts :390-461, schemas
//! :149-262, fills :282-304, validators :315-350) and
//! `src/agent/subagents/submit-agent.ts` (heal :32-46). Spec 04 §2.7.
//! Prompt bytes and problem strings are verbatim — pinned by the tests
//! below and by TS's own prompt-pin tests.

use std::collections::HashSet;

use lh_core::graph::{AuditVerdicts, IdentityLink, SessionFindings};
use lh_pi_protocol::ToolDecl;
use serde_json::{json, Map, Value};

// ─── prompts (verbatim) ─────────────────────────────────────────────────────

/// parity: learnharness/src/agent/subagents/extraction.ts:390-391 — spec 04 §2.7
pub const SESSION_MESSAGE_ID_RULE: &str =
    "For each new proposition, copy the message ID of the passage that most directly states or explains it into messageId.";

/// parity: extraction.ts:393-396
pub const SESSION_PREAMBLE: &str = "You are the extraction stage of a learning application. You read one stretch of a source — a teaching session, rendered as the teacher's prose in reading order — and report what it teaches as findings for the learner's global knowledge graph, building on everything already extracted from this source.";

/// parity: extraction.ts:398-401
pub const NOTES_PREAMBLE: &str = "You are the extraction stage of a learning application. You read one stretch of a source — the author's personal notes, rendered in reading order — and report what it teaches as findings for the learner's global knowledge graph, building on everything already extracted from this source.";

/// parity: extraction.ts:407-412 (`EXTRACTION_CORE.entailment`)
pub const EXTRACTION_ENTAILMENT: &str = "Each chain is premises that JOINTLY entail a conclusion. Entailment is the only link that earns a\nchain — where the real connection is historical or narrative (who argued what, how a debate or\nexposition unfolds), there is no chain; keep the pieces as bare ideas or drop them. The direction of\nthe graph is upward: foundational ideas at the bottom, derived ideas above them, each chain showing\nhow its conclusion follows from what is more established — do not submit connections that carry no\nderivation.";

/// parity: extraction.ts:413-415 (`EXTRACTION_CORE.knowledge`)
pub const EXTRACTION_KNOWLEDGE: &str = "The graph holds TRUE ideas about the world, nothing else — never anything about the learner, the\nteacher, or this reading: not \"the learner understands X\" but X. A misconception enters as its TRUE\ncorrection. Each statement is one self-contained idea at full precision.";

/// parity: extraction.ts:416-419 (`EXTRACTION_CORE.standalone`; note the
/// `stand\nalone` line split, verbatim from TS).
pub const EXTRACTION_STANDALONE: &str = "Every idea must stand\nalone for a reader who never saw this source: names and statements may not lean on the source's own\nscaffolding (claim numbering, axiom tags, arc labels); a claim that only matters as part of how this\ndocument is organized is not knowledge — drop it.";

/// parity: extraction.ts:420-423 (`EXTRACTION_CORE.continuation`)
pub const EXTRACTION_CONTINUATION: &str = "When the prompt carries THE GRAPH SO FAR, you are continuing a source already partly extracted: build\non it. Reference an existing idea by its id (\"n_…\") instead of restating it, and prefer chains that\nlean on established conclusions as premises — derive new material from what is already derived. Do\nnot re-derive a conclusion the graph already holds unless the route is genuinely different.";

/// parity: extraction.ts:424-430 (`EXTRACTION_CORE.submission`)
pub const EXTRACTION_SUBMISSION: &str = "SUBMIT with one submit_findings call: every NEW core idea with a short name and a precise statement,\nand every chain as premises + conclusion. A chain's premises and conclusion may be ids from this\nsubmission OR existing ids from THE GRAPH SO FAR, verbatim. Premises within one chain are used\nTOGETHER — independent arguments for the same conclusion are separate chains. A conclusion may\nreappear, by id, as a premise of later chains. A bare idea that no argument uses rides the\npropositions list alone. Include every field even when empty — \"chains\": [] when the source makes no\narguments. The tool's field descriptions carry the details.";

/// parity: extraction.ts:441-443 (the session goal)
pub const SESSION_GOAL: &str = "THE GOAL: uncover the source's CORE IDEAS and show how everything derives from the foundations. The\nsource teaches by arguing — ideas worked out from other ideas, down to a foundation the rest stands on.\nYour deliverable is twofold: the core ideas themselves, and the chains of reasoning that derive them.";

/// parity: extraction.ts:444-446 (the session selection)
pub const SESSION_SELECTION: &str = "Extract the load-bearing ideas of the subject — what a reference on it would teach — not the full run\nof the discourse. An idea earns its place only when the source's arguments run through it — examples,\nnotation glosses, and restatements that no argument needs are not core ideas.";

/// parity: extraction.ts:451-454 (the notes goal; `learner’s` carries U+2019).
pub const NOTES_GOAL: &str = "THE GOAL: bring the knowledge in these notes into the learner’s knowledge graph. Notes may contain\ndefinitions, formulas, facts, arguments, or outlines without forming a complete lesson. Report the\nsubstantive ideas and the reasoning the notes support. A useful representation of this material is\nthe deliverable, not a reconstruction of the subject from its foundations.";

/// parity: extraction.ts:455-460 (the notes selection)
pub const NOTES_SELECTION: &str = "Keep the meaningful definitions, formulas, claims, and explanations, including ideas that have no\nderivation. Use chains for reasoning the notes give, including direct inferences from their stated\nrelationships. A sketch need not spell out every intermediate step, but a topic outline or component\ndependency alone is not a derivation. Where the notes just state an idea, record it as a proposition\nrather than constructing an argument for it. Select enough detail to preserve the knowledge, without\nexpanding the note into a full treatment of the subject.";

/// The shared join law. parity: extraction.ts:433-435 —
/// `${preamble}\n\n${goal}\n${entailment}\n\n${knowledge}\n\n${selection} ${standalone}\n\n${continuation}\n\n${submission}`
/// (goal→entailment joins with ONE `\n`; selection→standalone with ONE space).
fn compose_extraction_instructions(preamble: &str, goal: &str, selection: &str) -> String {
    format!(
        "{preamble}\n\n{goal}\n{EXTRACTION_ENTAILMENT}\n\n{EXTRACTION_KNOWLEDGE}\n\n{selection} {EXTRACTION_STANDALONE}\n\n{EXTRACTION_CONTINUATION}\n\n{EXTRACTION_SUBMISSION}"
    )
}

/// The session-door extractor instructions: the composed core plus the
/// message-id rule appended with `\n\n`.
/// parity: extraction.ts:439-447 (`EXTRACTOR_INSTRUCTIONS`)
pub fn compose_session_instructions() -> String {
    format!(
        "{}\n\n{}",
        compose_extraction_instructions(SESSION_PREAMBLE, SESSION_GOAL, SESSION_SELECTION),
        SESSION_MESSAGE_ID_RULE
    )
}

/// The notes-door extractor instructions (no message-id rule — notes have
/// no passages). parity: extraction.ts:449-461 (`NOTES_EXTRACTOR_INSTRUCTIONS`)
pub fn compose_notes_instructions() -> String {
    compose_extraction_instructions(NOTES_PREAMBLE, NOTES_GOAL, NOTES_SELECTION)
}

// ─── tool declarations (TypeBox-shaped schemas, verbatim descriptions) ──────
// parity: extraction.ts:149-262 — spec 04 §2.7. Key order follows TypeBox's
// JSON output, as in `decls.rs`.

fn described_string(description: &str) -> Value {
    json!({"type": "string", "description": description})
}

/// `Type.Object` schema: `required` (property order) omitted when empty.
fn object_schema(properties: &[(&str, Value, bool)]) -> Value {
    let mut required = Vec::new();
    let mut map = Map::new();
    for (name, schema, is_required) in properties {
        if *is_required {
            required.push(Value::from(*name));
        }
        map.insert((*name).to_string(), schema.clone());
    }
    let mut out = Map::new();
    out.insert("type".into(), "object".into());
    if !required.is_empty() {
        out.insert("required".into(), required.into());
    }
    out.insert("properties".into(), map.into());
    out.into()
}

fn decl(name: &str, description: &str, parameters: Value) -> ToolDecl {
    ToolDecl {
        name: name.into(),
        label: name.into(),
        description: description.into(),
        parameters,
        execution_mode: None,
    }
}

/// parity: extraction.ts:150 (`propositionProps.id`)
const PROP_ID_DESC: &str = "Local id: \"p1\", \"p2\", … — referenced by chains in this call.";
/// parity: extraction.ts:151-156 (`propositionProps.name`)
const PROP_NAME_DESC: &str = "A very short label — established terminology, the term the discipline itself uses, a glossary headword a textbook would print ('Will to power', 'Divine command theory'). Not a sentence, needn't be unique or self-contained: this becomes the node's global label in the graph.";
/// parity: extraction.ts:157-162 (`propositionProps.statement`)
const PROP_STATEMENT_DESC: &str = "One true, self-contained, world-facing core idea at full precision. Never about the learner, the teacher, or the reading: not \"the learner understands X\" but \"X\". A misconception enters as its TRUE correction.";
/// parity: extraction.ts:164-166 (`propositionProps.aliases`)
const PROP_ALIASES_DESC: &str =
    "Verbatim phrasings the source used for the same proposition, if any.";
/// parity: extraction.ts:219-223 (`sessionPropositionProps.messageId`)
const PROP_MESSAGE_ID_DESC: &str = "The message id of the ONE passage in this stretch that most directly states or explains this proposition — copy it EXACTLY from that passage's \"TEACHER [id]\" label.";
/// parity: extraction.ts:195-197 (`propositionsDescription`)
const PROPOSITIONS_DESC: &str = "Only the NEW core ideas this stretch contributes — ideas the prompt's THE GRAPH SO FAR already holds are referenced by id in chains, never restated here.";
/// parity: extraction.ts:198-201 (`chainsDescription`)
const CHAINS_DESC: &str = "Every argument this stretch makes — including arguments that join new ideas to established ones; conclusions reusable by id as premises of later chains; bare ideas (no argument) ride the propositions list alone; pass [] when none — never omit the field.";

fn proposition_schema(session: bool) -> Value {
    let mut props: Vec<(&str, Value, bool)> = vec![
        ("id", described_string(PROP_ID_DESC), true),
        ("name", described_string(PROP_NAME_DESC), true),
        ("statement", described_string(PROP_STATEMENT_DESC), true),
        (
            "aliases",
            json!({"type": "array", "items": {"type": "string"}, "description": PROP_ALIASES_DESC}),
            false,
        ),
    ];
    if session {
        props.push(("messageId", described_string(PROP_MESSAGE_ID_DESC), true));
    }
    object_schema(&props)
}

/// parity: extraction.ts:174-179 (`endpoint(role)`)
fn endpoint_schema(role: &str) -> Value {
    described_string(&format!(
        "The id this {role} — EITHER an existing graph idea id from THE GRAPH SO FAR in the prompt, verbatim (\"n_…\"), OR the local id of a proposition in this submission (\"p1\", …)."
    ))
}

fn chain_schema() -> Value {
    object_schema(&[
        (
            "premises",
            json!({
                "type": "array",
                "items": endpoint_schema("premise uses"),
                "minItems": 1,
                "description": "Premise ids used TOGETHER: they jointly entail the conclusion; independent reasons are separate chains."
            }),
            true,
        ),
        ("conclusion", endpoint_schema("conclusion is"), true),
    ])
}

fn findings_parameters(session: bool) -> Value {
    object_schema(&[
        (
            "propositions",
            json!({"type": "array", "items": proposition_schema(session), "description": PROPOSITIONS_DESC}),
            true,
        ),
        (
            "chains",
            json!({"type": "array", "items": chain_schema(), "description": CHAINS_DESC}),
            true,
        ),
    ])
}

/// The session-door `submit_findings` declaration: every proposition MUST
/// carry its `messageId` passage anchor.
/// parity: extraction.ts:226-233, :513-514 — spec 04 §2.7
pub fn submit_findings_session_decl() -> ToolDecl {
    decl(
        "submit_findings",
        "Submit the session findings.",
        findings_parameters(true),
    )
}

/// The notes-door `submit_findings` declaration: the base shape, no
/// `messageId`. parity: extraction.ts:203-210, :545-546 — spec 04 §2.7
pub fn submit_findings_notes_decl() -> ToolDecl {
    decl(
        "submit_findings",
        "Submit the notes findings.",
        findings_parameters(false),
    )
}

/// The near-identical session/notes schema VALUES (for callers working at
/// the raw-schema seam). parity: extraction.ts:203-233
pub fn submit_findings_session_schema() -> Value {
    findings_parameters(true)
}

/// parity: extraction.ts:203-210
pub fn submit_findings_notes_schema() -> Value {
    findings_parameters(false)
}

/// The auditor's `submit_review` declaration (F2c carries the loop; the
/// schema lands now so the wire shape is pinned once).
/// parity: extraction.ts:251-262, :603 — spec 04 §2.8
pub fn submit_review_decl() -> ToolDecl {
    let link = object_schema(&[
        (
            "id",
            described_string("The proposition id from the findings (\"p1\", …)."),
            true,
        ),
        (
            "linkTo",
            described_string("The id of the EXISTING graph node this proposition IS — your identity verdict. EQUIVALENCE BIAS (2026-09-27): paraphrases, rewordings, and compressions of the same claim MERGE; only genuinely distinct propositions stay apart."),
            true,
        ),
    ]);
    let parameters = object_schema(&[(
        "links",
        json!({
            "type": "array",
            "items": link,
            "description": "Identity verdicts — which findings propositions ARE existing graph nodes. A proposition absent from here = create a new node. Pass [] when none — never omit the field."
        }),
        true,
    )]);
    decl(
        "submit_review",
        "Submit the identity verdicts ONLY (links) — never the propositions themselves.",
        parameters,
    )
}

// ─── weak-model string heal ─────────────────────────────────────────────────

/// JS-whitespace trim for the heal/validator checks (JS `String.trim` set).
fn js_trim(s: &str) -> &str {
    s.trim_matches(|c: char| {
        matches!(
            c,
            '\t' | '\n' | '\u{b}' | '\u{c}' | '\r' | ' ' | '\u{a0}' | '\u{1680}' | '\u{2000}'
                ..='\u{200a}'
                    | '\u{2028}'
                    | '\u{2029}'
                    | '\u{202f}'
                    | '\u{205f}'
                    | '\u{3000}'
                    | '\u{feff}'
        )
    })
}

/// Heal only the `propositions`/`chains` keys when they arrive as ONE JSON
/// string that parses to an array; anything else passes through untouched
/// (a stringified `links` is NOT healed here — the auditor's seam is F2c).
/// parity: learnharness/src/agent/subagents/submit-agent.ts:32-46 — spec 04 §2.7
pub fn heal_stringified_arrays(args: &Value) -> Value {
    let Value::Object(map) = args else {
        return args.clone();
    };
    let mut out = map.clone();
    for key in ["propositions", "chains"] {
        let Some(Value::String(raw)) = out.get(key) else {
            continue;
        };
        if js_trim(raw).is_empty() {
            continue;
        }
        if let Ok(parsed) = serde_json::from_str::<Value>(raw) {
            if parsed.is_array() {
                out.insert(key.to_string(), parsed);
            }
        }
        // Not a clean stringify (e.g. truncated): leave for validation.
    }
    Value::Object(out)
}

// ─── submit-seam fills (on the wire value, before typed parsing) ───────────

/// `aliases ?? []` per proposition; everything else spreads through.
/// parity: extraction.ts:282-289 (`fillFindings`) — spec 04 §2.7
pub fn fill_findings(args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(props) = out.get_mut("propositions").and_then(Value::as_array_mut) {
        for p in props.iter_mut() {
            if let Some(obj) = p.as_object_mut() {
                obj.entry("aliases".to_string())
                    .or_insert_with(|| Value::Array(vec![]));
            }
        }
    }
    out
}

/// The notes fill: `fillFindings` PLUS stripping a stray `messageId` so
/// notes provenance stays chat-level (the file is the anchor).
/// parity: extraction.ts:295-310 (`fillNotesFindings`)
pub fn fill_notes_findings(args: &Value) -> Value {
    let mut out = args.clone();
    if let Some(props) = out.get_mut("propositions").and_then(Value::as_array_mut) {
        for p in props.iter_mut() {
            if let Some(obj) = p.as_object_mut() {
                obj.shift_remove("messageId");
            }
        }
    }
    fill_findings(&out)
}

/// The auditor fill (identity placeholder for F2c: the links ride through,
/// malformed entries drop — TS's `fillAudit` is the same identity).
/// parity: extraction.ts:368-372 (`fillAudit`)
pub fn fill_audit(args: &Value) -> AuditVerdicts {
    let links = args
        .get("links")
        .and_then(Value::as_array)
        .map(|items| {
            items
                .iter()
                .filter_map(|item| {
                    Some(IdentityLink {
                        id: item.get("id")?.as_str()?.to_string(),
                        link_to: item.get("linkTo")?.as_str()?.to_string(),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    AuditVerdicts { links }
}

// ─── validators (exact TS problem strings) ──────────────────────────────────

/// The session anchor law: a proposition's `messageId` must trim non-empty
/// AND the UNTRIMMED id must be a passage of the current batch.
/// parity: extraction.ts:340-350 (`validateSessionAnchors`) — spec 04 §2.7
pub fn validate_session_anchors(
    findings: &SessionFindings,
    batch_ids: &HashSet<String>,
) -> Option<String> {
    for p in &findings.propositions {
        let message_id = p.message_id.as_deref().unwrap_or_default();
        if js_trim(message_id).is_empty() {
            return Some(format!(
                "propositions: \"{}\" is missing its messageId — copy the message id from the brackets of the passage (TEACHER [id]) that most directly states or explains it.",
                p.id
            ));
        }
        if !batch_ids.contains(message_id) {
            return Some(format!(
                "propositions: \"{}\" names messageId \"{}\", which is not a passage of THIS stretch — copy the id from the brackets of one of this stretch's own TEACHER [id] passages.",
                p.id, message_id
            ));
        }
    }
    None
}

/// The chain laws over the MIXED namespace (submitted local ids ∪ existing
/// graph ids). Order per chain: non-empty premises → first unknown endpoint
/// in `[...premises, conclusion]` order → self-premise. Duplicate chains
/// are NOT errors (they dedupe silently at the merge).
/// parity: extraction.ts:315-330 (`validateFindingsChains`) — spec 04 §2.7
pub fn validate_findings_chains(
    findings: &SessionFindings,
    existing_ids: &HashSet<String>,
) -> Option<String> {
    let ids: HashSet<&str> = findings
        .propositions
        .iter()
        .map(|p| p.id.as_str())
        .collect();
    for chain in &findings.chains {
        if chain.premises.is_empty() {
            return Some(
                "chains: premises must name at least one proposition — a proposition with no argument stays in the propositions list alone."
                    .to_string(),
            );
        }
        let unknown = chain
            .premises
            .iter()
            .chain(std::iter::once(&chain.conclusion))
            .find(|id| !ids.contains(id.as_str()) && !existing_ids.contains(*id));
        if let Some(unknown) = unknown {
            return Some(format!(
                "chains: \"{unknown}\" is neither a submitted proposition id nor an existing idea id from THE GRAPH SO FAR — every premise and conclusion must resolve."
            ));
        }
        if chain.premises.contains(&chain.conclusion) {
            return Some("chains: a conclusion cannot be its own premise.".to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use lh_core::graph::{ExtractedChain, ExtractedProposition};

    fn prop(id: &str, message_id: Option<&str>) -> ExtractedProposition {
        ExtractedProposition {
            id: id.into(),
            name: format!("name-{id}"),
            statement: format!("statement of {id}"),
            aliases: vec![],
            message_id: message_id.map(str::to_string),
        }
    }

    fn chain(premises: &[&str], conclusion: &str) -> ExtractedChain {
        ExtractedChain {
            premises: premises.iter().map(|p| p.to_string()).collect(),
            conclusion: conclusion.into(),
        }
    }

    // parity: extraction.ts:433-461 — prompt join laws + verbatim sections.
    #[test]
    fn composed_instructions_match_the_ts_template_joins() {
        let session = compose_session_instructions();
        let expected = format!(
            "{SESSION_PREAMBLE}\n\n{SESSION_GOAL}\n{EXTRACTION_ENTAILMENT}\n\n{EXTRACTION_KNOWLEDGE}\n\n{SESSION_SELECTION} {EXTRACTION_STANDALONE}\n\n{EXTRACTION_CONTINUATION}\n\n{EXTRACTION_SUBMISSION}\n\n{SESSION_MESSAGE_ID_RULE}"
        );
        assert_eq!(session, expected);
        // The two non-obvious joins pinned independently of the consts above:
        // goal→entailment with ONE newline, selection→standalone with ONE space.
        assert!(session.contains(&format!("{SESSION_GOAL}\n{EXTRACTION_ENTAILMENT}")));
        assert!(session.contains(&format!("{SESSION_SELECTION} {EXTRACTION_STANDALONE}")));
        assert!(session.ends_with(SESSION_MESSAGE_ID_RULE));
        // Verbatim fragments (the `stand\nalone` split is TS's own).
        assert!(session.contains("Every idea must stand\nalone for a reader"));
        assert!(session.contains("When the prompt carries THE GRAPH SO FAR"));
        assert!(session.contains("SUBMIT with one submit_findings call"));

        let notes = compose_notes_instructions();
        assert_eq!(
            notes,
            format!(
                "{NOTES_PREAMBLE}\n\n{NOTES_GOAL}\n{EXTRACTION_ENTAILMENT}\n\n{EXTRACTION_KNOWLEDGE}\n\n{NOTES_SELECTION} {EXTRACTION_STANDALONE}\n\n{EXTRACTION_CONTINUATION}\n\n{EXTRACTION_SUBMISSION}"
            )
        );
        // Notes goal carries U+2019 in `learner’s` (extraction.ts:451).
        assert!(notes.contains("into the learner\u{2019}s knowledge graph"));
        assert!(!notes.contains(SESSION_MESSAGE_ID_RULE));
    }

    // parity: extraction.ts:340-350 — anchor law, incl. the untrimmed-id rule.
    #[test]
    fn session_anchors_require_trim_nonempty_and_exact_batch_membership() {
        let batch: HashSet<String> = ["t1".to_string(), "t2".to_string()].into_iter().collect();
        let ok = SessionFindings {
            propositions: vec![prop("p1", Some("t1"))],
            chains: vec![],
        };
        assert_eq!(validate_session_anchors(&ok, &batch), None);

        // Whitespace-only (and absent) anchors read as missing.
        for mid in [Some("  "), Some(""), None] {
            let bad = SessionFindings {
                propositions: vec![prop("p1", mid)],
                chains: vec![],
            };
            assert_eq!(
                validate_session_anchors(&bad, &batch),
                Some("propositions: \"p1\" is missing its messageId — copy the message id from the brackets of the passage (TEACHER [id]) that most directly states or explains it.".into()),
                "mid={mid:?}"
            );
        }

        // An UNTRIMMED id that trims to a batch id is still refused (the
        // exact string names the untrimmed value).
        let padded = SessionFindings {
            propositions: vec![prop("p1", Some(" t1"))],
            chains: vec![],
        };
        assert_eq!(
            validate_session_anchors(&padded, &batch),
            Some("propositions: \"p1\" names messageId \" t1\", which is not a passage of THIS stretch — copy the id from the brackets of one of this stretch's own TEACHER [id] passages.".into())
        );

        // First offending proposition wins, in findings order.
        let two = SessionFindings {
            propositions: vec![prop("p1", Some("t1")), prop("p2", Some("elsewhere"))],
            chains: vec![],
        };
        let problem = validate_session_anchors(&two, &batch).expect("problem");
        assert!(problem.starts_with("propositions: \"p2\""), "{problem}");
    }

    // parity: extraction.ts:315-330 — chain laws and their order.
    #[test]
    fn chain_laws_check_premises_then_resolution_then_self_premise() {
        let existing: HashSet<String> = ["n_existing".to_string()].into_iter().collect();
        let with = |chains: Vec<ExtractedChain>| SessionFindings {
            propositions: vec![prop("p1", None), prop("p2", None)],
            chains,
        };

        // Empty premises.
        assert_eq!(
            validate_findings_chains(&with(vec![chain(&[], "p2")]), &existing),
            Some("chains: premises must name at least one proposition — a proposition with no argument stays in the propositions list alone.".into())
        );

        // First unknown in [...premises, conclusion] order is named.
        assert_eq!(
            validate_findings_chains(&with(vec![chain(&["p1", "ghost1"], "ghost2")]), &existing),
            Some("chains: \"ghost1\" is neither a submitted proposition id nor an existing idea id from THE GRAPH SO FAR — every premise and conclusion must resolve.".into())
        );
        assert_eq!(
            validate_findings_chains(&with(vec![chain(&["n_existing"], "ghost2")]), &existing),
            Some("chains: \"ghost2\" is neither a submitted proposition id nor an existing idea id from THE GRAPH SO FAR — every premise and conclusion must resolve.".into())
        );

        // Self-premise is checked AFTER resolution: an unknown self-loop
        // names the unknown endpoint, not the self-premise law.
        assert_eq!(
            validate_findings_chains(&with(vec![chain(&["ghost"], "ghost")]), &existing),
            Some("chains: \"ghost\" is neither a submitted proposition id nor an existing idea id from THE GRAPH SO FAR — every premise and conclusion must resolve.".into())
        );
        assert_eq!(
            validate_findings_chains(&with(vec![chain(&["p1"], "p1")]), &existing),
            Some("chains: a conclusion cannot be its own premise.".into())
        );

        // Mixed namespace resolves; duplicate chains are silently fine.
        let ok = with(vec![
            chain(&["p1", "n_existing"], "p2"),
            chain(&["p1", "n_existing"], "p2"),
        ]);
        assert_eq!(validate_findings_chains(&ok, &existing), None);
    }

    // parity: submit-agent.ts:32-46 — heal only propositions/chains strings
    // that parse to arrays.
    #[test]
    fn heal_stringified_arrays_only_heals_propositions_and_chains() {
        let args = json!({
            "propositions": "[{\"id\":\"p1\"}]",
            "chains": "[{\"premises\":[\"p1\"],\"conclusion\":\"p2\"}]",
            "links": "[{\"id\":\"p1\"}]"
        });
        let healed = heal_stringified_arrays(&args);
        assert_eq!(healed["propositions"], json!([{"id": "p1"}]));
        assert_eq!(
            healed["chains"],
            json!([{"premises": ["p1"], "conclusion": "p2"}])
        );
        // `links` is NOT healed at this seam (submit-agent.ts:35).
        assert_eq!(healed["links"], json!("[{\"id\":\"p1\"}]"));

        // Non-array parses, blanks, and invalid JSON pass through untouched.
        for raw in ["{\"a\":1}", "  ", "[truncated", "\"str\""] {
            let args = json!({"propositions": raw});
            assert_eq!(heal_stringified_arrays(&args), args, "raw={raw:?}");
        }
        // Non-object args pass through.
        for args in [json!(["x"]), json!("s"), Value::Null, json!(3)] {
            assert_eq!(heal_stringified_arrays(&args), args);
        }
        // Already-native arrays are untouched.
        let args = json!({"propositions": [{"id": "p1"}]});
        assert_eq!(heal_stringified_arrays(&args), args);
    }

    // parity: extraction.ts:282-310 — fills.
    #[test]
    fn fills_add_aliases_and_strip_notes_message_ids() {
        let args = json!({
            "propositions": [
                {"id": "p1", "name": "A", "statement": "a", "messageId": "t1"},
                {"id": "p2", "name": "B", "statement": "b", "aliases": ["bee"]}
            ],
            "chains": []
        });
        let filled = fill_findings(&args);
        assert_eq!(filled["propositions"][0]["aliases"], json!([]));
        assert_eq!(filled["propositions"][1]["aliases"], json!(["bee"]));
        assert_eq!(filled["propositions"][0]["messageId"], json!("t1"));

        let notes = fill_notes_findings(&args);
        assert!(
            notes["propositions"][0].get("messageId").is_none(),
            "stray messageId stripped: {notes}"
        );
        assert_eq!(notes["propositions"][0]["aliases"], json!([]));

        // Non-object propositions entries and missing keys are left alone.
        let odd = json!({"propositions": ["nope"]});
        assert_eq!(fill_findings(&odd), odd);
    }

    // parity: extraction.ts:149-262 — declaration shapes.
    #[test]
    fn submit_declarations_carry_the_required_fields() {
        let session = submit_findings_session_decl();
        assert_eq!(session.name, "submit_findings");
        assert_eq!(session.description, "Submit the session findings.");
        let required = session.parameters["required"].as_array().unwrap();
        assert_eq!(required, &vec![json!("propositions"), json!("chains")]);
        let props = &session.parameters["properties"]["propositions"]["items"];
        assert_eq!(
            props["required"],
            json!(["id", "name", "statement", "messageId"]),
            "session door: messageId required per proposition"
        );

        let notes = submit_findings_notes_decl();
        assert_eq!(notes.description, "Submit the notes findings.");
        let nprops = &notes.parameters["properties"]["propositions"]["items"];
        assert_eq!(nprops["required"], json!(["id", "name", "statement"]));
        assert!(nprops["properties"].get("messageId").is_none());

        let review = submit_review_decl();
        assert_eq!(review.name, "submit_review");
        assert_eq!(review.parameters["required"], json!(["links"]));
        assert_eq!(
            review.parameters["properties"]["links"]["items"]["required"],
            json!(["id", "linkTo"])
        );
    }
}
