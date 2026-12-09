//! Settings file behavior. parity: learnharness/src/store/settings.ts,
//! src/core/settings.ts:930 — spec 01

use std::fs;

use lh_core::settings::Settings;
use lh_store::SettingsStore;
use serde_json::{json, Value};

fn store_with(body: Option<&str>) -> (tempfile::TempDir, SettingsStore) {
    let tmp = tempfile::tempdir().unwrap();
    if let Some(body) = body {
        fs::write(tmp.path().join("settings.json"), body).unwrap();
    }
    let store = SettingsStore::new(tmp.path());
    (tmp, store)
}

fn disk(tmp: &tempfile::TempDir) -> Value {
    serde_json::from_str(&fs::read_to_string(tmp.path().join("settings.json")).unwrap()).unwrap()
}

#[test]
fn missing_file_is_default_and_save_creates_it() {
    let tmp = tempfile::tempdir().unwrap();
    let store = SettingsStore::new(&tmp.path().join("data"));
    assert_eq!(store.load().unwrap(), Settings::default());
    let mut s = store.load().unwrap();
    s.set_model_slot("cheap", "p", "i", None);
    store.save(&s).unwrap();
    assert_eq!(
        fs::read_to_string(tmp.path().join("data/settings.json")).unwrap(),
        "{\n\t\"version\": 1,\n\t\"models\": {\n\t\t\"cheap\": {\n\t\t\t\"model\": {\n\t\t\t\t\"provider\": \"p\",\n\t\t\t\t\"id\": \"i\"\n\t\t\t}\n\t\t}\n\t}\n}"
    );
    assert_eq!(store.load().unwrap(), s);
}

#[test]
fn unknown_keys_survive_in_sanitizer_order_and_chat_is_dropped() {
    let (tmp, store) = store_with(Some(
        r#"{"zeta":1,"chat":{"x":1},"compaction":{"thresholdTokens":50000},"version":7,"models":{},"alpha":[2]}"#,
    ));
    store.save(&store.load().unwrap()).unwrap();
    let saved = disk(&tmp);
    let keys: Vec<&str> = saved
        .as_object()
        .unwrap()
        .keys()
        .map(String::as_str)
        .collect();
    // parity: learnharness/src/core/settings.ts:945-993 — known sections are
    // emitted in sanitizer order; `models:{}` sanitizes empty, drops, then
    // rides back verbatim through the unknown-key loop (after `zeta`).
    assert_eq!(keys, ["version", "compaction", "zeta", "models", "alpha"]);
    assert_eq!(saved["version"], json!(7), "a newer version passes through");
}

fn settings_of(v: Value) -> Settings {
    serde_json::from_value(v).unwrap()
}

/// Save `v` and read back what landed on disk.
fn saved(v: Value) -> Value {
    let tmp = tempfile::tempdir().unwrap();
    let store = SettingsStore::new(tmp.path());
    store.save(&settings_of(v)).unwrap();
    disk(&tmp)
}

fn keys_of(v: &Value) -> Vec<&str> {
    v.as_object().unwrap().keys().map(String::as_str).collect()
}

// parity: learnharness/tests/settings.test.ts:69-97 (sanitizeUserSettings
// round-trips a fully valid record field-for-field); the save path is
// src/store/settings.ts:131-133, which sanitizes before writing.
#[test]
fn save_round_trips_a_fully_valid_record() {
    let record = json!({
        "version": 1,
        "general": {"autoUpdate": false},
        "agent": {
            "models": {
                "researcher": {"model": {"provider": "openrouter", "id": "qwen/qwen3.8-flash"}, "thinkingLevel": "high"},
                "visualMaker": {"thinkingLevel": "max"},
            },
            "tools": {"research": false, "quiz": true},
            "prompts": {"system-prompt.md": true, "teacher/20-teaching.md": false},
            "search": {"engine": "brave"},
        },
        "models": {
            "strong": {"model": {"provider": "zai", "id": "glm-5.3-flash"}, "thinkingLevel": "low"},
            "cheap": {"thinkingLevel": "medium"},
        },
        "appearance": {
            "theme": "catppuccin-latte",
            "background": "#ffffff",
            "fontFamily": "Some Font",
            "proseFontSize": 18,
            "sessionNameSerif": false,
            "mdRendering": {"headingWeight": 700, "boldColor": "#ff8800", "italicColor": null},
        },
        "graph": {"enabled": false},
    });
    let out = saved(record.clone());
    assert_eq!(out, record);
    // TS sanitizer emits sections in its own order (settings.ts:948-984):
    // version, general, agent, appearance, models, graph.
    assert_eq!(
        keys_of(&out),
        [
            "version",
            "general",
            "agent",
            "appearance",
            "models",
            "graph"
        ]
    );
}

