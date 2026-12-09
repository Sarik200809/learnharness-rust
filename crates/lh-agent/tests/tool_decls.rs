//! `tool_decls` sends the model the TS definitions. The fixture is dumped from
//! the TS source by `fixtures/dump-tool-decls.mjs` (real agent constructors,
//! every job toggle on, graph gate open).
//!
//! parity: learnharness/src/agent/tools.ts:286 (prober), :433 (teacher)
//! parity: learnharness/src/agent/tools/practice.ts:197 (practice)
//! parity: learnharness/src/agent/teacher-agent.ts:335 (send_to_user)
//! parity: learnharness/src/agent/tools.ts:421 (explain switch)

use lh_agent::{tool_decls, AgentKind, ToolSettings};
use serde_json::{json, Value};

/// In the TS registry, not executable here yet: spec/parity-deviations.md D6.
/// (`research` left this list in D3, `pdf` in D4, `demo` in V3 and
/// `visual` in V4: the dispatch intercept in lh-server executes all four.)
const MISSING: &[&str] = &["list_sessions", "list_propositions"];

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
            .map(|n| {
                // Practice show_image carries the canAnnotate=false
                // description (practice.ts:221), pinned separately.
                let key = if kind == AgentKind::Practice && n == "show_image" {
                    "show_image_practice"
                } else {
                    n
                };
                fixture["defs"][key].to_string()
            })
            .collect();
        // Strings, not values: JSON key order is part of the wire format.
        let actual: Vec<String> = tool_decls(kind, &settings)
            .iter()
            .map(|d| serde_json::to_string(d).unwrap())
            .collect();
        assert_eq!(actual, expected, "{case}");
    }
}

// parity: learnharness/tests/practice-show-image.test.ts:110-130 +
// show-image.ts:32-34 — teacher keeps the visual sentence, practice omits it.
#[test]
fn show_image_description_differs_by_can_annotate() {
    let settings = ToolSettings::default();
    let teacher = tool_decls(AgentKind::Teacher, &settings)
        .into_iter()
        .find(|d| d.name == "show_image")
        .expect("teacher carries show_image");
    assert!(teacher
        .description
        .contains("To draw marks on the image, call visual with its path instead."));
    assert!(teacher
        .description
        .contains("Visual results display automatically"));

    let practice = tool_decls(AgentKind::Practice, &settings)
        .into_iter()
        .find(|d| d.name == "show_image")
        .expect("practice carries show_image");
    assert_eq!(
        tool_decls(AgentKind::Practice, &settings)
            .last()
            .unwrap()
            .name,
        "show_image"
    );
    assert!(!practice.description.to_lowercase().contains("visual"));
    assert!(!practice.description.contains("To draw marks on the image"));
    assert!(practice
        .description
        .contains("Show one of the learner's image files"));
    assert!(practice.description.contains("use read to look at it"));
}

fn names(kind: AgentKind, settings: &ToolSettings) -> Vec<String> {
    tool_decls(kind, settings)
        .iter()
        .map(|d| d.name.clone())
        .collect()
}

// parity: learnharness/src/agent/tools.ts:317-346 (filterEnabledTools) —
// research enabled (D3): visible to teacher/prober when the toggle is on,
// dropped when off; practice stays unfiltered (practice.ts:217-218).
#[test]
fn research_decl_visibility_follows_the_toggle_except_practice() {
    let on = ToolSettings::default();
    for kind in [AgentKind::Teacher, AgentKind::Prober, AgentKind::Practice] {
        assert!(
            names(kind, &on).iter().any(|n| n == "research"),
            "{kind:?} sees research with the toggle on"
        );
    }
    let off = ToolSettings {
        research: false,
        ..Default::default()
    };
    for kind in [AgentKind::Teacher, AgentKind::Prober] {
        assert!(
            !names(kind, &off).iter().any(|n| n == "research"),
            "{kind:?} drops research with the toggle off"
        );
    }
    assert!(
        names(AgentKind::Practice, &off)
            .iter()
            .any(|n| n == "research"),
        "practice is unfiltered — research stays"
    );
}

// parity: learnharness/src/agent/tools/web.ts:127-168 — the researcher
// tool set is exactly web_search + web_fetch, with the TS schemas.
#[test]
fn web_tool_decls_are_the_researcher_toolset() {
    let decls = lh_agent::web_tool_decls();
    let got: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(got, ["web_search", "web_fetch"]);
    let search = &decls[0];
    assert_eq!(search.parameters["required"], json!(["query"]));
    assert_eq!(search.parameters["properties"]["count"]["maximum"], 10);
    assert_eq!(search.parameters["properties"]["count"]["minimum"], 1);
    let fetch = &decls[1];
    assert_eq!(fetch.parameters["required"], json!(["url"]));
    assert_eq!(
        lh_agent::RESEARCHER_PROMPT.starts_with("You are a research specialist."),
        true
    );
    assert!(lh_agent::RESEARCHER_PROMPT.ends_with("Suggested next steps."));
}

