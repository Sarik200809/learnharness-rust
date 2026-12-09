//! Per-turn plugin contributions: the snapshot a loaded plugin hands to
//! one native agent turn (instructions + native tools).
//! TS: `PluginAgentContributions` (`src/server/plugin-host.ts:74`),
//! built by `agentContributions` (`src/server/plugin-host.ts:607-712`);
//! registration contracts `PluginInstructions` / `PluginTools`
//! (`src/core/plugins.ts:123-138`). Spec 05 §2.4, §2.5.
//!
//! P1b scope: instructions and generic tools only. P2a adds the
//! synthesized question/problem descriptors (types + host-built
//! parameter schemas; turn wiring is P2b) and the JSON-Schema
//! prepare/check substrate. Native plugins
//! register their tools once at activation (factory-at-activate model);
//! TS runs fresh per-turn factories — a documented structural
//! deviation candidate for compile-time native plugins.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use lh_pi_protocol::{ToolDecl, ToolResult};
use serde_json::{json, Map, Value};

use crate::AgentKind;

/// Execute one plugin tool call (`toolCallId`, raw args) and produce the
/// Pi tool result. Mirrors the `execute` half of TS `AgentTool`
/// (plugin-host.ts:651-660 wraps it with the activation-live check).
pub type PluginToolExecute =
    Arc<dyn Fn(String, Value) -> Pin<Box<dyn Future<Output = ToolResult> + Send>> + Send + Sync>;

/// One native plugin tool admitted into a turn snapshot: its wire
/// declaration plus its executor.
#[derive(Clone)]
pub struct PluginToolContribution {
    pub decl: ToolDecl,
    pub execute: PluginToolExecute,
}

impl std::fmt::Debug for PluginToolContribution {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginToolContribution")
            .field("name", &self.decl.name)
            .finish_non_exhaustive()
    }
}

impl PluginToolContribution {
    pub fn new(decl: ToolDecl, execute: PluginToolExecute) -> Self {
        Self { decl, execute }
    }
}

/// One turn's admitted plugin loadout for one agent kind: instruction
/// texts in plugin-id order, then tools in admission order, then the
/// synthesized question/problem descriptors (P2a types; P2b wires
/// their execution into turns).
/// TS: `PluginAgentContributions` (plugin-host.ts:74).
#[derive(Clone, Default)]
pub struct PluginContributions {
    pub instructions: Vec<String>,
    pub tools: Vec<PluginToolContribution>,
    pub questions: Vec<SynthesizedQuestionTool>,
    pub problems: Vec<SynthesizedProblemTool>,
}

impl std::fmt::Debug for PluginContributions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginContributions")
            .field("instructions", &self.instructions)
            .field(
                "tools",
                &self
                    .tools
                    .iter()
                    .map(|t| t.decl.name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field(
                "questions",
                &self
                    .questions
                    .iter()
                    .map(|t| t.tool_name.as_str())
                    .collect::<Vec<_>>(),
            )
            .field(
                "problems",
                &self
                    .problems
                    .iter()
                    .map(|t| t.tool_name.as_str())
                    .collect::<Vec<_>>(),
            )
            .finish()
    }
}

// ─── JSON-Schema substrate (P2a) ────────────────────────────────────────────
// parity: learnharness/src/core/plugin-validation.ts (validatePluginSchema
// :30-69, checkPluginSchema :84) over lh-core's subset validator
// (plugin-questions.ts:299-327 prepare, :383-385 schemaAccepts).

/// Validate a value against a JSON-Schema subset (see
/// `lh_core::plugin_questions::validate_against_schema` for the
/// supported keyword list and its documented limits). Errors read
/// `{path}: {message}`.
pub fn validate_against_schema(schema: &Value, value: &Value) -> Result<(), String> {
    lh_core::plugin_questions::validate_against_schema(schema, value)
}

/// Boolean verdict of [`validate_against_schema`]. TS:
/// `checkPluginSchema` (plugin-validation.ts:84).
pub fn check_plugin_schema(schema: &Value, value: &Value) -> bool {
    lh_core::plugin_questions::check_plugin_schema(schema, value)
}