// parity: learnharness/tests/settings.test.ts:105-111 — absent version
// defaults to CURRENT; unknown keys ride along verbatim.
#[test]
fn save_defaults_absent_version_and_preserves_unknown_keys() {
    let out = saved(json!({"futureSection": {"knob": 3}, "general": {"autoUpdate": true}}));
    assert_eq!(out["version"], json!(1));
    assert_eq!(out["futureSection"], json!({"knob": 3}));
    assert_eq!(out["general"], json!({"autoUpdate": true}));
}

// parity: learnharness/tests/settings.test.ts:58-67 and
// settings-store.test.ts:37-47 — positive safe integers only, no clamping.
#[test]
fn save_worker_concurrency_keeps_safe_integers_and_drops_the_rest() {
    for value in [
        json!(1),
        json!(8),
        json!(100_000),
        json!(9_007_199_254_740_991_i64),
    ] {
        let out = saved(
            json!({"version": 1, "agent": {"workerRequestConcurrency": value, "tools": {"research": false}}}),
        );
        assert_eq!(
            out["agent"],
            json!({"workerRequestConcurrency": value, "tools": {"research": false}}),
            "{value}"
        );
    }
    for value in [
        json!(0),
        json!(-1),
        json!(1.5),
        json!(9_007_199_254_740_992_i64),
        json!("8"),
        json!(""),
        Value::Null,
        json!(true),
        json!([]),
        json!({}),
    ] {
        let out = saved(
            json!({"version": 1, "agent": {"workerRequestConcurrency": value, "tools": {"research": false}}}),
        );
        assert_eq!(
            out["agent"],
            json!({"tools": {"research": false}}),
            "{value}"
        );
    }
}

// parity: learnharness/tests/settings.test.ts:113-140 — wrong-typed fields
// drop to empty sections; extractionChunkTokens clamps/floors/drops.
#[test]
fn save_drops_wrong_typed_fields_and_clamps_chunk_tokens() {
    let out = saved(json!({
        "general": {"autoUpdate": "yes"},
        "agent": {"tools": {"research": "no"}, "prompts": {"system-prompt.md": 1}, "models": {"researcher": "fast"}},
        "appearance": {"theme": "Sepia!", "sessionNameSerif": "true"},
        "graph": {"enabled": 0},
    }));
    assert_eq!(out["general"], json!({}));
    assert_eq!(out["agent"], json!({}));
    assert_eq!(out["appearance"], json!({}));
    assert_eq!(out["graph"], json!({}));

    let chunk = |v: Value| {
        saved(json!({"version": 1, "graph": {"extractionChunkTokens": v}}))["graph"]
            .get("extractionChunkTokens")
            .cloned()
    };
    assert_eq!(chunk(json!(2048)), Some(json!(2048)));
    assert_eq!(chunk(json!(1024.9)), Some(json!(1024)), "fractions floor");
    assert_eq!(
        chunk(json!(10)),
        Some(json!(500)),
        "below the floor clamps up"
    );
    for junk in [
        json!(0),
        json!(-1000),
        json!("4096"),
        Value::Null,
        json!(true),
    ] {
        assert_eq!(chunk(junk.clone()), None, "{junk} drops");
    }
}

