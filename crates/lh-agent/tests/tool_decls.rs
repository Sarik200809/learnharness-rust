//! `tool_decls` sends the model the TS definitions. The fixture is dumped from
//! the TS source by `fixtures/dump-tool-decls.mjs` (real agent constructors,
//! every job toggle on, graph gate open).
//!
//! parity: learnharness/src/agent/tools.ts:286 (prober), :433 (teacher)
//! parity: learnharness/src/agent/tools/practice.ts:197 (practice)
//! parity: learnharness/src/agent/teacher-agent.ts:335 (send_to_user)
//! parity: learnharness/src/agent/tools.ts:421 (explain switch)

use lh_agent::{tool_decls, AgentKind, ToolSettings};
use serde_json::Value;

/// In the TS registry, not executable here yet: spec/parity-deviations.md D6.
const MISSING: &[&str] = &[
    "research",
    "pdf",
    "demo",
    "visual",
    "show_image",
    "list_sessions",
    "list_propositions",
];

#[test]
fn tool_decls_match_the_ts_app() {
    let fixture: Value = serde_json::from_str(include_str!("fixtures/tool-decls.json")).unwrap();
    let cases = fixture["cases"].as_array().unwrap();
    // 3 kinds × explain × claude family.
    assert_eq!(cases.len(), 12);
    for case in cases {
        let kind = match case["kind"].as_str().unwrap() {
            "prober" => AgentKind::Prober,
            "teacher" => AgentKind::Teacher,
            "practice" => AgentKind::Practice,
            other => panic!("unknown kind {other}"),
        };
        let settings = ToolSettings {
            explain: case["explain"] == true,
            claude_family: case["claudeFamily"] == true,
            ..Default::default()
        };
        let expected: Vec<String> = case["tools"]
            .as_array()
            .unwrap()
            .iter()
            .map(|n| n.as_str().unwrap())
            .filter(|n| !MISSING.contains(n))
            .map(|n| fixture["defs"][n].to_string())
            .collect();
        // Strings, not values: JSON key order is part of the wire format.
        let actual: Vec<String> = tool_decls(kind, &settings)
            .iter()
            .map(|d| serde_json::to_string(d).unwrap())
            .collect();
        assert_eq!(actual, expected, "{case}");
    }
}