const NATIVE_SCHEMA_TYPES: [&str; 13] = [
    "object",
    "array",
    "boolean",
    "integer",
    "number",
    "null",
    "string",
    "bigint",
    "constructor",
    "function",
    "symbol",
    "undefined",
    "void",
];
const NATIVE_SCHEMA_MAPS: [&str; 5] = [
    "properties",
    "patternProperties",
    "$defs",
    "definitions",
    "dependentSchemas",
];
const NATIVE_SCHEMA_LISTS: [&str; 4] = ["allOf", "anyOf", "oneOf", "prefixItems"];
const NATIVE_SCHEMA_NESTED: [&str; 11] = [
    "additionalProperties",
    "additionalItems",
    "unevaluatedProperties",
    "unevaluatedItems",
    "contains",
    "propertyNames",
    "not",
    "if",
    "then",
    "else",
    "contentSchema",
];
const NATIVE_SCHEMA_NUMERIC: [&str; 11] = [
    "minimum",
    "maximum",
    "multipleOf",
    "minLength",
    "maxLength",
    "minItems",
    "maxItems",
    "minProperties",
    "maxProperties",
    "minContains",
    "maxContains",
];
const NATIVE_SCHEMA_REFS: [&str; 3] = ["$ref", "$recursiveRef", "$dynamicRef"];

/// TS `validatePluginSchema` (plugin-validation.ts:30-69): reject
/// obviously malformed known keywords (`Malformed native schema at
/// $…`), then the schema is usable by the subset validator. Literal
/// data (`const`, `enum`, `default`, …) is never walked as schema.
pub fn validate_plugin_schema(schema: &Value) -> Result<(), String> {
    fn fail(location: &str) -> String {
        format!("Malformed native schema at {location}")
    }
    fn visit(value: &Value, location: &str) -> Result<(), String> {
        if value.is_boolean() {
            return Ok(());
        }
        let Some(obj) = value.as_object() else {
            return Err(fail(location));
        };
        let strings = |v: &Value| {
            v.as_array()
                .is_some_and(|items| items.iter().all(Value::is_string))
        };
        for (key, child) in obj {
            let at = format!("{location}.{key}");
            let ty = obj.get("type").and_then(Value::as_str);
            if key == "type" {
                let valid = |name: &Value| {
                    name.as_str()
                        .is_some_and(|s| NATIVE_SCHEMA_TYPES.contains(&s))
                };
                let ok = valid(child)
                    || child
                        .as_array()
                        .is_some_and(|items| !items.is_empty() && items.iter().all(valid));
                if !ok {
                    return Err(fail(&at));
                }
            } else if NATIVE_SCHEMA_MAPS.contains(&key.as_str())
                || key == "dependencies"
                || key == "dependentRequired"
            {
                let Some(map) = child.as_object() else {
                    return Err(fail(&at));
                };
                for (name, entry) in map {
                    if key == "dependentRequired" {
                        if !strings(entry) {
                            return Err(fail(&format!("{at}.{name}")));
                        }
                    } else if key == "dependencies" && strings(entry) {
                        continue;
                    } else {
                        visit(entry, &format!("{at}.{name}"))?;
                    }
                }
            } else if NATIVE_SCHEMA_LISTS.contains(&key.as_str())
                || (key == "items" && child.is_array())
                || (key == "parameters" && matches!(ty, Some("function" | "constructor")))
            {
                let Some(list) = child.as_array() else {
                    return Err(fail(&at));
                };
                for (i, entry) in list.iter().enumerate() {
                    visit(entry, &format!("{at}[{i}]"))?;
                }
            } else if NATIVE_SCHEMA_NESTED.contains(&key.as_str())
                || key == "items"
                || (key == "returnType" && ty == Some("function"))
                || (key == "instanceType" && ty == Some("constructor"))
            {
                visit(child, &at)?;
            } else if NATIVE_SCHEMA_REFS.contains(&key.as_str()) || key == "format" {
                if !child.is_string() {
                    return Err(fail(&at));
                }
            } else if key == "pattern" {
                if !child.is_string() {
                    return Err(fail(&at));
                }
            } else if key == "required" {
                if !child.is_boolean() && !strings(child) {
                    return Err(fail(&at));
                }
            } else if key == "enum" {
                if !child.is_array() {
                    return Err(fail(&at));
                }
            } else if key == "uniqueItems" {
                if !child.is_boolean() {
                    return Err(fail(&at));
                }
            } else if NATIVE_SCHEMA_NUMERIC.contains(&key.as_str()) {
                if !child.is_number() {
                    return Err(fail(&at));
                }
            } else if key == "exclusiveMinimum" || key == "exclusiveMaximum" {
                if !(child.is_boolean() || child.is_number()) {
                    return Err(fail(&at));
                }
            }
        }
        Ok(())
    }
    visit(schema, "$")
}

