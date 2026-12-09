//! HTTP conformance for the H1 surface, driven through the real
//! router (guard included) with tower oneshot against a temp-data
//! `App` on the scripted faux provider — the black-box parity shape.
//! parity: learnharness/app/api/** (route files cited per test),
//! learnharness/src/server/desktop-access.ts, spec 03 Appendix A.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body, Bytes};
use axum::http::{HeaderMap, Request, StatusCode};
use axum::Router;
use lh_core::chat::ImageSnapshot;
use lh_http::{GuardConfig, HttpState};
use lh_pi_client::SidecarConfig;
use lh_pi_protocol::{FauxScript, FauxStep};
use lh_server::*;
use serde_json::{json, Value};
use tower::ServiceExt;

// ─── harness ────────────────────────────────────────────────────────────────

fn step(content: Vec<Value>) -> FauxScript {
    FauxScript {
        steps: vec![FauxStep {
            content,
            ..Default::default()
        }],
    }
}

fn failing_step(message: &str) -> FauxScript {
    // Partial text + error: settlement persists a trailing
    // stopReason:"error" assistant, which is what `retry` keys on.
    FauxScript {
        steps: vec![FauxStep {
            content: vec![json!({"type":"text","text":"partial"})],
            stop_reason: Some("error".to_string()),
            error_message: Some(message.to_string()),
            ..Default::default()
        }],
    }
}

async fn app_with(scripts: Vec<FauxScript>) -> (App, tempfile::TempDir) {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: Some(Arc::new(Mutex::new(VecDeque::from(scripts)))),
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    (App::start(config).await.expect("start"), dir)
}

fn router(app: &App, guard: GuardConfig) -> Router {
    lh_http::router_with_state(HttpState::new(app.clone()).with_guard(guard))
}

fn browser_router(app: &App) -> Router {
    router(app, GuardConfig::browser())
}

fn request(method: &str, path: &str, body: Option<Value>) -> Request<Body> {
    let mut builder = Request::builder()
        .method(method)
        .uri(format!("http://localhost{path}"))
        .header("host", "localhost");
    let body = match body {
        Some(value) => {
            builder = builder.header("content-type", "application/json");
            Body::from(serde_json::to_vec(&value).unwrap())
        }
        None => Body::empty(),
    };
    builder.body(body).unwrap()
}

fn raw_request(method: &str, uri: &str, headers: &[(&str, &str)], bytes: Vec<u8>) -> Request<Body> {
    let mut builder = Request::builder().method(method).uri(uri);
    for (name, value) in headers {
        builder = builder.header(*name, *value);
    }
    builder.body(Body::from(bytes)).unwrap()
}

async fn call(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Vec<u8>) {
    let response = router.oneshot(req).await.unwrap();
    let (parts, body) = response.into_parts();
    let bytes = to_bytes(body, 1 << 20).await.unwrap();
    (parts.status, parts.headers, bytes.to_vec())
}

async fn call_json(router: Router, req: Request<Body>) -> (StatusCode, HeaderMap, Value) {
    let (status, headers, bytes) = call(router, req).await;
    let value: Value = serde_json::from_slice(&bytes).unwrap_or_else(|e| {
        panic!(
            "response is not JSON ({e}): {}",
            String::from_utf8_lossy(&bytes)
        )
    });
    (status, headers, value)
}

async fn settled(
    rx: &mut tokio::sync::broadcast::Receiver<AppEvent>,
    chat: &str,
) -> Option<String> {
    loop {
        match tokio::time::timeout(Duration::from_secs(30), rx.recv())
            .await
            .expect("turn timed out")
            .unwrap()
        {
            AppEvent::TurnSettled { chat_id, error } if chat_id == chat => return error,
            _ => {}
        }
    }
}

fn saved(dir: &tempfile::TempDir, chat: &str) -> Value {
    let text = std::fs::read_to_string(dir.path().join(format!("data/chats/{chat}.json"))).unwrap();
    serde_json::from_str(&text).unwrap()
}

fn write_settings(dir: &tempfile::TempDir, value: Value) {
    let data = dir.path().join("data");
    std::fs::create_dir_all(&data).unwrap();
    std::fs::write(
        data.join("settings.json"),
        serde_json::to_string(&value).unwrap(),
    )
    .unwrap();
}

const HOST_REFUSAL: &str =
    "This host name is not allowed. Use localhost or an IP address, or add the name to LH_ALLOWED_HOSTS.";
const DESKTOP_REFUSAL: &str = "Desktop API access requires the trusted LearnHarness window.";
const CROSS_SITE_REFUSAL: &str = "Cross-site requests to the LearnHarness API are not allowed.";

// ─── guard ──────────────────────────────────────────────────────────────────