// parity: learnharness/tests/settings.test.ts:142-163 — out-of-range numbers
// clamp; invalid colors become null, valid ones pass.
#[test]
fn save_clamps_numbers_and_nulls_invalid_colors() {
    let out =
        saved(json!({"appearance": {"proseFontSize": 99, "mdRendering": {"headingWeight": 999}}}));
    assert_eq!(out["appearance"]["proseFontSize"], json!(24));
    assert_eq!(
        out["appearance"]["mdRendering"]["headingWeight"],
        json!(900)
    );
    let low =
        saved(json!({"appearance": {"proseFontSize": 4, "mdRendering": {"headingWeight": 5}}}));
    assert_eq!(low["appearance"]["proseFontSize"], json!(12));
    assert_eq!(
        low["appearance"]["mdRendering"]["headingWeight"],
        json!(100)
    );

    let out = saved(
        json!({"appearance": {"background": "blue", "mdRendering": {"boldColor": "#f00", "italicColor": 42}}}),
    );
    assert_eq!(out["appearance"]["background"], Value::Null);
    assert_eq!(out["appearance"]["mdRendering"]["boldColor"], json!("#f00"));
    assert_eq!(out["appearance"]["mdRendering"]["italicColor"], Value::Null);
}

// parity: learnharness/tests/settings.test.ts:165-190 — theme/theme-color
// junk drops, dead mode keys drop, bad fontFamily becomes null.
#[test]
fn save_appearance_theme_colors_and_font() {
    let out = saved(
        json!({"appearance": {"theme": "catppuccin-mocha", "colors": {"warning": "#fab387", "surface": null, "sepia": "#000"}}}),
    );
    assert_eq!(out["appearance"]["theme"], json!("catppuccin-mocha"));
    assert_eq!(
        out["appearance"]["colors"],
        json!({"surface": null, "warning": "#fab387"}),
        "only COLOR_OVERRIDE_KEYS survive, in sanitizer order"
    );
    assert_eq!(
        keys_of(&out["appearance"]["colors"]),
        ["surface", "warning"]
    );

    let junk = saved(json!({"appearance": {"theme": "Not A Slug!", "colors": {"error": "red"}}}));
    assert!(junk["appearance"].get("theme").is_none());
    assert_eq!(junk["appearance"]["colors"], json!({"error": null}));

    let out = saved(
        json!({"appearance": {"mode": "light", "lightBackground": "#eeeeee", "background": "#101010"}}),
    );
    assert_eq!(out["appearance"], json!({"background": "#101010"}));

    for bad in [json!(""), json!("   "), json!(12), json!({"name": "x"})] {
        let out = saved(json!({"appearance": {"fontFamily": bad}}));
        assert_eq!(out["appearance"]["fontFamily"], Value::Null);
    }
}

// parity: learnharness/tests/settings.test.ts:192-243 — agent roles, search
// pin, graphTools, partial boolean maps.
#[test]
fn save_agent_roles_search_graph_tools_and_bool_maps() {
    let out = saved(json!({"agent": {"models": {
        "teacher": {"thinkingLevel": "low"},
        "researcher": {"model": {"provider": "openrouter", "id": "x/y"}},
        "extractor": {"model": {"provider": 3, "id": "x/y"}, "thinkingLevel": "high"},
        "auditor": {"thinkingLevel": "banana"},
    }}}));
    let models = &out["agent"]["models"];
    assert!(models.get("teacher").is_none(), "not a background role");
    assert_eq!(
        models["researcher"],
        json!({"model": {"provider": "openrouter", "id": "x/y"}})
    );
    assert_eq!(models["extractor"], json!({"thinkingLevel": "high"}));
    assert!(models.get("auditor").is_none());

    for engine in ["tavily", "exa", "firecrawl", "ollama"] {
        let out = saved(json!({"version": 1, "agent": {"search": {"engine": engine}}}));
        assert_eq!(out["agent"]["search"], json!({"engine": engine}));
    }
    let bad = saved(json!({"version": 1, "agent": {"search": {"engine": "google"}}}));
    assert!(bad["agent"].get("search").is_none());
    let not_object = saved(json!({"version": 1, "agent": {"search": "tavily"}}));
    assert!(not_object["agent"].get("search").is_none());

    for (input, expected) in [
        (json!({"enabled": true}), json!({"enabled": true})),
        (json!({"enabled": false}), json!({"enabled": false})),
        (json!({}), json!({})),
    ] {
        let out = saved(json!({"version": 1, "agent": {"graphTools": input}}));
        assert_eq!(out["agent"]["graphTools"], expected);
    }
    for bad_shape in [json!("on"), json!({"enabled": "yes"})] {
        let out = saved(json!({"version": 1, "agent": {"graphTools": bad_shape}}));
        assert!(out["agent"].get("graphTools").is_none());
    }

    let out = saved(json!({"agent": {"tools": {"quiz": false, "demo": true, "visual": "x"}}}));
    assert_eq!(out["agent"]["tools"], json!({"quiz": false, "demo": true}));
}