// ─── synthesized question/problem descriptors (P2a) ─────────────────────────
// parity: learnharness/src/core/plugin-questions.ts:29-42 +
// prepareDefinition :329-358 + buildParameters :365-381;
// plugin-problems.ts:37-48 + buildProblemParameters :133-139 over
// practiceProblemInputSchema (practice-problems.ts:4-25);
// agent/plugin-question-tools.ts:51-53 + agent/plugin-problem-tools.ts:21-24
// (decl construction). Execution wiring is P2b.

/// A synchronous refinement hook (TS `validateQuestion`/`validateAnswer`
/// return `undefined | string[]`; the Rust Err text is the single
/// problem string — P2b maps it into the validation result).
pub type SyncRefinementHook = Arc<dyn Fn(&Value) -> Result<(), String> + Send + Sync>;

/// An async grading/processing hook (TS `gradeAnswer` /
/// `processSubmission`): `Ok` value is the recorded grading/processing
/// JSON, `Err` text is the recorded error string.
pub type AsyncGradeHook = Arc<
    dyn Fn(&Value) -> Pin<Box<dyn Future<Output = Result<Value, String>> + Send>> + Send + Sync,
>;

/// TS `PluginQuestionVariant` (`plugin-questions.ts:10`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum QuestionVariant {
    Probe,
    Teach,
}

impl QuestionVariant {
    pub fn word(self) -> &'static str {
        match self {
            QuestionVariant::Probe => "probe",
            QuestionVariant::Teach => "teach",
        }
    }

    /// The agent kind this variant's tool belongs to (probe → prober,
    /// teach → teacher).
    pub fn agent_kind(self) -> AgentKind {
        match self {
            QuestionVariant::Probe => AgentKind::Prober,
            QuestionVariant::Teach => AgentKind::Teacher,
        }
    }
}

/// One variant's native tool registration. TS: the `probe`/`teach`
/// fields of `PluginQuestionTypeDefinition` (`plugin-questions.ts:37-38`),
/// and `tool` for problems (`plugin-problems.ts:42`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QuestionVariantTool {
    pub tool_name: String,
    pub description: String,
}

/// TS `PluginQuestionTypeDefinition` (`plugin-questions.ts:29-42`) as
/// the constructor input for [`build_synthesized_question_tool`].
#[derive(Clone)]
pub struct PluginQuestionTypeDef {
    pub id: String,
    pub label: String,
    pub contract_version: u64,
    pub incompatible_contract_versions: Vec<u64>,
    pub show_thinking: bool,
    pub question_schema: Value,
    pub answer_schema: Value,
    pub probe: Option<QuestionVariantTool>,
    pub teach: Option<QuestionVariantTool>,
    pub validate_question: Option<SyncRefinementHook>,
    pub validate_answer: Option<SyncRefinementHook>,
    pub grade_answer: Option<AsyncGradeHook>,
}

impl std::fmt::Debug for PluginQuestionTypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginQuestionTypeDef")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("contract_version", &self.contract_version)
            .finish_non_exhaustive()
    }
}

/// One synthesized native question tool: the host-built parameter
/// schema (payload rebased via the prepared question schema), the
/// prepared schemas themselves, and the refinement/grading hooks.
/// Types only this wave; P2b executes it inside turns.
#[derive(Clone)]
pub struct SynthesizedQuestionTool {
    pub plugin_id: String,
    pub type_id: String,
    pub contract_version: u64,
    pub variant: QuestionVariant,
    pub tool_name: String,
    pub decl: ToolDecl,
    pub show_thinking: bool,
    pub question_schema: Value,
    pub answer_schema: Value,
    pub validate_question: Option<SyncRefinementHook>,
    pub validate_answer: Option<SyncRefinementHook>,
    pub grade_answer: Option<AsyncGradeHook>,
}

impl std::fmt::Debug for SynthesizedQuestionTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SynthesizedQuestionTool")
            .field("plugin_id", &self.plugin_id)
            .field("type_id", &self.type_id)
            .field("variant", &self.variant.word())
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