// parity: learnharness/src/agent/tools.ts:317-346 (filterEnabledTools) —
// pdf enabled (D4): visible to teacher/prober when the toggle is on,
// dropped when off; practice stays unfiltered (practice.ts:217-218).
#[test]
fn pdf_decl_visibility_follows_the_toggle_except_practice() {
    let on = ToolSettings::default();
    for kind in [AgentKind::Teacher, AgentKind::Prober, AgentKind::Practice] {
        assert!(
            names(kind, &on).iter().any(|n| n == "pdf"),
            "{kind:?} sees pdf with the toggle on"
        );
    }
    let off = ToolSettings {
        pdf: false,
        ..Default::default()
    };
    for kind in [AgentKind::Teacher, AgentKind::Prober] {
        assert!(
            !names(kind, &off).iter().any(|n| n == "pdf"),
            "{kind:?} drops pdf with the toggle off"
        );
    }
    assert!(
        names(AgentKind::Practice, &off).iter().any(|n| n == "pdf"),
        "practice is unfiltered — pdf stays"
    );
}

// parity: learnharness/src/agent/tools.ts:317-346 (filterEnabledTools) +
// teacher registry — visual is TEACHER-ONLY (the prober and practice
// registries never carry it): visible to the teacher when the toggle is
// on (V4: the lh-server job runner executes it), dropped when off.
#[test]
fn visual_decl_visibility_is_teacher_only_and_follows_the_toggle() {
    let on = ToolSettings::default();
    assert!(
        names(AgentKind::Teacher, &on).iter().any(|n| n == "visual"),
        "teacher sees visual with the toggle on"
    );
    for kind in [AgentKind::Prober, AgentKind::Practice] {
        assert!(
            !names(kind, &on).iter().any(|n| n == "visual"),
            "{kind:?} never carries visual"
        );
    }
    let off = ToolSettings {
        visual: false,
        ..Default::default()
    };
    assert!(
        !names(AgentKind::Teacher, &off).iter().any(|n| n == "visual"),
        "teacher drops visual with the toggle off"
    );
}

// parity: learnharness/src/agent/tools.ts:317-346 (filterEnabledTools) +
// teacher registry — demo is TEACHER-ONLY (the prober never carries it):
// visible to the teacher when the toggle is on (V3: the lh-server job
// runner executes it), dropped when off.
#[test]
fn demo_decl_visibility_is_teacher_only_and_follows_the_toggle() {
    let on = ToolSettings::default();
    assert!(
        names(AgentKind::Teacher, &on).iter().any(|n| n == "demo"),
        "teacher sees demo with the toggle on"
    );
    for kind in [AgentKind::Prober, AgentKind::Practice] {
        assert!(
            !names(kind, &on).iter().any(|n| n == "demo"),
            "{kind:?} never carries demo"
        );
    }
    let off = ToolSettings {
        demo: false,
        ..Default::default()
    };
    assert!(
        !names(AgentKind::Teacher, &off).iter().any(|n| n == "demo"),
        "teacher drops demo with the toggle off"
    );
}

// parity: learnharness/tests/jobs.test.ts:946-952 — the pdf-reader declares
// exactly the four skill tools (sources v0), with the TS schemas.
#[test]
fn pdf_reader_tool_decls_are_the_four_skill_tools() {
    let decls = lh_agent::pdf_reader_tool_decls();
    let got: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(got, ["pdf_info", "pdf_extract", "pdf_render", "pdf_search"]);
    // reader tools take no path (the loop binds the job's PDF)
    assert_eq!(decls[0].parameters["properties"], json!({}));
    assert_eq!(decls[1].parameters["required"], json!(["pages"]));
    assert_eq!(decls[2].parameters["required"], json!(["pages"]));
    assert_eq!(
        decls[2].parameters["properties"]["dpi"]["maximum"],
        300,
        "pdf_render dpi bounds (pdf-reader.ts:109)"
    );
    assert_eq!(
        decls[3].parameters["properties"]["context_lines"]["maximum"],
        8,
        "pdf_search context_lines bounds (pdf-reader.ts:119)"
    );
    assert!(lh_agent::PDF_READER_PROMPT.starts_with("You are a PDF reading specialist."));
    assert!(lh_agent::PDF_READER_PROMPT.ends_with("extracted or rendered."));
}

// parity: learnharness/src/agent/tools/pdf-read.ts:79-214 — the researcher
// PDF tool set: web_fetch_pdf + path-scoped pdf_info/pdf_extract/pdf_search.
#[test]
fn researcher_pdf_tool_decls_match_pdf_read() {
    let decls = lh_agent::researcher_pdf_tool_decls();
    let got: Vec<&str> = decls.iter().map(|d| d.name.as_str()).collect();
    assert_eq!(got, ["web_fetch_pdf", "pdf_info", "pdf_extract", "pdf_search"]);
    assert_eq!(decls[0].parameters["required"], json!(["url"]));
    assert_eq!(decls[1].parameters["required"], json!(["path"]));
    assert_eq!(decls[2].parameters["required"], json!(["path", "pages"]));
    assert_eq!(decls[3].parameters["required"], json!(["path", "query"]));
    assert!(decls[0]
        .description
        .contains("Use when web_fetch reports a URL is a PDF."));
}