// parity: learnharness/src/core/settings.ts:698-710 (sanitizeModels) and
// learnharness/tests/cache-retention.test.ts:46,69.
#[test]
fn save_model_slots_keep_cache_retention_only_when_valid() {
    let out = saved(json!({"version": 1, "models": {
        "vision": {"model": {"provider": "p", "id": "v"}, "cacheRetention": "short"},
        "strong": {"model": {"provider": "p", "id": "s"}, "thinkingLevel": "high", "cacheRetention": "long", "junk": 1},
        "cheap": {"model": {"provider": "p", "id": "c"}, "cacheRetention": "default"},
    }}));
    assert_eq!(
        keys_of(&out["models"]),
        ["strong", "cheap", "vision"],
        "slots are emitted in MODEL_SLOTS order"
    );
    assert_eq!(
        keys_of(&out["models"]["strong"]),
        ["model", "thinkingLevel", "cacheRetention"]
    );
    assert_eq!(out["models"]["strong"]["cacheRetention"], json!("long"));
    assert_eq!(
        out["models"]["cheap"],
        json!({"model": {"provider": "p", "id": "c"}}),
        "invalid retention drops, the model stays"
    );
}

// parity: learnharness/tests/custom-endpoint.test.ts:36-44,59-90 —
// normalizeBaseUrl (settings.ts:295-307) and the customProvider sanitizer
// (settings.ts:752-784).
#[test]
fn save_custom_provider_normalizes_url_and_cleans_models() {
    let cp = |v: Value| {
        saved(json!({"version": 1, "customProvider": v}))["customProvider"]
            .as_object()
            .unwrap()
            .clone()
    };
    let get = |v: &serde_json::Map<String, Value>, k: &str| v.get(k).cloned();

    assert_eq!(
        get(&cp(json!({"baseUrl": "https://host:8000/v1/"})), "baseUrl"),
        Some(json!("https://host:8000/v1"))
    );
    assert_eq!(
        get(&cp(json!({"baseUrl": "  https://host/v1  "})), "baseUrl"),
        Some(json!("https://host/v1"))
    );
    assert_eq!(
        get(&cp(json!({"baseUrl": "https://HOST:443/a"})), "baseUrl"),
        Some(json!("https://host/a")),
        "host lowercases and the default port drops (WHATWG URL)"
    );
    for bad in [
        "file:///etc/passwd",
        "not a url",
        "",
        "ftp://x",
        "https://user@host/v1",
        "https://host/v1?x=1",
    ] {
        assert_eq!(get(&cp(json!({"baseUrl": bad})), "baseUrl"), None, "{bad}");
    }
    assert_eq!(
        get(&cp(json!({"baseUrl": "http://host/v1/../v2"})), "baseUrl"),
        Some(json!("http://host/v2")),
        "dot segments resolve like the URL parser"
    );

    let out = cp(json!({"baseUrl": "https://host:8000/v1/", "models": [
        {"id": " llama-3 "},
        {"id": "gpt", "image": true},
        {"id": "gpt", "image": false},
        {"id": ""},
        "not-an-object",
    ]}));
    assert_eq!(get(&out, "baseUrl"), Some(json!("https://host:8000/v1")));
    assert_eq!(
        get(&out, "models"),
        Some(json!([{"id": "llama-3"}, {"id": "gpt"}])),
        "trimmed, deduped last-wins, image kept only when true"
    );

    let out = cp(json!({"baseUrl": "https://h/v1", "models": [
        {"id": "thinker", "reasoning": true, "context": 5, "maxTokens": -1},
        {"id": "plain", "reasoning": "yes"},
    ]}));
    assert_eq!(
        get(&out, "models"),
        Some(json!([
            {"id": "thinker", "reasoning": true, "context": 5},
            {"id": "plain"},
        ]))
    );

    let out = cp(json!({"authMode": "apiKey", "credentialBindingId": "XYZ", "models": "nope"}));
    assert_eq!(get(&out, "authMode"), Some(json!("apiKey")));
    assert_eq!(
        get(&out, "credentialBindingId"),
        None,
        "not 32 lowercase hex"
    );
    assert_eq!(get(&out, "models"), None, "a non-array models list drops");
}