fn local_type_id_ok(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 128
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

fn nonblank(s: &str) -> bool {
    !s.trim().is_empty()
}

/// TS `buildParameters` (`plugin-questions.ts:365-381`): the
/// host-built wrapper `{question, payload}` (probe) or
/// `{type, nodeId, question, payload}` (teach),
/// `additionalProperties: false`, payload `$ref`s rebased.
fn question_parameters(prepared_question_schema: &Value, variant: QuestionVariant) -> Value {
    let mut properties = Map::new();
    properties.insert(
        "question".into(),
        json!({"type": "string", "pattern": "\\S"}),
    );
    properties.insert(
        "payload".into(),
        lh_core::plugin_questions::rebase_schema_refs_for_payload(prepared_question_schema),
    );
    if variant == QuestionVariant::Teach {
        properties.insert(
            "type".into(),
            json!({"type": "string", "enum": ["predict", "check"]}),
        );
        properties.insert("nodeId".into(), json!({"type": "string", "pattern": "\\S"}));
    }
    let required: Vec<Value> = match variant {
        QuestionVariant::Teach => ["type", "nodeId", "question", "payload"]
            .iter()
            .map(|s| Value::String((*s).to_string()))
            .collect(),
        QuestionVariant::Probe => ["question", "payload"]
            .iter()
            .map(|s| Value::String((*s).to_string()))
            .collect(),
    };
    let mut parameters = Map::new();
    parameters.insert("type".into(), Value::String("object".to_string()));
    parameters.insert("additionalProperties".into(), Value::Bool(false));
    parameters.insert("properties".into(), Value::Object(properties));
    parameters.insert("required".into(), Value::Array(required));
    Value::Object(parameters)
}

/// Build one synthesized question tool for `variant`. TS mirrors:
/// `prepareDefinition` validation (`plugin-questions.ts:329-358`),
/// `parametersFor` (`:360-363`), and the decl at
/// `agent/plugin-question-tools.ts:51-53` (label = type label,
/// sequential execution).
pub fn build_synthesized_question_tool(
    plugin_id: &str,
    def: &PluginQuestionTypeDef,
    variant: QuestionVariant,
) -> Result<SynthesizedQuestionTool, String> {
    if !local_type_id_ok(&def.id) {
        return Err("Invalid plugin question type id".to_string());
    }
    if !nonblank(&def.label) || def.contract_version == 0 {
        return Err("Invalid plugin question label, contractVersion or showThinking".to_string());
    }
    if def
        .incompatible_contract_versions
        .iter()
        .any(|v| *v == 0 || *v == def.contract_version)
    {
        return Err("Invalid incompatibleContractVersions".to_string());
    }
    let spec = match variant {
        QuestionVariant::Probe => &def.probe,
        QuestionVariant::Teach => &def.teach,
    };
    let Some(spec) = spec else {
        return Err("Plugin question variant is not registered".to_string());
    };
    if !is_valid_plugin_tool_name(&spec.tool_name) || !nonblank(&spec.description) {
        return Err(format!("Invalid plugin question {} tool", variant.word()));
    }
    let question_schema =
        lh_core::plugin_questions::prepare_plugin_question_schema(&def.question_schema)?;
    let answer_schema =
        lh_core::plugin_questions::prepare_plugin_question_schema(&def.answer_schema)?;
    let parameters = question_parameters(&question_schema, variant);
    Ok(SynthesizedQuestionTool {
        plugin_id: plugin_id.to_string(),
        type_id: def.id.clone(),
        contract_version: def.contract_version,
        variant,
        tool_name: spec.tool_name.clone(),
        decl: ToolDecl {
            name: spec.tool_name.clone(),
            label: def.label.clone(),
            description: spec.description.clone(),
            parameters,
            execution_mode: Some("sequential".to_string()),
        },
        show_thinking: def.show_thinking,
        question_schema,
        answer_schema,
        validate_question: def.validate_question.clone(),
        validate_answer: def.validate_answer.clone(),
        grade_answer: def.grade_answer.clone(),
    })
}

/// TS `PluginProblemTypeDefinition` (`plugin-problems.ts:37-48`) as
/// the constructor input for [`build_synthesized_problem_tool`].
#[derive(Clone)]
pub struct PluginProblemTypeDef {
    pub id: String,
    pub label: String,
    pub contract_version: u64,
    pub incompatible_contract_versions: Vec<u64>,
    pub tool: QuestionVariantTool,
    pub problem_schema: Value,
    pub submission_schema: Value,
    pub validate_problem: Option<SyncRefinementHook>,
    pub validate_submission: Option<SyncRefinementHook>,
    pub process_submission: Option<AsyncGradeHook>,
}

impl std::fmt::Debug for PluginProblemTypeDef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PluginProblemTypeDef")
            .field("id", &self.id)
            .field("label", &self.label)
            .field("contract_version", &self.contract_version)
            .finish_non_exhaustive()
    }
}

