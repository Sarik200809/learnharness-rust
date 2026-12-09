//! HTTP conformance for the H1 surface, driven through the real
//! router (guard included) with tower oneshot against a temp-data
//! `App` on the scripted faux provider — the black-box parity shape.
//! parity: learnharness/app/api/** (route files cited per test),
//! learnharness/src/server/desktop-access.ts, spec 03 Appendix A.

use std::collections::VecDeque;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::body::{to_bytes, Body};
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
    let (status, _, value) = call_json(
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
                // DEV-H1 pinned: even a running chat gets the settled
                // terminal from /stream (no TurnLog replay yet).
                let (sstatus, _, bytes) = call(
                    r.clone(),
                    request("GET", &format!("/api/chats/{}/stream", created.id), None),
                )
                .await;
                assert_eq!(sstatus, StatusCode::OK);
                let text = String::from_utf8_lossy(&bytes);
                assert!(text.contains("turn-settled"), "{text}");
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