// parity: learnharness/tests/custom-endpoint.test.ts:94-127,195-200 — pins
// and manual model ids (settings.ts:718-747, 287-291).
#[test]
fn save_custom_provider_pins_and_manual_models() {
    let cp = |v: Value| {
        saved(json!({"version": 1, "customProvider": v}))["customProvider"]
            .as_object()
            .unwrap()
            .clone()
    };
    let out = cp(json!({"baseUrl": "https://h/v1", "overrides": {
        "llama": {"context": 131072, "maxTokens": 8192, "reasoning": true},
        "qwen": {"context": 10},
        "quiet": {"reasoning": false},
        "junk": {"context": "big", "maxTokens": -1, "reasoning": "yes"},
        " ": {"context": 4096},
        "nope": "not-an-object",
    }}));
    assert_eq!(
        out.get("overrides").cloned(),
        Some(json!({
            "llama": {"context": 131072, "maxTokens": 8192, "reasoning": true},
            "qwen": {"context": 10},
            "quiet": {"reasoning": false},
        }))
    );

    let out = cp(json!({"baseUrl": "http://h/v1", "overrides": "nope"}));
    assert!(out.get("overrides").is_none());

    let out = cp(json!({"baseUrl": "http://h/v1", "manualModels": [" a ", "a", "b"]}));
    assert_eq!(out.get("manualModels").cloned(), Some(json!(["a", "b"])));
    let out = cp(json!({"baseUrl": "http://h/v1", "manualModels": []}));
    assert!(out.get("manualModels").is_none());
    let out = cp(
        json!({"baseUrl": "http://h/v1", "manualModels": " doubao-seed-2.1-pro, kimi-k3.1-pro\nqwen/qwen3-max ,, kimi-k3.1-pro "}),
    );
    assert_eq!(
        out.get("manualModels").cloned(),
        Some(json!([
            "doubao-seed-2.1-pro",
            "kimi-k3.1-pro",
            "qwen/qwen3-max"
        ]))
    );
}

// parity: learnharness/src/core/settings.ts:358-366 (sanitizeDictationSettings)
// and learnharness/tests/dictation-language.test.ts:41-55.
#[test]
fn save_dictation_drops_invalid_engine_language_and_model() {
    let out = saved(json!({"version": 1, "dictation": {
        "engine": "custom", "language": "zh-HK",
        "customBaseUrl": " https://HOST:8000/v1/ ", "customModel": "  m  ",
        "groqModel": "whisper-large-v3",
    }}));
    assert_eq!(
        out["dictation"],
        json!({
            "engine": "custom", "language": "zh-HK",
            "customBaseUrl": "https://host:8000/v1", "customModel": "m",
            "groqModel": "whisper-large-v3",
        })
    );

    let out = saved(json!({"version": 1, "dictation": {
        "engine": "bogus", "language": "xx",
        "customBaseUrl": "not a url", "customModel": "  x  ", "groqModel": "nope",
    }}));
    assert_eq!(
        out["dictation"],
        json!({"customBaseUrl": "", "customModel": "x"}),
        "invalid strings still land as the normalized/trimmed empty string"
    );

    for bad in [json!(1), json!("pl"), Value::Null, json!([])] {
        let out = saved(json!({"version": 1, "dictation": bad, "general": {"autoUpdate": false}}));
        assert_eq!(out["dictation"], json!({}));
        assert_eq!(out["general"]["autoUpdate"], json!(false));
    }

    let out = saved(json!({"version": 1, "dictation": {
        "customBaseUrl": format!("https://h/{}", "a".repeat(3000)),
        "customModel": "x".repeat(300),
    }}));
    assert_eq!(
        out["dictation"],
        json!({}),
        "over-length strings drop (settings.ts:362-363)"
    );
}