/// One synthesized native problem tool (practice agent). Types only
/// this wave; P2b executes it inside turns.
#[derive(Clone)]
pub struct SynthesizedProblemTool {
    pub plugin_id: String,
    pub type_id: String,
    pub contract_version: u64,
    pub tool_name: String,
    pub decl: ToolDecl,
    pub problem_schema: Value,
    pub submission_schema: Value,
    pub validate_problem: Option<SyncRefinementHook>,
    pub validate_submission: Option<SyncRefinementHook>,
    pub process_submission: Option<AsyncGradeHook>,
}

impl std::fmt::Debug for SynthesizedProblemTool {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SynthesizedProblemTool")
            .field("plugin_id", &self.plugin_id)
            .field("type_id", &self.type_id)
            .field("tool_name", &self.tool_name)
            .finish_non_exhaustive()
    }
}

/// TS `practiceProblemInputSchema` (`practice-problems.ts:4-25`) as
/// the JSON the host builds problem parameters from (TypeBox
/// `Type.Object` output: `target` optional, required
/// `[statement, mode, modelSolution]`).
fn practice_problem_common_schema() -> Value {
    let mut properties = Map::new();
    properties.insert(
        "statement".into(),
        json!({
            "type": "string",
            "description": "REQUIRED — the problem as the learner sees it (markdown + LaTeX). Must be self-contained and solvable from the session's material. NEVER announces the target proposition.",
        }),
    );
    properties.insert(
        "mode".into(),
        json!({
            "anyOf": [
                {"const": "recall"},
                {"const": "discrimination"},
                {"const": "composition"},
            ],
            "description": "REQUIRED — the demand mode: recall, discrimination, or composition (bare words, no quotes).",
        }),
    );
    properties.insert(
        "target".into(),
        json!({
            "type": "array",
            "items": {"type": "string"},
            "minItems": 1,
            "description": "The proposition id(s) this problem exercises, from the session context's [id] list — include when the material is in the map; OMIT entirely when it is not (a topic session poses untagged problems). Names are normalized to ids at the seam; an unknown proposition is rejected.",
        }),
    );
    properties.insert(
        "modelSolution".into(),
        json!({
            "type": "string",
            "description": "REQUIRED — the full solution, moves in order, committed BEFORE the learner sees the problem. This IS the reveal — conclude shows it verbatim; never re-author it.",
        }),
    );
    let mut common = Map::new();
    common.insert("type".into(), Value::String("object".to_string()));
    common.insert("properties".into(), Value::Object(properties));
    common.insert(
        "required".into(),
        Value::Array(
            ["statement", "mode", "modelSolution"]
                .iter()
                .map(|s| Value::String((*s).to_string()))
                .collect(),
        ),
    );
    Value::Object(common)
}