// parity: learnharness/src/server/desktop-access.ts:43-79 (browser law)
#[tokio::test]
async fn guard_browser_host_and_write_laws() {
    let (app, _dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    // foreign host refuses even reads, exact string + no-store
    let (status, headers, value) = call_json(
        r.clone(),
        raw_request("GET", "http://evil.example.com/api/chats", &[], vec![]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value, json!({ "error": HOST_REFUSAL }));
    assert_eq!(headers["cache-control"], "no-store");

    // localhost / *.localhost / IP literals pass (port ignored)
    for uri in [
        "http://localhost/api/chats",
        "http://app.localhost:3000/api/chats",
        "http://127.0.0.1:8080/api/chats",
        "http://[::1]:9000/api/chats",
    ] {
        let (status, _, value) = call_json(r.clone(), raw_request("GET", uri, &[], vec![])).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {value}");
    }

    // no host at all refuses
    let (status, _, value) =
        call_json(r.clone(), raw_request("GET", "/api/chats", &[], vec![])).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value["error"], HOST_REFUSAL);

    // cross-site writes refuse; same-origin (or headerless) pass
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "POST",
            "http://localhost/api/chats",
            &[("sec-fetch-site", "cross-site")],
            br#"{"title":"x"}"#.to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value, json!({ "error": CROSS_SITE_REFUSAL }));

    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "POST",
            "http://localhost/api/chats",
            &[("origin", "http://evil.example.com")],
            br#"{"title":"x"}"#.to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value["error"], CROSS_SITE_REFUSAL);

    let (status, _, _) = call_json(
        r.clone(),
        raw_request(
            "POST",
            "http://localhost/api/chats",
            &[
                ("sec-fetch-site", "same-origin"),
                ("origin", "http://localhost"),
            ],
            br#"{"title":"x"}"#.to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    let (status, _, _) = call_json(
        r.clone(),
        request("POST", "/api/chats", Some(json!({ "title": "y" }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // LH_ALLOWED_HOSTS names pass case-insensitively, port ignored
    let r2 = router(
        &app,
        GuardConfig::browser().with_allowed_hosts(&["Example.COM"]),
    );
    let (status, _, _) = call_json(
        r2,
        raw_request("GET", "http://example.com:8443/api/chats", &[], vec![]),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
}

// parity: learnharness/src/server/desktop-access.ts:13-25 (desktop law)
#[tokio::test]
async fn guard_desktop_secret_laws() {
    let (app, _dir) = app_with(vec![]).await;
    let secret = "s".repeat(64);
    let r = router(&app, GuardConfig::desktop(secret.clone()));

    // no header refuses (even reads)
    let (status, headers, value) = call_json(r.clone(), request("GET", "/api/chats", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value, json!({ "error": DESKTOP_REFUSAL }));
    assert_eq!(headers["cache-control"], "no-store");

    // wrong secret refuses
    let (status, _, _) = call_json(
        r.clone(),
        raw_request(
            "GET",
            "http://localhost/api/chats",
            &[("x-learnharness-desktop", "wrong")],
            vec![],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);

    // correct secret passes; host law does not apply in desktop mode
    let (status, _, _) = call_json(
        r.clone(),
        raw_request(
            "GET",
            "http://anything.invalid/api/chats",
            &[("x-learnharness-desktop", secret.as_str())],
            vec![],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);

    // a short secret refuses everything, header match or not
    let r_short = router(&app, GuardConfig::desktop("short"));
    let (status, _, value) = call_json(
        r_short,
        raw_request(
            "GET",
            "http://localhost/api/chats",
            &[("x-learnharness-desktop", "short")],
            vec![],
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value["error"], DESKTOP_REFUSAL);
}

// ─── chats CRUD ─────────────────────────────────────────────────────────────

// parity: learnharness/app/api/chats/route.ts + [id]/route.ts (GET/PUT)
#[tokio::test]
async fn chats_create_list_get_rename() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    let (status, _, created) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chats",
            Some(json!({ "title": "  Hello   brave   world " })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(created["title"], "Hello brave world");
    let id = created["id"].as_str().unwrap().to_string();
    assert!(id.starts_with("chat_"), "{id}");

    // Untitled default + non-string title
    let (_, _, created2) =
        call_json(r.clone(), request("POST", "/api/chats", Some(json!({})))).await;
    assert_eq!(created2["title"], "Untitled session");
    let (_, _, created3) = call_json(
        r.clone(),
        request("POST", "/api/chats", Some(json!({ "title": 42 }))),
    )
    .await;
    assert_eq!(created3["title"], "Untitled session");

    // list item shape (ChatListItem merge)
    let (status, _, list) = call_json(r.clone(), request("GET", "/api/chats", None)).await;
    assert_eq!(status, StatusCode::OK);
    let chats = list["chats"].as_array().unwrap();
    assert_eq!(chats.len(), 3);
    let item = chats
        .iter()
        .find(|c| c["id"] == id)
        .expect("created chat in list");
    assert_eq!(item["title"], "Hello brave world");
    assert_eq!(item["kind"], "teach");
    assert_eq!(item["messageCount"], 0);
    assert_eq!(item["pendingQuestion"], false);
    assert_eq!(item["pendingProblem"], false);
    assert_eq!(item["busy"], false);
    assert_eq!(item["compacting"], false);
    assert!(item["createdAt"].is_string());
    assert!(item["phase"].is_string());
    for absent in [
        "messages",
        "tree",
        "turns",
        "extractions",
        "imageSnapshots",
        "sideChats",
    ] {
        assert!(
            item.get(absent).is_none(),
            "list item must not carry {absent}"
        );
    }

    // full get: no imageSnapshots, H1 fields present, no turnError key
    let (status, _, full) =
        call_json(r.clone(), request("GET", &format!("/api/chats/{id}"), None)).await;
    assert_eq!(status, StatusCode::OK);
    assert!(full.get("imageSnapshots").is_none());
    assert_eq!(full["pluginQuestionAvailability"], json!([]));
    assert_eq!(full["pluginProblemAvailability"], json!([]));
    assert_eq!(
        full["pricing"],
        json!({ "cost": 0.0, "unpriced": 0, "turnCosts": {} })
    );
    assert_eq!(full["turnInFlight"], false);
    assert_eq!(full["compacting"], false);
    assert!(full.get("turnError").is_none());
    assert_eq!(full["coverage"]["totalMessages"], 0);
    assert_eq!(full["coverage"]["running"], false);
    assert_eq!(full["coverage"]["lastFoldedAt"], Value::Null);

    // stats view: pricing only (no turns key on a fresh record)
    let (status, _, stats) = call_json(
        r.clone(),
        request("GET", &format!("/api/chats/{id}?view=stats"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert!(stats.get("turns").is_none());
    assert_eq!(stats["pricing"]["cost"], 0.0);

    // 404s
    let (status, _, value) =
        call_json(r.clone(), request("GET", "/api/chats/chat_nope", None)).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Not found" }));

    // rename validation (existence first, then the title gate)
    let before = saved(&dir, &id);
    let (status, _, _value) = call_json(
        r.clone(),
        request("PUT", "/api/chats/chat_nope", Some(json!({ "title": "" }))),
    )
    .await;
    assert_eq!(
        status,
        StatusCode::NOT_FOUND,
        "404 precedes title validation"
    );
    for bad in [json!({ "title": "   " }), json!({ "title": 7 }), json!({})] {
        let (status, _, value) = call_json(
            r.clone(),
            request("PUT", &format!("/api/chats/{id}"), Some(bad)),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "title must be a non-empty string" })
        );
    }
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            &format!("/api/chats/{id}"),
            Some(json!({ "title": "  Renamed  " })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({ "title": "Renamed" }));
    let after = saved(&dir, &id);
    assert_eq!(
        before["updatedAt"], after["updatedAt"],
        "rename never bumps updatedAt"
    );
    assert_eq!(after["title"], "Renamed");
}

// parity: learnharness/app/api/chats/route.ts:27,36-42 (practice + stamp)
#[tokio::test]
async fn chats_create_practice_and_strong_stamp() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    write_settings(
        &dir,
        json!({
            "version": 1,
            "models": { "strong": { "model": { "provider": "anthropic", "id": "claude-fable-5" }, "thinkingLevel": "high" } }
        }),
    );
    let (status, _, created) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chats",
            Some(json!({ "kind": "practice", "title": "drill" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["id"].as_str().unwrap().to_string();
    let rec = saved(&dir, &id);
    assert_eq!(rec["kind"], "practice");
    assert_eq!(
        rec["settings"],
        json!({
            "model": { "provider": "anthropic", "id": "claude-fable-5" },
            "thinkingLevel": "high"
        })
    );
    // TS disk order: version stamped by createChat before settings appends
    let keys: Vec<&str> = rec
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    assert_eq!(
        keys,
        [
            "id",
            "title",
            "createdAt",
            "updatedAt",
            "messages",
            "kind",
            "version",
            "settings"
        ]
    );
}

// parity: learnharness/app/api/chats/route.ts:49-69 (graph-context marker)
#[tokio::test]
async fn chats_create_graph_context_marker() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let graph = lh_store::GraphStore::new(&dir.path().join("data"));
    for (id, name, statement) in [
        ("arg_a", "Alpha", "Alpha is true."),
        ("arg_b", "Beta", "Beta follows."),
    ] {
        graph
            .append_node(&lh_core::graph::GraphNode {
                id: id.into(),
                name: name.into(),
                statement: statement.into(),
                ..Default::default()
            })
            .unwrap();
    }
    graph
        .append_chain(&lh_core::graph::GraphChain {
            id: "arg_chain1".into(),
            premises: vec!["arg_a".into()],
            conclusion: "arg_b".into(),
            ..Default::default()
        })
        .unwrap();

    let (status, _, created) = call_json(
        r,
        request(
            "POST",
            "/api/chats",
            Some(json!({
                "title": "map session",
                "graphContext": { "propositions": [
                    { "id": "arg_a", "name": "Alpha", "statement": "Alpha is true." },
                    { "id": "arg_b", "name": "Beta", "statement": "Beta follows." },
                    { "bad": true }
                ] }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let id = created["id"].as_str().unwrap().to_string();
    let rec = saved(&dir, &id);
    let messages = rec["messages"].as_array().unwrap();
    assert_eq!(messages.len(), 1);
    let marker = &messages[0];
    assert_eq!(marker["role"], "custom");
    assert_eq!(marker["customType"], "graph-context");
    assert_eq!(marker["display"], true);
    let content = marker["content"].as_str().unwrap();
    assert!(
        content.starts_with("[Session context] — picked from"),
        "{content}"
    );
    assert!(
        content.contains("- [arg_a] Alpha: Alpha is true."),
        "{content}"
    );
    assert!(content.contains("Reasoning chains among them"), "{content}");
    assert!(content.contains("- Alpha → Beta"), "{content}");
    let props = marker["details"]["propositions"].as_array().unwrap();
    assert_eq!(props.len(), 2, "the malformed pick is filtered");
    assert_eq!(props[0]["id"], "arg_a");
    assert_eq!(marker["details"]["chains"], json!(["Alpha → Beta"]));
}

// parity: learnharness/app/api/chats/[id]/route.ts:93-123 (DELETE)
#[tokio::test]
async fn chats_delete_modes_and_outcomes() {
    let (app, _dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let created = app.create_session(None, None, None).unwrap();

    // mode gate precedes existence
    for path in [
        format!("/api/chats/{}", created.id),
        "/api/chats/chat_nope".to_string(),
        format!("/api/chats/{}?mode=bogus", created.id),
    ] {
        let (status, _, value) = call_json(r.clone(), request("DELETE", &path, None)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{path}");
        assert_eq!(
            value,
            json!({
                "error": "mode is required and must be \"preserve-graph\" or \"delete-nodes\"",
                "code": "bad_mode"
            })
        );
    }

    // unknown chat with a valid mode → outcome 404, no jobIds key
    let (status, _, value) = call_json(
        r.clone(),
        request("DELETE", "/api/chats/chat_nope?mode=delete-nodes", None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        value,
        json!({ "error": "No such session", "code": "not_found" })
    );

    // success shape
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "DELETE",
            &format!("/api/chats/{}?mode=preserve-graph", created.id),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["ok"], true);
    assert_eq!(value["mode"], "preserve-graph");
    assert_eq!(value["jobsRemoved"], 0);
    assert!(value["stats"].is_object());
    assert!(value["graphRevision"].is_number());
    assert!(app.load_chat(&created.id).is_err());
}

// ─── POST /api/chat ─────────────────────────────────────────────────────────

// parity: learnharness/src/server/chat-handler.ts:201-224 + turns e2e
#[tokio::test]
async fn post_chat_text_answer_and_parse_errors() {
    let probe = json!({"type":"toolCall","id":"call_q1","name":"probe","arguments":{
        "question":"What is 2 + 2?",
        "options":[{"label":"3","value":"three"},{"label":"4","value":"four"}],
        "correctAnswer":"four",
        "explanation":"2 + 2 = 4."
    }});
    let (app, _dir) = app_with(vec![
        step(vec![json!({"type":"text","text":"Let's see."}), probe]),
        step(vec![json!({"type":"text","text":"Right, it is 4."})]),
    ])
    .await;
    let r = browser_router(&app);
    let mut rx = app.subscribe();
    let (_, _, created) = call_json(
        r.clone(),
        request("POST", "/api/chats", Some(json!({ "title": "s" }))),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();

    // parse-layer refusals in TS order
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "POST",
            "http://localhost/api/chat",
            &[("host", "localhost")],
            b"not json".to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "Invalid JSON body" }));

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": "", "input": { "type": "text", "text": "x" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Unknown chat" }));

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": id, "input": 5 })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "input must be an object" }));

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": id, "input": { "type": "bogus" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "unknown input type: bogus" }));

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": id, "input": { "type": "text", "text": "  " } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        value,
        json!({ "error": "text input requires non-empty text or images" })
    );

    // unknown (but well-formed) chat → 404 after parse
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": "chat_nope", "input": { "type": "text", "text": "x" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Unknown chat" }));

    // text turn
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": id, "input": { "type": "text", "text": "Teach me" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({ "ok": true }));
    assert_eq!(settled(&mut rx, &id).await, None);

    // answer the probe (option "4" is index 2)
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({
                "chatId": id,
                "input": { "type": "answer", "toolCallId": "call_q1", "answer": { "selected": [2], "confidence": 80 } }
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value, json!({ "ok": true }));
    assert_eq!(settled(&mut rx, &id).await, None);

    let view = app.view(&id).unwrap();
    assert!(view.items.iter().any(|i| matches!(
        i,
        ViewItem::Assistant { markdown, .. } if markdown.contains("Right")
    )));

    // stats view after a turn: turns rides, turnCosts keyed by turn id
    let (_, _, stats) = call_json(
        r,
        request("GET", &format!("/api/chats/{id}?view=stats"), None),
    )
    .await;
    let turns = stats["turns"].as_array().expect("turns after a turn");
    assert_eq!(turns.len(), 2);
    let first_id = turns[0]["id"].as_str().unwrap();
    assert!(stats["pricing"]["turnCosts"].get(first_id).is_some());
}

// parity: chat-handler.ts:306-310 (models gate) — 503 envelope
#[tokio::test]
async fn post_chat_models_not_configured_envelope() {
    let dir = tempfile::tempdir().unwrap();
    let config = AppConfig {
        data_dir: dir.path().join("data"),
        auth_file: dir.path().join("auth.json"),
        sidecar: SidecarConfig::discover(),
        faux_scripts: None,
        job_faux_scripts: None,
        enable_compaction: true,
        enable_extraction: true,
        prepare_stages: None,
    };
    let app = App::start(config).await.unwrap();
    let r = browser_router(&app);
    let (_, _, created) = call_json(
        r.clone(),
        request("POST", "/api/chats", Some(json!({ "title": "s" }))),
    )
    .await;
    let id = created["id"].as_str().unwrap().to_string();
    let (status, _, value) = call_json(
        r,
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": id, "input": { "type": "text", "text": "hi" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::SERVICE_UNAVAILABLE);
    assert_eq!(
        value,
        json!({
            "error": "No model configured — set up your models first",
            "code": "models_not_configured",
            "missing": ["strong"]
        })
    );
}

// parity: chat-handler.ts 409 guard (competing turn refuses)
#[tokio::test]
async fn post_chat_busy_conflict_and_stream_while_running() {
    let (app, _dir) = app_with(vec![
        step(vec![json!({"type":"text","text":"one"})]),
        step(vec![json!({"type":"text","text":"two"})]),
        step(vec![json!({"type":"text","text":"three"})]),
    ])
    .await;
    let r = browser_router(&app);
    let mut rx = app.subscribe();
    let created = app.create_session(None, None, None).unwrap();

    let mut saw_busy = false;
    let mut saw_stream_terminal = false;
    for _round in 0..3 {
        if saw_busy {
            break;
        }
        app.send_message(&created.id, "first".into()).await.unwrap();
        // Hammer while the claim holds: a competing POST must 409.
        for _ in 0..200 {
            if !app.is_running(&created.id) {
                break;
            }
            let (status, _, value) = call_json(
                r.clone(),
                request(
                    "POST",
                    "/api/chat",
                    Some(json!({ "chatId": created.id, "input": { "type": "text", "text": "second" } })),
                ),
            )
            .await;
            if status == StatusCode::CONFLICT {
                assert_eq!(
                    value,
                    json!({ "error": "A turn is already running for this session" })
                );
                saw_busy = true;
                // H4: a running chat's /stream attaches live (replay +
                // live until close + [DONE]); if the turn settled in
                // the race gap it is the settled terminal instead.
                // Either way the body ends at [DONE] (call() drains
                // the whole stream, so this also proves it ends).
                let (sstatus, _, bytes) = call(
                    r.clone(),
                    request("GET", &format!("/api/chats/{}/stream", created.id), None),
                )
                .await;
                assert_eq!(sstatus, StatusCode::OK);
                let text = String::from_utf8_lossy(&bytes);
                assert!(text.ends_with("data: [DONE]\n\n"), "{text}");
                assert!(
                    text.contains("\"agent_end\"") || text.contains("turn-settled"),
                    "{text}"
                );
                saw_stream_terminal = true;
                break;
            }
        }
        if app.is_running(&created.id) {
            settled(&mut rx, &created.id).await;
        } else {
            // drain the settle broadcast if it raced past us
            let _ = settled(&mut rx, &created.id).await;
        }
    }
    assert!(saw_busy, "a competing POST never saw the 409");
    assert!(saw_stream_terminal);
}

// parity: turn-runs.ts:44-61 (failure retained, cleared on next claim)
#[tokio::test]
async fn turn_failure_surfaces_in_get_and_settled_stream_then_retry_clears() {
    let (app, _dir) = app_with(vec![
        failing_step("boom"),
        step(vec![json!({"type":"text","text":"recovered"})]),
    ])
    .await;
    let r = browser_router(&app);
    let mut rx = app.subscribe();
    let created = app.create_session(None, None, None).unwrap();

    let (status, _, _) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": created.id, "input": { "type": "text", "text": "hi" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let error = settled(&mut rx, &created.id).await;
    assert!(error.is_some(), "the failing faux step must fail the turn");

    // GET carries turnError while it is retained
    let (_, _, full) = call_json(
        r.clone(),
        request("GET", &format!("/api/chats/{}", created.id), None),
    )
    .await;
    assert_eq!(full["turnError"], error.as_deref().unwrap());

    // settled stream: failure notice first, then the terminal, exact tail
    let (status, headers, bytes) = call(
        r.clone(),
        request("GET", &format!("/api/chats/{}/stream", created.id), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["content-type"], "text/event-stream");
    assert_eq!(headers["cache-control"], "no-cache, no-transform");
    assert_eq!(headers["x-accel-buffering"], "no");
    let text = String::from_utf8_lossy(&bytes).to_string();
    let expected_tail = "data: {\"type\":\"turn-settled\"}\n\ndata: [DONE]\n\n";
    assert!(text.ends_with(expected_tail), "{text:?}");
    assert!(
        text.starts_with("data: {\"type\":\"error\",\"errorText\":\""),
        "{text:?}"
    );

    // retry clears the retained failure on claim and succeeds
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chat",
            Some(json!({ "chatId": created.id, "input": { "type": "retry" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(settled(&mut rx, &created.id).await, None);
    let (_, _, full) = call_json(
        r.clone(),
        request("GET", &format!("/api/chats/{}", created.id), None),
    )
    .await;
    assert!(full.get("turnError").is_none(), "claim cleared the failure");

    // a fresh chat's settled stream is the bare terminal, byte-exact
    let fresh = app.create_session(None, None, None).unwrap();
    let (_, _, bytes) = call(
        r,
        request("GET", &format!("/api/chats/{}/stream", fresh.id), None),
    )
    .await;
    assert_eq!(bytes, expected_tail.as_bytes());

    // unknown chat on the stream route
    let (status, _, value) = call_json(
        browser_router(&app),
        request("GET", "/api/chats/chat_nope/stream", None),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Unknown chat" }));
}

// ─── images / artifact-ui / settings ────────────────────────────────────────

// parity: app/api/chats/[id]/images/[snapshotId]/route.ts
#[tokio::test]
async fn image_snapshot_route() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let created = app.create_session(None, None, None).unwrap();
    // sha256("abc") = ba78…15ad; base64("abc") = "YWJj"
    let snapshot_id = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    let store = lh_store::ChatStore::new(&dir.path().join("data"));
    store
        .save_image_snapshot(
            &created.id,
            snapshot_id,
            &ImageSnapshot {
                mime_type: "image/png".into(),
                data: "YWJj".into(),
                width: 3,
                height: 2,
            },
        )
        .unwrap();

    let (status, headers, value) = call_json(
        r.clone(),
        request(
            "GET",
            &format!("/api/chats/{}/images/{snapshot_id}", created.id),
            None,
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "private, no-store");
    assert_eq!(
        value,
        json!({ "mimeType": "image/png", "data": "YWJj", "width": 3, "height": 2 })
    );

    // full GET does not resend the snapshot pool
    let (_, _, full) = call_json(
        r.clone(),
        request("GET", &format!("/api/chats/{}", created.id), None),
    )
    .await;
    assert!(full.get("imageSnapshots").is_none());

    for path in [
        format!("/api/chats/{}/images/xyz", created.id),
        format!("/api/chats/{}/images/{}", created.id, "A".repeat(64)),
        format!("/api/chats/{}/images/{}", created.id, "0".repeat(64)),
        format!("/api/chats/chat_nope/images/{snapshot_id}"),
    ] {
        let (status, _, value) = call_json(r.clone(), request("GET", &path, None)).await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{path}");
        assert_eq!(value, json!({ "error": "Not found" }));
    }
}

// parity: app/api/chats/[id]/artifact-ui/route.ts
#[tokio::test]
async fn artifact_ui_route() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let created = app.create_session(None, None, None).unwrap();
    let store = lh_store::ChatStore::new(&dir.path().join("data"));
    let mut record = store.load(&created.id).unwrap().unwrap();
    record.0.insert(
        "messages".into(),
        json!([
            { "id": "steer_demo", "role": "custom", "customType": "subagent-steer", "details": { "kind": "demo" } },
            { "id": "msg_plain", "role": "user", "content": "hi" }
        ]),
    );
    store.save(&record).unwrap();

    // unknown chat first
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/chats/chat_nope/artifact-ui",
            Some(json!({ "input": { "messageId": "steer_demo", "inverted": true } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Unknown chat" }));

    // body shape
    for bad in [
        json!({}),
        json!({ "input": { "messageId": 1, "inverted": true } }),
        json!({ "input": { "messageId": "steer_demo", "inverted": "yes" } }),
    ] {
        let (status, _, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/api/chats/{}/artifact-ui", created.id),
                Some(bad),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "input must be { messageId: string, inverted: boolean }" })
        );
    }

    // non-demo targets refuse honestly
    for target in ["msg_plain", "steer_missing"] {
        let (status, _, value) = call_json(
            r.clone(),
            request(
                "POST",
                &format!("/api/chats/{}/artifact-ui", created.id),
                Some(json!({ "input": { "messageId": target, "inverted": true } })),
            ),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        assert_eq!(
            value,
            json!({ "error": "No demo/figure steer with that message id" })
        );
    }

    let before = saved(&dir, &created.id);
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            &format!("/api/chats/{}/artifact-ui", created.id),
            Some(json!({ "input": { "messageId": "steer_demo", "inverted": true } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({ "ok": true }));
    let after = saved(&dir, &created.id);
    assert_eq!(after["messages"][0]["details"]["ui"]["inverted"], true);
    // (saveMessages also bumps updatedAt in TS; at ms resolution the
    // before/after stamps may legitimately coincide, so only the
    // persisted toggle is pinned here.)
    let _ = before;
}

// parity: app/api/chats/[id]/settings/route.ts (replace-whole + gate + clamp)
#[tokio::test]
async fn chat_settings_replace_gate_and_clamp() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let created = app.create_session(None, None, None).unwrap();
    let path = format!("/api/chats/{}/settings", created.id);

    // existence precedes body validation
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "PUT",
            "http://localhost/api/chats/chat_nope/settings",
            &[("host", "localhost")],
            b"junk".to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(value, json!({ "error": "Not found" }));

    // invalid JSON / shape errors (parseSettingsBody strings)
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "PUT",
            &format!("http://localhost{path}"),
            &[("host", "localhost")],
            b"junk".to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "Invalid JSON body" }));

    let (status, _, value) = call_json(
        r.clone(),
        request("PUT", &path, Some(json!({ "model": "anthropic" }))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "model must be {provider, id}" }));

    let (status, _, value) = call_json(
        r.clone(),
        request("PUT", &path, Some(json!({ "thinkingLevel": 5 }))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "thinkingLevel must be a string" }));

    // catalog gate: unknown provider / unknown model
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            &path,
            Some(json!({ "model": { "provider": "nope-xyz", "id": "m1" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    let error = value["error"].as_str().unwrap();
    assert!(
        error.starts_with("Unknown provider \"nope-xyz\" — configured: "),
        "{error}"
    );
    assert!(error.contains("anthropic"), "{error}");
    assert!(
        value.get("supported").is_none(),
        "TS drops the unset supported list"
    );

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            &path,
            Some(json!({ "model": { "provider": "anthropic", "id": "nope-model-xyz" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        value,
        json!({ "error": "No model \"nope-model-xyz\" in the anthropic catalog" })
    );

    // set with clamp-on-write: claude-fable-5 supports minimal..max, so
    // "off" clamps up to "minimal" (pi-ai clampThinkingLevel, upward-first)
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            &path,
            Some(json!({
                "model": { "provider": "anthropic", "id": "claude-fable-5" },
                "thinkingLevel": "off"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["settings"],
        json!({
            "model": { "provider": "anthropic", "id": "claude-fable-5" },
            "thinkingLevel": "minimal"
        })
    );
    assert_eq!(saved(&dir, &created.id)["settings"], value["settings"]);

    // {} clears both (replace-whole); no updatedAt bump (saveSettings law)
    let before = saved(&dir, &created.id);
    let (status, _, value) = call_json(r.clone(), request("PUT", &path, Some(json!({})))).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value, json!({ "settings": {} }));
    let after = saved(&dir, &created.id);
    assert_eq!(after["settings"], json!({}));
    assert_eq!(before["updatedAt"], after["updatedAt"]);

    // a bare level clamps against the strong slot when one is configured
    write_settings(
        &dir,
        json!({
            "version": 1,
            "models": { "strong": { "model": { "provider": "anthropic", "id": "claude-fable-5" } } }
        }),
    );
    let (status, _, value) = call_json(
        r,
        request("PUT", &path, Some(json!({ "thinkingLevel": "off" }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"], json!({ "thinkingLevel": "minimal" }));
}

// ─── events SSE (real socket) ───────────────────────────────────────────────

// parity: app/api/events/route.ts + src/server/events-stream.ts
// (frame dialect, : ping cadence, header set)
#[tokio::test]
async fn events_sse_frames_and_ping() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let (app, _dir) = app_with(vec![step(vec![json!({"type":"text","text":"hi"})])]).await;
    let state = HttpState::new(app.clone())
        .with_guard(GuardConfig::browser())
        .with_ping_interval(Duration::from_millis(60));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let addr = listener.local_addr().unwrap();
    let server = tokio::spawn(async move {
        let _ = axum::serve(listener, lh_http::router_with_state(state)).await;
    });

    let mut socket = tokio::net::TcpStream::connect(addr).await.unwrap();
    socket
        .write_all(b"GET /api/events HTTP/1.1\r\nhost: localhost\r\nconnection: close\r\n\r\n")
        .await
        .unwrap();

    // Wait for the response head: axum flushed headers only after the
    // handler subscribed, so triggers after this point cannot race
    // the subscription (the TS attach-first law).
    let mut received = String::new();
    let mut chunk = [0u8; 4096];
    let head_deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !received.contains("HTTP/1.1 200") {
        assert!(
            tokio::time::Instant::now() < head_deadline,
            "timed out waiting for SSE response head; got:\n{received}"
        );
        match tokio::time::timeout(Duration::from_millis(500), socket.read(&mut chunk)).await {
            Ok(Ok(0)) => panic!("events stream closed before headers"),
            Ok(Ok(n)) => received.push_str(&String::from_utf8_lossy(&chunk[..n])),
            Ok(Err(e)) => panic!("socket read failed: {e}"),
            Err(_) => {}
        }
    }

    let oneshot_router = browser_router(&app);
    let mut rx = app.subscribe();
    let (_, _, created) = call_json(
        oneshot_router.clone(),
        request("POST", "/api/chats", Some(json!({ "title": "ev" }))),
    )
    .await;
    let chat_id = created["id"].as_str().unwrap().to_string();
    app.send_message(&chat_id, "hello".into()).await.unwrap();
    let _ = settled(&mut rx, &chat_id).await;

    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let want = [
            "event: chats-changed\ndata: {}",
            "event: turn-started",
            "event: turn-settled",
            ": ping",
        ];
        if want.iter().all(|w| received.contains(w)) {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "timed out waiting for SSE frames; got:\n{received}"
        );
        match tokio::time::timeout(Duration::from_millis(500), socket.read(&mut chunk)).await {
            Ok(Ok(0)) => break,
            Ok(Ok(n)) => received.push_str(&String::from_utf8_lossy(&chunk[..n])),
            Ok(Err(e)) => panic!("socket read failed: {e}"),
            Err(_) => {}
        }
    }
    server.abort();

    assert!(received.starts_with("HTTP/1.1 200"), "{received}");
    let lowered = received.to_lowercase();
    assert!(
        lowered.contains("content-type: text/event-stream"),
        "{received}"
    );
    assert!(
        lowered.contains("cache-control: no-cache, no-transform"),
        "{received}"
    );
    assert!(
        received.contains(&format!("\"chatId\":\"{chat_id}\"")),
        "{received}"
    );
    // no raw streaming/updated frames leak onto the bus
    assert!(!received.contains("streaming"), "{received}");
}

// ─── App P0 surface (settings record / file access) ─────────────────────────

// parity: src/store/settings.ts:73-83,99-128 (null first boot; corrupt
// file-access is blocked + reported, never silently unrestricted)
#[tokio::test]
async fn app_settings_record_and_file_access_error() {
    let (app, dir) = app_with(vec![]).await;
    assert_eq!(app.settings_record(), None, "first boot reads null");
    assert_eq!(app.file_access_error(), None);

    write_settings(
        &dir,
        json!({ "version": 1, "general": { "autoUpdate": true } }),
    );
    let record = app.settings_record().expect("record present");
    assert_eq!(record["general"]["autoUpdate"], true);
    assert_eq!(app.file_access_error(), None);

    write_settings(
        &dir,
        json!({ "version": 1, "agent": { "fileAccess": { "restricted": "yes", "folders": [] } } }),
    );
    assert_eq!(
        app.file_access_error().as_deref(),
        Some("File-access configuration cannot be read reliably. Learner-file access is blocked. Repair File access in Settings → Agent → Tools.")
    );

    write_settings(
        &dir,
        json!({ "version": 1, "agent": { "fileAccess": { "restricted": true, "folders": ["~/notes"] } } }),
    );
    assert_eq!(app.file_access_error(), None);
}

// ─── H4 live turn stream + sibling terminal ─────────────────────────────────
// Appended as a separated module (merge hygiene with concurrent H2 work).
// parity: learnharness/src/server/pi/ui-stream.ts:310-358,371-379;
// src/server/turn-runs.ts:92-109; src/server/chat-handler.ts:565-573,987.
mod h4_live_stream {
    use super::*;

    fn probe_call(id: &str) -> Value {
        json!({"type":"toolCall","id":id,"name":"probe","arguments":{
            "question":"What is 2 + 2?",
            "options":[{"label":"3","value":"three"},{"label":"4","value":"four"}],
            "correctAnswer":"four",
            "explanation":"2 + 2 = 4."
        }})
    }

    fn frame_types(text: &str) -> Vec<String> {
        text.split("\n\n")
            .filter_map(|frame| frame.strip_prefix("data: "))
            .filter(|payload| *payload != "[DONE]")
            .filter_map(|payload| {
                serde_json::from_str::<Value>(payload)
                    .ok()
                    .and_then(|v| v.get("type").and_then(Value::as_str).map(str::to_string))
            })
            .collect()
    }

    // parity: ui-stream.ts:344-345,371-379 — a stream attached while
    // the turn runs replays the compacted log then live events,
    // ending agent_end + [DONE] (no turn-settled on the live path),
    // with slim message_update frames ({type,message} only).
    #[tokio::test]
    async fn live_stream_replays_running_turn_until_done() {
        let (app, _dir) = app_with(vec![
            step(vec![
                json!({"type":"text","text":"Let's see."}),
                probe_call("call_q1"),
            ]),
            step(vec![json!({"type":"text","text":"unused"})]),
        ])
        .await;
        let r = browser_router(&app);
        let mut rx = app.subscribe();
        let created = app.create_session(None, None, None).unwrap();
        // Claim + spawn synchronously, then attach at once.
        app.send_message(&created.id, "Teach me".into())
            .await
            .unwrap();
        let stream_task = {
            let r = r.clone();
            let path = format!("/api/chats/{}/stream", created.id);
            tokio::spawn(async move {
                let response = r
                    .oneshot(request("GET", &path, None))
                    .await
                    .expect("stream oneshot");
                let (parts, body) = response.into_parts();
                let bytes = to_bytes(body, 1 << 20).await.expect("stream body");
                (parts.status, parts.headers, bytes.to_vec())
            })
        };
        let (status, headers, bytes) = tokio::time::timeout(Duration::from_secs(30), stream_task)
            .await
            .expect("stream timed out")
            .expect("stream task panicked");
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/event-stream");
        assert_eq!(headers["cache-control"], "no-cache, no-transform");
        assert_eq!(headers["x-accel-buffering"], "no");
        let text = String::from_utf8_lossy(&bytes).to_string();
        assert!(text.ends_with("data: [DONE]\n\n"), "{text}");

        let types = frame_types(&text);
        assert_eq!(
            types.first().map(String::as_str),
            Some("agent_start"),
            "{text}"
        );
        assert_eq!(
            types.last().map(String::as_str),
            Some("agent_end"),
            "{text}"
        );
        assert!(
            types.iter().any(|t| t == "tool_execution_start"),
            "{types:?}"
        );
        assert!(types.iter().any(|t| t == "tool_execution_end"), "{types:?}");
        assert!(
            !types.iter().any(|t| t == "turn-settled"),
            "live path ends via close+[DONE], not turn-settled: {types:?}"
        );
        // Slim law: no `delta`, no duplicate partial on the wire.
        for payload in text
            .split("\n\n")
            .filter_map(|f| f.strip_prefix("data: "))
            .filter(|p| *p != "[DONE]")
        {
            let event: Value = serde_json::from_str(payload).unwrap();
            if event["type"] == "message_update" {
                let keys: Vec<&str> = event
                    .as_object()
                    .unwrap()
                    .keys()
                    .map(String::as_str)
                    .collect();
                assert_eq!(keys, ["type", "message"], "frame: {payload}");
            }
        }
        assert_eq!(settled(&mut rx, &created.id).await, None);
        // After settle the route is back to the settled terminal.
        let (_, _, bytes) = call(
            r,
            request("GET", &format!("/api/chats/{}/stream", created.id), None),
        )
        .await;
        assert_eq!(
            bytes,
            b"data: {\"type\":\"turn-settled\"}\n\ndata: [DONE]\n\n"
        );
    }

    // parity: chat-handler.ts:565-573 — answering one of two pending
    // questions returns the SSE settled terminal (NOT {ok:true});
    // the last answer starts the reaction turn and acks {ok:true}.
    #[tokio::test]
    async fn sibling_answer_returns_settled_terminal_then_last_starts() {
        let (app, _dir) = app_with(vec![
            step(vec![
                json!({"type":"text","text":"Two questions."}),
                probe_call("call_q1"),
                probe_call("call_q2"),
            ]),
            step(vec![json!({"type":"text","text":"Both answered."})]),
        ])
        .await;
        let r = browser_router(&app);
        let mut rx = app.subscribe();
        let created = app.create_session(None, None, None).unwrap();
        app.send_message(&created.id, "Teach me".into())
            .await
            .unwrap();
        assert_eq!(settled(&mut rx, &created.id).await, None);

        let answer = |id: &str| {
            json!({
                "chatId": created.id,
                "input": { "type": "answer", "toolCallId": id, "answer": { "selected": [2], "confidence": 80 } }
            })
        };
        // Sibling remains open → settled terminal, SSE headers.
        let (status, headers, bytes) = call(
            r.clone(),
            request("POST", "/api/chat", Some(answer("call_q1"))),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(headers["content-type"], "text/event-stream");
        assert_eq!(headers["cache-control"], "no-cache, no-transform");
        assert_eq!(headers["x-accel-buffering"], "no");
        assert_eq!(
            bytes, b"data: {\"type\":\"turn-settled\"}\n\ndata: [DONE]\n\n",
            "sibling POST body is the settled terminal, not JSON"
        );
        assert!(!app.is_running(&created.id));

        // Last answer → turn starts, plain ack.
        let (status, _, value) =
            call_json(r, request("POST", "/api/chat", Some(answer("call_q2")))).await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value, json!({ "ok": true }));
        assert_eq!(settled(&mut rx, &created.id).await, None);
        let view = app.view(&created.id).unwrap();
        assert!(view.items.iter().any(|i| matches!(
            i,
            ViewItem::Assistant { markdown, .. } if markdown.contains("Both answered")
        )));
    }
}

// ─── H2: settings / models / keys / prompts / custom / claude-code / search ──

/// Serializes every test that mutates process env (real-env key
/// presence is read live per call in lh-server). Other tests never
/// assert on the mutated vars.
static ENV_LOCK: Mutex<()> = Mutex::new(());

struct SavedEnv(Vec<(String, Option<String>)>);

impl SavedEnv {
    fn take(names: &[&str]) -> Self {
        let mut saved = Vec::new();
        for name in names {
            saved.push((
                name.to_string(),
                std::env::var_os(name).map(|v| v.to_string_lossy().into_owned()),
            ));
            std::env::remove_var(name);
        }
        Self(saved)
    }
}

impl Drop for SavedEnv {
    fn drop(&mut self) {
        for (name, prev) in &self.0 {
            match prev {
                Some(value) => std::env::set_var(name, value),
                None => std::env::remove_var(name),
            }
        }
    }
}

fn write_auth(dir: &tempfile::TempDir, value: Value) {
    std::fs::write(
        dir.path().join("auth.json"),
        format!("{}\n", serde_json::to_string(&value).unwrap()),
    )
    .unwrap();
}

fn read_auth(dir: &tempfile::TempDir) -> Value {
    let text = std::fs::read_to_string(dir.path().join("auth.json")).unwrap();
    serde_json::from_str(&text).unwrap()
}

// parity: app/api/settings/route.ts:24-33 (null first boot, dictation
// gating, fileAccessError spread)
#[tokio::test]
async fn settings_get_first_boot_and_dictation_gating() {
    let _lock = ENV_LOCK.lock().unwrap();
    let saved = SavedEnv::take(&["DEEPGRAM_API_KEY", "LH_IGNORE_ENV_KEYS"]);
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    // First boot: settings null, routing valid so dictationEngine is
    // present as null (no saved engine, no Deepgram key).
    let (status, headers, value) =
        call_json(r.clone(), request("GET", "/api/settings", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(value, json!({ "settings": null, "dictationEngine": null }));

    // Legacy Deepgram key (file) selects the deepgram engine.
    write_auth(&dir, json!({ "DEEPGRAM_API_KEY": "dg-test-key-1234567890" }));
    let (_, _, value) = call_json(r.clone(), request("GET", "/api/settings", None)).await;
    assert_eq!(value["dictationEngine"], "deepgram");
    assert_eq!(value["settings"], Value::Null);

    // A saved engine wins over the legacy key.
    write_settings(
        &dir,
        json!({ "version": 1, "dictation": { "engine": "parakeet" } }),
    );
    let (_, _, value) = call_json(r.clone(), request("GET", "/api/settings", None)).await;
    assert_eq!(value["dictationEngine"], "parakeet");

    // Corrupt file: settings null, dictationEngine key ABSENT (invalid
    // routing), fileAccessError spread.
    std::fs::write(dir.path().join("data/settings.json"), "{oops").unwrap();
    let (_, _, value) = call_json(r, request("GET", "/api/settings", None)).await;
    assert_eq!(value["settings"], Value::Null);
    assert!(value.get("dictationEngine").is_none(), "{value}");
    assert_eq!(
        value["fileAccessError"],
        "File-access configuration cannot be read reliably. Learner-file access is blocked. Repair File access in Settings → Agent → Tools."
    );
    drop(saved);
}

// parity: app/api/settings/[section]/route.ts + src/server/settings-body.ts
// (unknown section 404 before body laws, strict parsers, catalog gate,
// clamp-on-write, theme heal, agent orphan-heal)
#[tokio::test]
async fn settings_section_put_laws() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let put = |section: &str, body: Value| {
        let r = r.clone();
        let section = section.to_string();
        async move {
            call_json(
                r,
                request("PUT", &format!("/api/settings/{section}"), Some(body)),
            )
            .await
        }
    };

    let (status, _, value) = put("bogus", json!({})).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(
        value,
        json!({
            "error": "unknown settings section \"bogus\"",
            "supported": ["general", "chat", "agent", "appearance", "graph", "compaction", "models", "dictation", "claudeCode"]
        })
    );

    let (status, _, value) = put("general", json!({ "autoUpdate": true })).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"]["general"]["autoUpdate"], true);
    assert_eq!(value["settings"]["version"], 1);

    for (section, body, error) in [
        ("general", json!({ "autoUpdate": "yes" }), "autoUpdate must be a boolean"),
        (
            "compaction",
            json!({ "thresholdTokens": 100 }),
            "thresholdTokens must be at least 32000 (compaction keeps a ~20k-token recent tail — smaller budgets would churn it)",
        ),
        (
            "graph",
            json!({ "extractionChunkTokens": 100 }),
            "extractionChunkTokens must be at least 500 (smaller batches waste the per-run graph overhead)",
        ),
        ("graph", json!({ "enabled": "x" }), "enabled must be a boolean"),
        (
            "appearance",
            json!({ "theme": "Bad Theme" }),
            "theme must be a theme id (lowercase slug)",
        ),
        (
            "appearance",
            json!({ "theme": "no-such-theme" }),
            "unknown theme \"no-such-theme\"",
        ),
        (
            "appearance",
            json!({ "proseFontSize": 99 }),
            "proseFontSize must be an integer between 12 and 24",
        ),
        (
            "agent",
            json!({ "tools": { "bogus": true } }),
            "unknown tool \"bogus\" (supported: research, demo, visual, pdf, explain)",
        ),
        (
            "agent",
            json!({ "workerRequestConcurrency": 0 }),
            "workerRequestConcurrency must be a positive, safely representable whole number",
        ),
        (
            "agent",
            json!({ "search": { "engine": "bogus" } }),
            "search.engine must be \"tavily\", \"brave\", \"exa\", \"firecrawl\", \"ollama\"",
        ),
        (
            "models",
            json!({ "strong": { "thinkingLevel": "high" } }),
            "slot \"strong\" must set a model (thinkingLevel alone cannot run — absent slot = unset)",
        ),
        (
            "models",
            json!({ "bogus": { "model": { "provider": "anthropic", "id": "x" } } }),
            "unknown slot \"bogus\" (supported: strong, cheap, vision)",
        ),
        ("dictation", json!({ "engine": "bogus" }), "Unsupported dictation engine"),
    ] {
        let (status, _, value) = put(section, body).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{section}: {value}");
        assert_eq!(value, json!({ "error": error }), "{section}");
    }

    // Models section: valid pin clamps on write (off → minimal).
    let (status, _, value) = put(
        "models",
        json!({ "strong": { "model": { "provider": "anthropic", "id": "claude-fable-5" }, "thinkingLevel": "off" } }),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"]["models"]["strong"]["thinkingLevel"], "minimal");

    // Chat catalog gate: unknown provider, no `supported` key (TS
    // verdict.supported is undefined and drops).
    let (status, _, value) = put(
        "chat",
        json!({ "model": { "provider": "nope-xyz", "id": "m1" } }),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    let error = value["error"].as_str().unwrap();
    assert!(error.starts_with("Unknown provider \"nope-xyz\" — configured: "), "{error}");
    assert!(value.get("supported").is_none(), "{value}");

    // The dead `chat` section writes through the gate/clamp but the
    // sanitizer drops the key (owner 2026-09-28) — other sections ride.
    let (status, _, value) = put("chat", json!({})).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(value["settings"].get("chat").is_none(), "{value}");
    assert_eq!(value["settings"]["models"]["strong"]["model"]["id"], "claude-fable-5");

    // Appearance heal: an unchanged saved theme whose file vanished
    // heals to "default" instead of trapping the write.
    write_settings(
        &dir,
        json!({ "version": 1, "appearance": { "theme": "ghost-theme" } }),
    );
    let (status, _, value) = put("appearance", json!({ "theme": "ghost-theme" })).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"]["appearance"]["theme"], "default");

    // Agent orphan-heal: an ON switch with no override file drops.
    let (status, _, value) =
        put("agent", json!({ "prompts": { "system-prompt.md": true } })).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(
        value["settings"].get("agent").and_then(|a| a.get("prompts")).is_none(),
        "orphaned switch healed away: {value}"
    );

    // claudeCode section round-trips.
    let (status, _, value) = put("claudeCode", json!({ "enabled": true })).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"]["claudeCode"]["enabled"], true);
}

// parity: app/api/settings/[section]/route.ts:148-156 (clear-on-rebind
// via the STT1 dictation write)
#[tokio::test]
async fn settings_dictation_rebind_clears_custom_stt_key() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/settings/dictation",
            Some(json!({
                "engine": "custom",
                "customBaseUrl": "http://localhost:8000/v1",
                "customModel": "whisper-1"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["settings"]["dictation"]["customBaseUrl"],
        "http://localhost:8000/v1"
    );

    app.set_custom_stt_key("http://localhost:8000/v1", Some("secret-key-1"))
        .unwrap();
    assert!(app.custom_stt_key_present());
    assert_eq!(
        read_auth(&dir)["LH_CUSTOM_STT_AUTH"]["key"],
        "secret-key-1"
    );

    // Rebinding the URL clears the bound credential before the write.
    let (status, _, value) = call_json(
        r,
        request(
            "PUT",
            "/api/settings/dictation",
            Some(json!({
                "engine": "custom",
                "customBaseUrl": "http://localhost:9000/v1"
            })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert!(!app.custom_stt_key_present());
    assert!(read_auth(&dir).get("LH_CUSTOM_STT_AUTH").is_none());
}

// parity: app/api/settings/prompts/route.ts +
// app/api/settings/prompts/[...segment]/route.ts
#[tokio::test]
async fn prompts_listing_and_override_io() {
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    let (status, _, value) =
        call_json(r.clone(), request("GET", "/api/settings/prompts", None)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    for kind in ["prober", "teacher", "practice"] {
        assert!(value[kind].as_array().is_some_and(|a| !a.is_empty()), "{kind}");
    }
    let teacher = value["teacher"].as_array().unwrap();
    assert_eq!(teacher[0]["path"], "system-prompt.md");
    assert_eq!(teacher[0]["shared"], true);
    assert_eq!(teacher[0]["enabled"], false);
    assert_eq!(teacher[0]["overrideText"], Value::Null);
    assert!(!teacher[0]["sourceText"].as_str().unwrap().is_empty());
    assert!(
        value["practice"]
            .as_array()
            .unwrap()
            .iter()
            .all(|s| s["path"] != "system-prompt.md"),
        "practice has its own base"
    );
    let own = teacher
        .iter()
        .find(|s| s["path"].as_str().unwrap().starts_with("teacher/"))
        .expect("a teacher fragment")
        ["path"]
        .as_str()
        .unwrap()
        .to_string();

    // Traversal rejects before any body law.
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "PUT",
            "http://localhost/api/settings/prompts/../evil.md",
            &[("host", "localhost"), ("content-type", "application/json")],
            br#"{"text":"x"}"#.to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "invalid segment path" }));

    // Body shape next.
    let (status, _, value) = call_json(
        r.clone(),
        request("PUT", &format!("/api/settings/prompts/{own}"), Some(json!({ "text": 5 }))),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "body must be {text: string}" }));

    // Valid grammar, not a current segment.
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/settings/prompts/teacher/99-nope.md",
            Some(json!({ "text": "x" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST, "{value}");
    assert_eq!(
        value["error"],
        "\"teacher/99-nope.md\" is not a current source segment"
    );
    assert!(value["supported"]
        .as_array()
        .unwrap()
        .iter()
        .any(|s| s == "system-prompt.md"));

    // Write the override (file only; switch still off).
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            &format!("/api/settings/prompts/{own}"),
            Some(json!({ "text": "custom override text" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value, json!({ "path": own, "text": "custom override text" }));
    let file = dir.path().join("data/prompts").join(&own);
    assert_eq!(std::fs::read_to_string(&file).unwrap(), "custom override text");

    let (_, _, listing) = call_json(r.clone(), request("GET", "/api/settings/prompts", None)).await;
    let seg = listing["teacher"]
        .as_array()
        .unwrap()
        .iter()
        .find(|s| s["path"] == own)
        .unwrap()
        .clone();
    assert_eq!(seg["overrideText"], "custom override text");
    assert_eq!(seg["enabled"], false, "file presence alone is never the override");

    // Switch on through the agent section (file exists → not healed).
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/settings/agent",
            Some(json!({ "prompts": { own.as_str(): true } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["settings"]["agent"]["prompts"][own.as_str()], true);

    // DELETE clears the switch first, then unlinks.
    let (status, _, value) = call_json(
        r.clone(),
        request("DELETE", &format!("/api/settings/prompts/{own}"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value,
        json!({ "path": own, "deleted": true, "switchCleared": true })
    );
    assert!(!file.exists());
    let (_, _, settings) = call_json(r.clone(), request("GET", "/api/settings", None)).await;
    assert!(
        settings["settings"]
            .get("agent")
            .and_then(|a| a.get("prompts"))
            .is_none(),
        "switch cleared with the file: {settings}"
    );

    // Idempotent second delete.
    let (status, _, value) = call_json(
        r,
        request("DELETE", &format!("/api/settings/prompts/{own}"), None),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(value["deleted"], true);
    assert_eq!(value["switchCleared"], false);
}

// parity: app/api/keys/route.ts + app/api/keys/[id]/route.ts +
// src/core/auth-keys.ts (masking, shape gate, writable ids)
#[tokio::test]
async fn keys_flow_and_shape_laws() {
    let _lock = ENV_LOCK.lock().unwrap();
    let saved = SavedEnv::take(&[
        "DEEPGRAM_API_KEY",
        "TAVILY_API_KEY",
        "BRAVE_API_KEY",
        "OPENAI_API_KEY",
        "OPENROUTER_API_KEY",
        "LH_IGNORE_ENV_KEYS",
    ]);
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    let (status, _, value) = call_json(r.clone(), request("GET", "/api/keys", None)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    let rows = value["keys"].as_array().unwrap();
    let deepgram = rows.iter().find(|row| row["id"] == "DEEPGRAM_API_KEY").unwrap();
    assert_eq!(deepgram["info"]["label"], "Deepgram");
    assert_eq!(deepgram["present"], false);
    assert_eq!(deepgram["source"], "none");
    assert_eq!(deepgram["masked"], Value::Null);
    assert_eq!(deepgram["shadowedByEnv"], false);

    let providers = value["providers"].as_array().unwrap();
    let anthropic = providers.iter().find(|p| p["id"] == "anthropic").unwrap();
    assert_eq!(
        anthropic,
        &json!({ "id": "anthropic", "envVar": "ANTHROPIC_API_KEY", "label": "Anthropic" })
    );
    let qwen = providers.iter().find(|p| p["id"] == "qwen-token-plan").unwrap();
    assert_eq!(qwen["legacyEnvVar"], "QWEN_TOKEN_PLAN_API_KEY");
    let ids: Vec<&str> = providers.iter().map(|p| p["id"].as_str().unwrap()).collect();
    let mut sorted = ids.clone();
    sorted.sort();
    assert_eq!(ids, sorted, "providers sorted by id");

    // Unknown / unwritable ids 404 before body laws.
    for id in ["NOPE_KEY", "CUSTOM_OPENAI_API_KEY"] {
        let (status, _, value) = call_json(
            r.clone(),
            request("PUT", &format!("/api/keys/{id}"), Some(json!({ "value": "whatever-long-enough" }))),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "{id}");
        assert_eq!(value, json!({ "error": format!("unknown key \"{id}\"") }));
    }

    // Non-JSON body.
    let (status, _, value) = call_json(
        r.clone(),
        raw_request(
            "PUT",
            "http://localhost/api/keys/OPENAI_API_KEY",
            &[("host", "localhost")],
            b"junk".to_vec(),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(value, json!({ "error": "body must be JSON" }));

    for (id, body, error) in [
        ("OPENAI_API_KEY", json!({}), "body must be {value: string}"),
        (
            "OPENAI_API_KEY",
            json!({ "value": "short" }),
            "OPENAI_API_KEY must be at least 12 characters with no whitespace",
        ),
        (
            "TAVILY_API_KEY",
            json!({ "value": "nope" }),
            "TAVILY_API_KEY must start with \"tvly-\" (Tavily's key format)",
        ),
    ] {
        let (status, _, value) =
            call_json(r.clone(), request("PUT", &format!("/api/keys/{id}"), Some(body))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{id}: {value}");
        assert_eq!(value, json!({ "error": error }));
    }

    // Provider save: trimmed, masked last-4 + length, source file.
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/keys/OPENROUTER_API_KEY",
            Some(json!({ "value": "  sk-or-file-value-1234  " })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value["status"],
        json!({
            "id": "OPENROUTER_API_KEY",
            "info": null,
            "present": true,
            "masked": "…1234 (21 chars)",
            "source": "file",
            "shadowedByEnv": false
        })
    );
    assert_eq!(read_auth(&dir)["OPENROUTER_API_KEY"], "sk-or-file-value-1234");

    // Curated save carries catalog info.
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/keys/TAVILY_API_KEY",
            Some(json!({ "value": "tvly-1234567890123456" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"]["masked"], "…3456 (21 chars)");
    assert_eq!(value["status"]["info"]["id"], "TAVILY_API_KEY");

    // Delete: idempotent, row reports absence.
    for _ in 0..2 {
        let (status, _, value) = call_json(
            r.clone(),
            request("DELETE", "/api/keys/OPENROUTER_API_KEY", None),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{value}");
        assert_eq!(value["status"]["present"], false);
        assert_eq!(value["status"]["source"], "none");
        assert_eq!(value["status"]["masked"], Value::Null);
    }
    assert!(read_auth(&dir).get("OPENROUTER_API_KEY").is_none());
    drop(saved);
}

// parity: app/api/keys/[id]/route.ts:8-10 (env-owned persisted-but-
// shadowed) + src/server/keys.ts:161-169 (live value is the env's)
#[tokio::test]
async fn keys_env_shadowed_persists_file_value() {
    let _lock = ENV_LOCK.lock().unwrap();
    let saved = SavedEnv::take(&["BRAVE_API_KEY", "LH_IGNORE_ENV_KEYS"]);
    std::env::set_var("BRAVE_API_KEY", "env-brave-value-9999");
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    let (status, _, value) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/keys/BRAVE_API_KEY",
            Some(json!({ "value": "brave-file-value-123456" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"]["source"], "env");
    assert_eq!(value["status"]["shadowedByEnv"], true);
    assert_eq!(value["status"]["present"], true);
    assert_eq!(value["status"]["masked"], "…9999 (20 chars)", "live value is the env's");
    // …but the file value persisted for when the env goes away.
    assert_eq!(read_auth(&dir)["BRAVE_API_KEY"], "brave-file-value-123456");

    // Delete removes the file copy; the env copy stays live.
    let (status, _, value) = call_json(
        r,
        request("DELETE", "/api/keys/BRAVE_API_KEY", None),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value["status"]["present"], true);
    assert_eq!(value["status"]["source"], "env");
    assert_eq!(value["status"]["shadowedByEnv"], false);
    assert!(read_auth(&dir).get("BRAVE_API_KEY").is_none());
    drop(saved);
}

// parity: app/api/models/route.ts + src/server/model-catalog.ts
// (modelCatalogHttp DTO, catalogProviders, defaults/rolePins/slots;
// POST outcome shape)
#[tokio::test]
async fn models_catalog_dto_and_refresh() {
    let _lock = ENV_LOCK.lock().unwrap();
    let saved = SavedEnv::take(&["ANTHROPIC_API_KEY", "OPENAI_API_KEY", "LH_IGNORE_ENV_KEYS"]);
    let (app, dir) = app_with(vec![]).await;
    write_auth(&dir, json!({ "ANTHROPIC_API_KEY": "anthropic-test-key-1" }));
    let r = browser_router(&app);

    let (status, headers, catalog) =
        call_json(r.clone(), request("GET", "/api/models", None)).await;
    assert_eq!(status, StatusCode::OK, "{catalog}");
    assert_eq!(headers["cache-control"], "no-store");
    let models = catalog["models"].as_array().unwrap();
    assert!(!models.is_empty());
    assert!(models.iter().all(|m| m["provider"] == "anthropic"), "{catalog}");
    let pairs: Vec<(String, String)> = models
        .iter()
        .map(|m| (m["provider"].as_str().unwrap().into(), m["id"].as_str().unwrap().into()))
        .collect();
    let mut sorted_pairs = pairs.clone();
    sorted_pairs.sort();
    assert_eq!(pairs, sorted_pairs, "models sorted by provider then id");
    let fable = models.iter().find(|m| m["id"] == "claude-fable-5").expect("catalog carries the pin");
    assert!(fable["supportedLevels"].as_array().is_some_and(|l| l.iter().any(|v| v == "minimal")));
    assert!(fable["cost"].is_object(), "builtin models carry cost: {fable}");
    assert!(fable["cost"]["input"].is_number());
    assert!(fable["contextWindow"].is_number());
    assert!(fable["maxTokens"].is_number());
    assert!(fable["input"].as_array().is_some());

    assert_eq!(catalog["defaults"], Value::Null);
    assert_eq!(
        catalog["slots"],
        json!({ "strong": null, "cheap": null, "vision": null })
    );
    for role in ["researcher", "demoBuilder", "visualMaker", "extractor", "auditor", "sideQuestion"] {
        assert_eq!(catalog["rolePins"][role], Value::Null, "{role}");
    }
    let providers = catalog["providers"].as_array().unwrap();
    let anthropic = providers.iter().find(|p| p["id"] == "anthropic").unwrap();
    assert_eq!(anthropic["keyPresent"], true);
    assert_eq!(anthropic["envVar"], "ANTHROPIC_API_KEY");
    let openai = providers.iter().find(|p| p["id"] == "openai").unwrap();
    assert_eq!(openai["keyPresent"], false);

    // POST refresh: outcome + catalog, content unchanged (static
    // builtin catalog re-listed).
    let (status, headers, refreshed) =
        call_json(r.clone(), request("POST", "/api/models", None)).await;
    assert_eq!(status, StatusCode::OK, "{refreshed}");
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(refreshed["outcome"], "unchanged");
    assert_eq!(
        refreshed["catalog"]["models"].as_array().unwrap().len(),
        models.len()
    );

    // Pinning the strong slot surfaces in defaults/slots/rolePins.
    let (status, _, _) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/settings/models",
            Some(json!({ "strong": { "model": { "provider": "anthropic", "id": "claude-fable-5" }, "thinkingLevel": "high" } })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, catalog) = call_json(r, request("GET", "/api/models", None)).await;
    assert_eq!(
        catalog["defaults"],
        json!({ "model": { "provider": "anthropic", "id": "claude-fable-5" }, "thinkingLevel": "high" })
    );
    assert_eq!(catalog["slots"]["strong"]["model"]["id"], "claude-fable-5");
    assert_eq!(catalog["rolePins"]["sideQuestion"]["model"]["id"], "claude-fable-5");
    assert_eq!(catalog["rolePins"]["researcher"], Value::Null);
    drop(saved);
}

// parity: app/api/search/route.ts + src/server/search.ts:281-287
#[tokio::test]
async fn search_status_flows() {
    let _lock = ENV_LOCK.lock().unwrap();
    let saved = SavedEnv::take(&[
        "TAVILY_API_KEY",
        "BRAVE_API_KEY",
        "EXA_API_KEY",
        "FIRECRAWL_API_KEY",
        "OLLAMA_API_KEY",
        "LH_IGNORE_ENV_KEYS",
    ]);
    let (app, dir) = app_with(vec![]).await;
    let r = browser_router(&app);

    let (status, _, value) = call_json(r.clone(), request("GET", "/api/search", None)).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(
        value,
        json!({
            "available": false,
            "engine": null,
            "reason": "no search engine configured — set a Tavily, Brave, Exa, Firecrawl, or Ollama search API key"
        })
    );

    write_auth(&dir, json!({ "TAVILY_API_KEY": "tvly-test-key" }));
    let (_, _, value) = call_json(r.clone(), request("GET", "/api/search", None)).await;
    assert_eq!(
        value,
        json!({ "available": true, "engine": "tavily", "reason": "search engine: tavily (auto)" })
    );

    // Pinned but keyless: honestly unavailable, never a fallback.
    let (status, _, _) = call_json(
        r.clone(),
        request("PUT", "/api/settings/agent", Some(json!({ "search": { "engine": "exa" } }))),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (_, _, value) = call_json(r, request("GET", "/api/search", None)).await;
    assert_eq!(
        value,
        json!({
            "available": false,
            "engine": null,
            "reason": "search engine is set to \"exa\" but its API key is missing — set the EXA_API_KEY key"
        })
    );
    drop(saved);
}

/// A local stub OpenAI-compatible `/models` endpoint.
fn stub_models_server(body: String) -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let port = listener.local_addr().unwrap().port();
    std::thread::spawn(move || loop {
        let Ok((mut stream, _)) = listener.accept() else {
            return;
        };
        let body = body.clone();
        std::thread::spawn(move || {
            use std::io::{Read, Write};
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 8192];
            let _ = stream.read(&mut buf);
            let response = format!(
                "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{}",
                body.len(),
                body
            );
            let _ = stream.write_all(response.as_bytes());
            let _ = stream.flush();
        });
    });
    port
}

// parity: app/api/custom-provider/route.ts →
// src/server/custom-provider-http.ts (etag gate, discovery, pins,
// disconnect, 64 KiB bound) + custom-provider.ts discoverModels
#[tokio::test]
async fn custom_provider_discover_pins_and_disconnect() {
    let port = stub_models_server(
        r#"{"data":[{"id":"stub-model-2"},{"id":"stub-model-1","image":true,"reasoning":true,"context_length":64000}]}"#
            .to_string(),
    );
    let base_url = format!("http://127.0.0.1:{port}/v1");
    let (app, _dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let cp_headers = |etag: Option<&str>| -> Vec<(String, String)> {
        let mut headers = vec![
            ("host".to_string(), "localhost".to_string()),
            ("origin".to_string(), "http://localhost".to_string()),
            ("content-type".to_string(), "application/json".to_string()),
        ];
        if let Some(etag) = etag {
            headers.push(("if-match".to_string(), etag.to_string()));
        }
        headers
    };
    let raw = |method: &str,
               headers: &[(String, String)],
               bytes: Vec<u8>|
     -> Request<Body> {
        let pairs: Vec<(&str, &str)> =
            headers.iter().map(|(k, v)| (k.as_str(), v.as_str())).collect();
        raw_request(method, "http://localhost/api/custom-provider", &pairs, bytes)
    };

    let (status, headers, value) =
        call_json(r.clone(), request("GET", "/api/custom-provider", None)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(headers["cache-control"], "no-store");
    let etag = headers["etag"].to_str().unwrap().to_string();
    assert_eq!(
        value,
        json!({
            "baseUrl": "",
            "authMode": "keyless",
            "models": [],
            "overrides": {},
            "manualModels": [],
            "keyPresent": false,
            "keySource": "none",
            "keyReuseRequired": false
        })
    );

    // Trusted-origin law: headerless non-browser mutation refuses.
    let (status, _, value) = call_json(
        r.clone(),
        request(
            "POST",
            "/api/custom-provider",
            Some(json!({ "baseUrl": base_url, "authMode": "keyless" })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        value,
        json!({ "error": "Custom configuration requires a trusted same-origin request." })
    );

    // Stale/missing revision refuses before any discovery.
    let body = serde_json::to_vec(&json!({ "baseUrl": base_url, "authMode": "keyless" })).unwrap();
    let (status, _, value) =
        call_json(r.clone(), raw("POST", &cp_headers(None), body.clone())).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        value,
        json!({ "error": "Custom configuration or credentials changed. Reload configuration and retry." })
    );

    // Connect: discovery against the stub returns its models, sorted.
    let (status, headers, value) =
        call_json(r.clone(), raw("POST", &cp_headers(Some(&etag)), body.clone())).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value,
        json!({
            "ok": true,
            // TS detectImage reads modality lists only — a bare
            // `image: true` in the stub row is not a signal.
            "models": [
                { "id": "stub-model-1", "reasoning": true, "context": 64000 },
                { "id": "stub-model-2" }
            ]
        })
    );
    let etag2 = headers["etag"].to_str().unwrap().to_string();
    assert_ne!(etag, etag2, "connect rotated the revision");

    let (_, _, value) = call_json(r.clone(), request("GET", "/api/custom-provider", None)).await;
    assert_eq!(value["baseUrl"], base_url);
    assert_eq!(value["authMode"], "keyless");
    assert_eq!(value["models"].as_array().unwrap().len(), 2);
    assert_eq!(value["keyPresent"], false);
    assert_eq!(value["keySource"], "none");

    // Pins: replace-whole, pruned to live model ids.
    let pins = serde_json::to_vec(&json!({
        "overrides": {
            "stub-model-1": { "context": 32768, "reasoning": true },
            "ghost-model": { "context": 1000 }
        }
    }))
    .unwrap();
    let (status, _, value) =
        call_json(r.clone(), raw("PATCH", &cp_headers(Some(&etag2)), pins)).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(
        value,
        json!({ "ok": true, "overrides": { "stub-model-1": { "context": 32768, "reasoning": true } } })
    );

    let (_, headers, _) = call_json(r.clone(), request("GET", "/api/custom-provider", None)).await;
    let etag3 = headers["etag"].to_str().unwrap().to_string();
    let bad_pin = serde_json::to_vec(&json!({
        "overrides": { "stub-model-1": { "context": 0 } }
    }))
    .unwrap();
    let (status, _, value) =
        call_json(r.clone(), raw("PATCH", &cp_headers(Some(&etag3)), bad_pin)).await;
    assert_eq!(status, StatusCode::BAD_REQUEST);
    assert_eq!(
        value,
        json!({ "error": "context for stub-model-1 must be a whole number of tokens at least 1" })
    );

    // 64 KiB body bound (before any revision law).
    let oversize = serde_json::to_vec(&json!({ "data": "a".repeat(70_000) })).unwrap();
    let (status, _, value) =
        call_json(r.clone(), raw("POST", &cp_headers(Some(&etag3)), oversize)).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE);
    assert_eq!(value, json!({ "error": "Configuration body exceeds 64 KiB." }));

    // Disconnect restores the unconfigured view.
    let (status, headers, value) =
        call_json(r.clone(), raw("DELETE", &cp_headers(Some(&etag3)), vec![])).await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(value, json!({ "ok": true }));
    let _ = headers;
    let (_, _, value) = call_json(r, request("GET", "/api/custom-provider", None)).await;
    assert_eq!(value["baseUrl"], "");
    assert_eq!(value["authMode"], "keyless");
    assert_eq!(value["models"], json!([]));
}

// A chunked (streaming, no `Content-Length`) body over the 64 KiB
// bound must refuse 413 cleanly from the bounded collection — not
// buffer unboundedly, and not fall through to the JSON parse (400).
#[tokio::test]
async fn custom_provider_chunked_oversize_body_is_413() {
    let (app, _dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    // Two chunks, each under the limit, 80_000 bytes in total. A
    // streamed body carries no `Content-Length` header — the
    // declared-length check cannot see this one.
    let chunks: Vec<Result<Bytes, std::convert::Infallible>> = vec![
        Ok(Bytes::from(vec![b'a'; 40_000])),
        Ok(Bytes::from(vec![b'b'; 40_000])),
    ];
    let req = Request::builder()
        .method("POST")
        .uri("http://localhost/api/custom-provider")
        .header("host", "localhost")
        .header("origin", "http://localhost")
        .header("content-type", "application/json")
        .body(Body::from_stream(futures_util::stream::iter(chunks)))
        .unwrap();
    assert!(
        !req.headers().contains_key("content-length"),
        "chunked-shaped body must not declare a length"
    );
    let (status, _, value) = call_json(r, req).await;
    assert_eq!(status, StatusCode::PAYLOAD_TOO_LARGE, "{value}");
    assert_eq!(value, json!({ "error": "Configuration body exceeds 64 KiB." }));
}

// parity: app/api/claude-code/route.ts + src/server/claude-code.ts
// (intent headers, disabled gate, installation shape)
#[tokio::test]
async fn claude_code_status_gating() {
    let (app, _dir) = app_with(vec![]).await;
    let r = browser_router(&app);
    let intent_headers: &[(&str, &str)] = &[
        ("host", "localhost"),
        ("origin", "http://localhost"),
        ("x-learnharness-claude-code", "1"),
    ];

    // Missing intent headers refuse.
    let (status, headers, value) =
        call_json(r.clone(), request("GET", "/api/claude-code", None)).await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(
        value,
        json!({ "error": "Claude Code checks require a same-origin LearnHarness request." })
    );
    assert_eq!(headers["cache-control"], "no-store");
    assert_eq!(headers["x-content-type-options"], "nosniff");

    // Intent present but the opt-in is off.
    let (status, _, value) = call_json(
        r.clone(),
        raw_request("GET", "http://localhost/api/claude-code", intent_headers, vec![]),
    )
    .await;
    assert_eq!(status, StatusCode::FORBIDDEN);
    assert_eq!(value, json!({ "error": "Claude Code is disabled." }));

    // Opt in, then the installation shape (no version pin: whatever
    // binary presence this machine has).
    let (status, _, _) = call_json(
        r.clone(),
        request(
            "PUT",
            "/api/settings/claudeCode",
            Some(json!({ "enabled": true })),
        ),
    )
    .await;
    assert_eq!(status, StatusCode::OK);
    let (status, headers, value) = call_json(
        r,
        raw_request("GET", "http://localhost/api/claude-code", intent_headers, vec![]),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{value}");
    assert_eq!(headers["x-content-type-options"], "nosniff");
    assert_eq!(value["minimumVersion"], "2.1.259");
    let state = value["state"].as_str().unwrap();
    assert!(
        ["not-found", "meets-minimum", "update-required", "version-unchecked"].contains(&state),
        "{value}"
    );
    if state == "not-found" || state == "version-unchecked" {
        assert_eq!(value["version"], Value::Null);
    } else {
        assert!(value["version"].as_str().is_some_and(|v| v
            .split('.')
            .all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))));
    }
}