// parity: learnharness/src/core/settings.ts:896-937 and
// settings-store.test.ts:93-107 — compaction floor clamp, invalid bool drop.
#[test]
fn save_compaction_clamps_to_the_floor_and_drops_invalid_bools() {
    let out = saved(
        json!({"version": 1, "compaction": {"thresholdTokens": 120_000, "includeReasoning": "true"}}),
    );
    assert_eq!(out["compaction"], json!({"thresholdTokens": 120_000}));
    let out = saved(
        json!({"version": 1, "compaction": {"thresholdTokens": 10, "includeReasoning": true}}),
    );
    assert_eq!(out["compaction"]["thresholdTokens"], json!(32_000));
    let out = saved(json!({"version": 1, "compaction": {"thresholdTokens": 40_000.9}}));
    assert_eq!(out["compaction"]["thresholdTokens"], json!(40_000));
}

// parity: learnharness/src/core/settings.ts:475-483 (transcript width) and
// 840-892 (mdRendering, expandByDefault); claudeCode at 960-965.
#[test]
fn save_appearance_width_disclosures_and_claude_code() {
    for good in [46, 48, 120] {
        let out = saved(json!({"appearance": {"transcriptMaxWidth": good}}));
        assert_eq!(out["appearance"]["transcriptMaxWidth"], json!(good));
    }
    for bad in [json!(45), json!(47), json!(121), json!(46.5)] {
        let out = saved(json!({"appearance": {"transcriptMaxWidth": bad}}));
        assert!(
            out["appearance"].get("transcriptMaxWidth").is_none(),
            "{bad} is not an even step in 46..=120"
        );
    }

    let out = saved(json!({"appearance": {
        "mdRendering": "junk",
        "expandByDefault": {"agentThinking": false, "bogus": true, "why": true, "userThinking": "x"},
    }}));
    assert_eq!(out["appearance"]["mdRendering"], json!({}));
    assert_eq!(
        out["appearance"]["expandByDefault"],
        json!({"why": true, "agentThinking": false})
    );
    assert_eq!(
        keys_of(&out["appearance"]["expandByDefault"]),
        ["why", "agentThinking"],
        "disclosure-kinds order, not input order"
    );

    let out = saved(json!({"version": 1, "claudeCode": {"enabled": true, "extra": 1}}));
    assert_eq!(out["claudeCode"], json!({"enabled": true}));
    for bad in [json!({"enabled": "yes"}), json!("junk"), Value::Null] {
        let out = saved(json!({"version": 1, "claudeCode": bad}));
        assert_eq!(out["claudeCode"], json!({}));
    }
}

// parity: learnharness/src/core/settings.ts:985-993 — a section the
// sanitizer declined to emit (non-object, or models sanitizing empty)
// rides back verbatim through the unknown-key loop, exactly like TS.
#[test]
fn save_dropped_sections_ride_back_verbatim_like_ts() {
    let out = saved(json!({"version": 1, "general": "yes", "models": {"strong": "junk"}}));
    assert_eq!(out["general"], json!("yes"));
    assert_eq!(out["models"], json!({"strong": "junk"}));
    let out = saved(json!({"version": 1, "compaction": "x"}));
    assert_eq!(out["compaction"], json!("x"));
    let out = saved(json!({"version": 1, "compaction": [1]}));
    assert_eq!(
        out["compaction"],
        json!({}),
        "an array passes TS's typeof-object compaction check and sanitizes empty"
    );
}

// parity: learnharness/tests/settings-store.test.ts:41-46,59-63,104-106 —
// invalid values already on disk load sanitized (readSettings sanitizes,
// src/store/settings.ts:112), not just on save.
#[test]
fn load_sanitizes_invalid_disk_values_too() {
    let (tmp, store) = store_with(Some(
        r#"{"version":1,"agent":{"workerRequestConcurrency":1.5,"tools":{"research":false}},"appearance":{"codeLigatures":"true","proseFontSize":20,"compactSessionList":"true"},"compaction":{"thresholdTokens":120000,"includeReasoning":"true"}}"#,
    ));
    let loaded = store.load().unwrap();
    assert_eq!(loaded.0["agent"], json!({"tools": {"research": false}}));
    assert_eq!(loaded.0["appearance"], json!({"proseFontSize": 20}));
    assert_eq!(
        loaded.0["compaction"],
        json!({"thresholdTokens": 120_000}),
        "invalid includeReasoning drops; the threshold survives"
    );
    store.save(&loaded).unwrap();
    let on_disk = disk(&tmp);
    assert!(on_disk["agent"].get("workerRequestConcurrency").is_none());
    assert_eq!(on_disk["compaction"], json!({"thresholdTokens": 120_000}));
}