/// Build one synthesized problem tool. TS mirrors:
/// `preparePluginProblemType` via the question adapter
/// (`plugin-problems.ts:111-126`, so definition errors keep the
/// question wording), `buildProblemParameters` (`:133-139`), and the
/// decl at `agent/plugin-problem-tools.ts:21-24`.
pub fn build_synthesized_problem_tool(
    plugin_id: &str,
    def: &PluginProblemTypeDef,
) -> Result<SynthesizedProblemTool, String> {
    // Validate + prepare through the question adapter (probe variant).
    let adapter = PluginQuestionTypeDef {
        id: def.id.clone(),
        label: def.label.clone(),
        contract_version: def.contract_version,
        incompatible_contract_versions: def.incompatible_contract_versions.clone(),
        show_thinking: true,
        question_schema: def.problem_schema.clone(),
        answer_schema: def.submission_schema.clone(),
        probe: Some(def.tool.clone()),
        teach: None,
        validate_question: def.validate_problem.clone(),
        validate_answer: def.validate_submission.clone(),
        grade_answer: def.process_submission.clone(),
    };
    let question_tool =
        build_synthesized_question_tool(plugin_id, &adapter, QuestionVariant::Probe)?;
    let payload = question_tool
        .decl
        .parameters
        .get("properties")
        .and_then(|p| p.get("payload"))
        .cloned()
        .unwrap_or(Value::Bool(true));
    // TS buildProblemParameters: {...common, additionalProperties:false,
    // properties:{...common.properties, payload},
    // required:[...common.required, "payload"]}.
    let mut parameters = practice_problem_common_schema();
    let params = parameters.as_object_mut().unwrap();
    if let Some(props) = params.get_mut("properties").and_then(Value::as_object_mut) {
        props.insert("payload".into(), payload);
    }
    if let Some(required) = params.get_mut("required").and_then(Value::as_array_mut) {
        required.push(Value::String("payload".to_string()));
    }
    params.insert("additionalProperties".into(), Value::Bool(false));
    Ok(SynthesizedProblemTool {
        plugin_id: plugin_id.to_string(),
        type_id: def.id.clone(),
        contract_version: def.contract_version,
        tool_name: def.tool.tool_name.clone(),
        decl: ToolDecl {
            name: def.tool.tool_name.clone(),
            label: def.label.clone(),
            description: def.tool.description.clone(),
            parameters: Value::Object(params.clone()),
            execution_mode: Some("sequential".to_string()),
        },
        problem_schema: question_tool.question_schema,
        submission_schema: question_tool.answer_schema,
        validate_problem: def.validate_problem.clone(),
        validate_submission: def.validate_submission.clone(),
        process_submission: def.process_submission.clone(),
    })
}

/// TS: `nativeToolName` (`src/server/plugin-host.ts:109`):
/// `^[A-Za-z_][A-Za-z0-9_-]{0,63}$`.
pub fn is_valid_plugin_tool_name(name: &str) -> bool {
    let mut bytes = name.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    if !(first.is_ascii_alphabetic() || first == b'_') {
        return false;
    }
    name.len() <= 64
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// TS: `operationId` (`src/server/plugin-host.ts:107`):
/// `^[a-zA-Z0-9][a-zA-Z0-9._-]*$`. Used for `handle` operation ids and
/// notification topics.
pub fn is_valid_plugin_operation_id(id: &str) -> bool {
    let mut bytes = id.bytes();
    let Some(first) = bytes.next() else {
        return false;
    };
    first.is_ascii_alphanumeric()
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'-'))
}

/// The TS `PluginAgentKind` spelling of an agent kind.
/// TS: `PluginAgentKind` (`src/core/plugins.ts:121`).
pub fn agent_kind_str(kind: AgentKind) -> &'static str {
    match kind {
        AgentKind::Prober => "prober",
        AgentKind::Teacher => "teacher",
        AgentKind::Practice => "practice",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    // parity: plugin-host.ts:107,109 — spec 05 §2.2, §2.4
    #[test]
    fn tool_and_operation_name_rules() {
        assert!(is_valid_plugin_tool_name("echo"));
        assert!(is_valid_plugin_tool_name("_x-1"));
        assert!(is_valid_plugin_tool_name(&"a".repeat(64)));
        assert!(!is_valid_plugin_tool_name("1abc"));
        assert!(!is_valid_plugin_tool_name(""));
        assert!(!is_valid_plugin_tool_name(&"a".repeat(65)));
        assert!(!is_valid_plugin_tool_name("has space"));

        assert!(is_valid_plugin_operation_id("ping"));
        assert!(is_valid_plugin_operation_id("a.b-c_d9"));
        assert!(!is_valid_plugin_operation_id(".ping"));
        assert!(!is_valid_plugin_operation_id(""));
        assert!(!is_valid_plugin_operation_id("a/b"));

        assert_eq!(agent_kind_str(AgentKind::Teacher), "teacher");
    }

    // parity: plugin-validation.ts:30-84 + plugin-questions.ts:299-385 —
    // the JSON-Schema subset over the coding-questions core schemas.
    #[test]
    fn schema_subset_prepare_and_check() {
        use serde_json::json as j;
        // Coding question payload shape (plugins/coding-questions/contract.ts).
        let payload_schema = j!({
            "type": "object",
            "properties": {
                "language": {"type": "string", "pattern": "\\S"},
                "starterCode": {"type": "string"},
                "modelSolution": {"type": "string", "pattern": "\\S"},
                "tests": {
                    "type": "object",
                    "properties": {
                        "program": {"type": "string", "pattern": "\\S"},
                        "args": {"type": "array", "items": {"type": "string"}},
                        "code": {"type": "string", "pattern": "\\S"},
                    },
                    "required": ["program", "args", "code"],
                    "additionalProperties": false,
                },
            },
            "required": ["language", "tests", "modelSolution"],
            "additionalProperties": false,
        });
        let good = j!({
            "language": "python",
            "modelSolution": "```py\nprint(1)\n```",
            "tests": {"program": "python3", "args": ["-"], "code": "print('ok')"},
        });
        assert!(check_plugin_schema(&payload_schema, &good));
        // Missing required tests.code.
        let mut bad = good.clone();
        bad["tests"].as_object_mut().unwrap().remove("code");
        assert!(!check_plugin_schema(&payload_schema, &bad));
        // additionalProperties:false inside tests.
        let mut bad = good.clone();
        bad["tests"]["extra"] = j!(1);
        assert!(!check_plugin_schema(&payload_schema, &bad));
        // args items must be strings.
        let mut bad = good.clone();
        bad["tests"]["args"] = j!([1]);
        assert!(!check_plugin_schema(&payload_schema, &bad));
        // pattern \S on language.
        let mut bad = good.clone();
        bad["language"] = j!("   ");
        assert!(!check_plugin_schema(&payload_schema, &bad));

        // Enum mode (practice common fields).
        let mode_schema = j!({
            "anyOf": [{"const": "recall"}, {"const": "discrimination"}, {"const": "composition"}],
        });
        assert!(check_plugin_schema(&mode_schema, &j!("recall")));
        assert!(!check_plugin_schema(&mode_schema, &j!("essay")));

        // prepare: JSON types only, builtin formats only, local refs.
        assert!(lh_core::plugin_questions::prepare_plugin_question_schema(&payload_schema).is_ok());
        assert_eq!(
            lh_core::plugin_questions::prepare_plugin_question_schema(&j!({"type": "bigint"}))
                .expect_err("non-JSON type"),
            "Plugin question schemas support JSON types only"
        );
        assert_eq!(
            lh_core::plugin_questions::prepare_plugin_question_schema(
                &j!({"type": "string", "format": "phone"})
            )
            .expect_err("unknown format"),
            "Unsupported plugin question schema format"
        );
        assert_eq!(
            lh_core::plugin_questions::prepare_plugin_question_schema(
                &j!({"type": "string", "format": "uuid"})
            )
            .expect("builtin format ok")["format"],
            j!("uuid")
        );
        assert_eq!(
            lh_core::plugin_questions::prepare_plugin_question_schema(
                &j!({"$ref": "https://example.com/x.json"})
            )
            .expect_err("external ref"),
            "Plugin question schemas require self-contained local JSON Pointer references"
        );
        assert_eq!(
            lh_core::plugin_questions::prepare_plugin_question_schema(
                &j!({"$id": "x", "type": "string"})
            )
            .expect_err("forbidden key"),
            "Plugin question schema does not support $id"
        );
        let with_ref = j!({
            "type": "object",
            "properties": {"child": {"$ref": "#/$defs/node"}},
            "$defs": {"node": {"type": "object", "properties": {"v": {"type": "integer"}}}},
        });
        assert!(lh_core::plugin_questions::prepare_plugin_question_schema(&with_ref).is_ok());
        assert!(check_plugin_schema(&with_ref, &j!({"child": {"v": 1}})));
        assert!(!check_plugin_schema(&with_ref, &j!({"child": {"v": "x"}})));

        // Malformed known-keyword shape (plugin-validation.ts:30-69).
        assert!(validate_plugin_schema(&payload_schema).is_ok());
        assert_eq!(
            validate_plugin_schema(&j!({"type": "strin"}))
                .expect_err("bad type name is ok in shape set? no: strin not in set"),
            "Malformed native schema at $.type"
        );
        assert_eq!(
            validate_plugin_schema(&j!({"properties": "nope"})).expect_err("map shape"),
            "Malformed native schema at $.properties"
        );
        assert_eq!(
            validate_plugin_schema(&j!({"minimum": "1"})).expect_err("numeric shape"),
            "Malformed native schema at $.minimum"
        );
    }

    // parity: plugin-questions.ts:365-381 buildParameters +
    // plugin-problem-tools.ts parameters — synthesized descriptors.
    #[test]
    fn synthesized_question_and_problem_tools() {
        use serde_json::json as j;
        let def = PluginQuestionTypeDef {
            id: "code".to_string(),
            label: "Coding question".to_string(),
            contract_version: 1,
            incompatible_contract_versions: vec![],
            show_thinking: true,
            question_schema: j!({
                "type": "object",
                "properties": {
                    "language": {"type": "string", "pattern": "\\S"},
                    "tests": {"$ref": "#/$defs/tests"},
                },
                "required": ["language", "tests"],
                "$defs": {"tests": {"type": "object", "properties": {"program": {"type": "string"}}, "required": ["program"]}},
            }),
            answer_schema: j!({"type": "string", "pattern": "\\S"}),
            probe: None,
            teach: Some(QuestionVariantTool {
                tool_name: "coding_question".to_string(),
                description: "Ask a coding question.".to_string(),
            }),
            validate_question: None,
            validate_answer: None,
            grade_answer: None,
        };
        // Probe variant is not registered on this def.
        assert_eq!(
            build_synthesized_question_tool("coding-questions", &def, QuestionVariant::Probe)
                .expect_err("no probe"),
            "Plugin question variant is not registered"
        );
        let tool =
            build_synthesized_question_tool("coding-questions", &def, QuestionVariant::Teach)
                .expect("teach tool");
        assert_eq!(tool.decl.name, "coding_question");
        assert_eq!(tool.decl.label, "Coding question");
        assert_eq!(tool.variant.agent_kind(), AgentKind::Teacher);
        let params = &tool.decl.parameters;
        assert_eq!(params["additionalProperties"], j!(false));
        assert_eq!(
            params["required"],
            j!(["type", "nodeId", "question", "payload"])
        );
        assert_eq!(
            params["properties"]["type"]["enum"],
            j!(["predict", "check"])
        );
        // Payload $refs rebased under #/properties/payload.
        assert_eq!(
            params["properties"]["payload"]["properties"]["tests"]["$ref"],
            j!("#/properties/payload/$defs/tests")
        );
        // The wrapper validates a well-formed teach call…
        let call = j!({
            "type": "predict",
            "nodeId": "node_1",
            "question": "What prints?",
            "payload": {"language": "python", "tests": {"program": "python3"}},
        });
        assert!(check_plugin_schema(params, &call));
        // …and refuses extras (additionalProperties:false at the wrapper).
        let mut extra = call.clone();
        extra["surprise"] = j!(true);
        assert!(!check_plugin_schema(params, &extra));

        let problem = PluginProblemTypeDef {
            id: "code".to_string(),
            label: "Coding problem".to_string(),
            contract_version: 1,
            incompatible_contract_versions: vec![],
            tool: QuestionVariantTool {
                tool_name: "coding_problem".to_string(),
                description: "Pose a coding problem.".to_string(),
            },
            problem_schema: j!({
                "type": "object",
                "properties": {"language": {"type": "string"}},
                "required": ["language"],
            }),
            submission_schema: j!({"type": "string"}),
            validate_problem: None,
            validate_submission: None,
            process_submission: None,
        };
        let ptool =
            build_synthesized_problem_tool("coding-questions", &problem).expect("problem tool");
        let pparams = &ptool.decl.parameters;
        assert_eq!(pparams["additionalProperties"], j!(false));
        assert_eq!(
            pparams["required"],
            j!(["statement", "mode", "modelSolution", "payload"])
        );
        assert!(pparams["properties"]["payload"].is_object());
        assert!(pparams["properties"]["target"].is_object());
        let pose = j!({
            "statement": "Write f(x).",
            "mode": "recall",
            "modelSolution": "see f",
            "payload": {"language": "python"},
        });
        assert!(check_plugin_schema(pparams, &pose));
        let mut bad_mode = pose.clone();
        bad_mode["mode"] = j!("essay");
        assert!(!check_plugin_schema(pparams, &bad_mode));
    }
}