#[test]
fn a_corrupt_file_loads_as_default_and_is_repaired_blocked() {
    for body in ["{ nope", "[]"] {
        let (tmp, store) = store_with(Some(body));
        assert_eq!(store.load().unwrap(), Settings::default());
        store.save(&Settings::default()).unwrap();
        assert_eq!(
            disk(&tmp)["agent"]["fileAccess"],
            json!({"restricted": true, "folders": []})
        );
    }
}

#[test]
fn a_malformed_file_access_policy_stays_blocked() {
    for policy in [
        r#""off""#,
        r#"{"restricted":false,"extra":1}"#,
        r#"{"folders":["rel"]}"#,
    ] {
        let (tmp, store) = store_with(Some(&format!(
            r#"{{"version":1,"agent":{{"fileAccess":{policy}}}}}"#
        )));
        let loaded = store.load().unwrap();
        assert_eq!(
            loaded.0["agent"]["fileAccess"],
            json!({"restricted": true, "folders": []})
        );
        store.save(&Settings::default()).unwrap();
        assert_eq!(disk(&tmp)["agent"]["fileAccess"]["restricted"], json!(true));
    }
}

#[test]
fn a_valid_file_access_policy_is_kept() {
    let (tmp, store) = store_with(Some(
        r#"{"version":1,"agent":{"fileAccess":{"restricted":true,"folders":["~/n"," /a ","/a"]}}}"#,
    ));
    store.save(&store.load().unwrap()).unwrap();
    assert_eq!(
        disk(&tmp)["agent"]["fileAccess"],
        json!({"restricted": true, "folders": ["~/n", "/a"]})
    );
}

/// The saved `customProvider.baseUrl` for a raw input (`None` = dropped).
fn custom_base_url(raw: &str) -> Option<Value> {
    saved(json!({"version": 1, "customProvider": {"baseUrl": raw}}))["customProvider"]
        .get("baseUrl")
        .cloned()
}

// parity: learnharness/src/core/settings.ts:295-307 — normalizeBaseUrl
// delegates to WHATWG `new URL(...)`, which canonicalizes IPv4 numeric
// forms and IDNA/punycode hosts; expected strings verified read-only
// against Node `new URL(input).href` (minus TS's trailing-slash strip).
#[test]
fn save_custom_provider_canonicalizes_ipv4_numeric_and_idna_hosts() {
    for (input, expected) in [
        ("http://0x7f000001/v1", "http://127.0.0.1/v1"),
        ("http://0177.0.0.1/v1", "http://127.0.0.1/v1"),
        ("http://2130706433/v1", "http://127.0.0.1/v1"),
        ("http://127.1/v1", "http://127.0.0.1/v1"),
        ("http://0xc0.0xa8.0.1/v1", "http://192.168.0.1/v1"),
        ("https://münchen.de/v1", "https://xn--mnchen-3ya.de/v1"),
        ("https://MÜNCHEN.DE/v1", "https://xn--mnchen-3ya.de/v1"),
        ("https://faß.de/v1", "https://xn--fa-hia.de/v1"),
        (
            "https://xn--mnchen-3ya.de/v1",
            "https://xn--mnchen-3ya.de/v1",
        ),
        ("https://xn--n3h.com/v1", "https://xn--n3h.com/v1"),
    ] {
        assert_eq!(custom_base_url(input), Some(json!(expected)), "{input}");
    }
    for bad in [
        "http://256.0.0.1/v1",
        "http://0x100000000/v1",
        "http://1.2.3.4.5/v1",
        // Leading-zero parts are octal; digit 8 is invalid (Node-verified).
        "http://08.0.0.1/v1",
    ] {
        assert_eq!(custom_base_url(bad), None, "{bad}");
    }
    // The dictation customBaseUrl shares normalize_base_url
    // (settings.ts:362).
    let out = saved(json!({"version": 1, "dictation": {"customBaseUrl": "http://0x7f000001/v1"}}));
    assert_eq!(
        out["dictation"]["customBaseUrl"],
        json!("http://127.0.0.1/v1")
    );
}

// parity: learnharness/src/core/settings.ts:295-307 — percent-encoded
// hosts are decoded then IDNA/IPv4-canonicalized by the URL parser;
// hosts decoding to forbidden code points reject. IPv6 literals are
// compressed (and embedded IPv4 rewritten to hex groups); zone ids are
// not part of WHATWG URL and reject. Node-verified as above.
#[test]
fn save_custom_provider_canonicalizes_percent_and_ipv6_hosts() {
    for (input, expected) in [
        ("https://%C3%BCber.de/v1", "https://xn--ber-goa.de/v1"),
        ("http://%65xample.com/v1", "http://example.com/v1"),
        ("http://example%2Ecom/v1", "http://example.com/v1"),
        ("http://%31%32%37.0.0.1/v1", "http://127.0.0.1/v1"),
        ("http://[0:0:0:0:0:0:0:1]/v1", "http://[::1]/v1"),
        (
            "http://[2001:0db8:0000:0000:0000:ff00:0042:8329]/v1",
            "http://[2001:db8::ff00:42:8329]/v1",
        ),
        ("http://[::ffff:127.0.0.1]/v1", "http://[::ffff:7f00:1]/v1"),
        ("http://[FE80::ABCD]/v1", "http://[fe80::abcd]/v1"),
    ] {
        assert_eq!(custom_base_url(input), Some(json!(expected)), "{input}");
    }
    for bad in [
        "http://ho%2Fst/v1",
        "http://ho%3Ast/v1",
        "http://%20host/v1",
        "http://%zz/v1",
        "http://ho%00st/v1",
        "http://[fe80::1%25en0]/v1",
        "http://[1:2:3:4:5:6:7:8:9]/v1",
    ] {
        assert_eq!(custom_base_url(bad), None, "{bad}");
    }
}

// parity: learnharness/src/core/settings.ts:295-307 — TS rejection rules
// on top of the URL parser: http(s) only, non-empty username/password
// reject (empty userinfo does not — `""` is falsy), any `?`/`#` in the
// trimmed input rejects, default ports (incl. leading-zero forms) drop,
// scheme/host case folds, path case and percent-encoding survive, and
// trailing slashes strip. Node-verified as above.
#[test]
fn save_custom_provider_url_ports_case_and_rejection_parity() {
    for (input, expected) in [
        ("http://host:80/v1", "http://host/v1"),
        ("https://host:443/v1", "https://host/v1"),
        ("http://host:080/v1", "http://host/v1"),
        ("https://host:0443/v1", "https://host/v1"),
        ("HTTP://HOST/V1", "http://host/V1"),
        ("http://HOST:8080/V1", "http://host:8080/V1"),
        ("http://host:65535/v1", "http://host:65535/v1"),
        ("http://host", "http://host"),
        ("http://host////", "http://host"),
        ("http://localhost:11434", "http://localhost:11434"),
        ("https://@host/v1", "https://host/v1"),
        ("https://:@host/v1", "https://host/v1"),
        ("https://host/%3F", "https://host/%3F"),
    ] {
        assert_eq!(custom_base_url(input), Some(json!(expected)), "{input}");
    }
    for bad in [
        "http://host:65536/v1",
        "https://user:@host/v1",
        "https://:pass@host/v1",
        "https://host/v1?",
        "https://host/v1#",
    ] {
        assert_eq!(custom_base_url(bad), None, "{bad}");
    }
    // Divergence: Node's URL parser accepts invalid punycode labels, so
    // TS keeps them (verified: http://xn--a.com/v1 etc.); the Rust `url`
    // crate 2.5.9 rejects them and they drop here. Pinned so a crate
    // upgrade that accepts them is noticed.
    for divergent in [
        "http://xn--a.com/v1",
        "http://xn--.com/v1",
        "http://xn--invalid_punycode.com/v1",
    ] {
        assert_eq!(custom_base_url(divergent), None, "{divergent}");
    }
}
