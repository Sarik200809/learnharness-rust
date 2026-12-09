//! Plugin manifest / info / state contracts.
//! parity: learnharness/src/core/plugins.ts:30-57,381-422;
//! learnharness/tests/plugins-contract.test.ts:5-32 — spec 05 §2.1.

use lh_core::plugins::{
    compare_plugin_versions, is_plugin_id, is_repository_path, is_sha256_hex,
    parse_plugin_manifest, parse_plugin_manifest_structure, CatalogInstall, PluginInfo,
    PluginOrigin, PluginStatus, PluginsState,
};
use serde_json::{json, Map, Value};

fn manifest() -> Value {
    // parity: learnharness/tests/plugins-contract.test.ts:5
    json!({
        "apiVersion": 1,
        "id": "example-plugin",
        "name": "Example",
        "version": "1.0.0",
        "minAppVersion": "0.3.7",
        "main": "main.js",
        "backend": "backend.cjs",
        "styles": "styles.css",
    })
}

fn err_of(value: &Value, folder: &str, app: &str) -> String {
    parse_plugin_manifest(value, folder, app).unwrap_err()
}

#[test]
fn accepts_combined_and_drops_unknown_fields() {
    // parity: plugins-contract.test.ts:7-8 — TS drops unsupported fields
    // (plugins.ts:419-421 returns only the known keys).
    let mut input = manifest();
    input
        .as_object_mut()
        .unwrap()
        .insert("future".into(), json!(true));
    let parsed = parse_plugin_manifest(&input, "example-plugin", "0.3.7").unwrap();
    assert_eq!(
        parsed,
        parse_plugin_manifest(&manifest(), "example-plugin", "0.3.7").unwrap()
    );
    assert!(parsed.extra.is_empty());
    let text = serde_json::to_string(&parsed).unwrap();
    assert!(!text.contains("future"), "{text}");
    assert_eq!(
        text,
        r#"{"apiVersion":1,"id":"example-plugin","name":"Example","version":"1.0.0","minAppVersion":"0.3.7","main":"main.js","backend":"backend.cjs","styles":"styles.css"}"#
    );
}

#[test]
fn accepts_frontend_only_and_backend_only() {
    // parity: plugins-contract.test.ts:9-10
    let mut fe = manifest();
    let fe_obj = fe.as_object_mut().unwrap();
    fe_obj.remove("backend");
    assert_eq!(
        parse_plugin_manifest(&fe, "example-plugin", "0.4.0")
            .unwrap()
            .main
            .as_deref(),
        Some("main.js")
    );
    let mut be = manifest();
    let be_obj = be.as_object_mut().unwrap();
    be_obj.remove("main");
    be_obj.remove("styles");
    let parsed = parse_plugin_manifest(&be, "example-plugin", "1.0.0").unwrap();
    assert_eq!(parsed.backend.as_deref(), Some("backend.cjs"));
    assert_eq!(parsed.main, None);
    assert_eq!(parsed.styles, None);
}

#[test]
fn keeps_optional_description_and_author_only_when_present() {
    // parity: plugins.ts:420 — spread only when !== undefined.
    let mut with = manifest();
    let obj = with.as_object_mut().unwrap();
    obj.insert("description".into(), json!("A thing"));
    obj.insert("author".into(), json!("Ada"));
    let parsed = parse_plugin_manifest(&with, "example-plugin", "0.3.7").unwrap();
    assert_eq!(parsed.description.as_deref(), Some("A thing"));
    assert_eq!(parsed.author.as_deref(), Some("Ada"));

    let bare = parse_plugin_manifest(&manifest(), "example-plugin", "0.3.7").unwrap();
    assert_eq!(bare.description, None);
    let text = serde_json::to_string(&bare).unwrap();
    assert!(!text.contains("description"), "{text}");
}

#[test]
fn refuses_non_objects() {
    // parity: plugins.ts:391; plugins-contract.test.ts:20 (null, [], {})
    for bad in [Value::Null, json!([]), json!("x"), json!(3), json!(true)] {
        assert_eq!(
            err_of(&bad, "example-plugin", "0.3.7"),
            "manifest.json must be an object",
            "{bad}"
        );
    }
    assert_eq!(
        err_of(&json!({}), "example-plugin", "0.3.7"),
        "Plugin id must match its lowercase-hyphen folder name"
    );
}

#[test]
fn id_must_match_folder_and_pattern() {
    // parity: plugins.ts:393; plugins-contract.test.ts:20,23
    let mismatch = json!({
        "apiVersion": 1, "id": "different", "name": "Example",
        "version": "1.0.0", "minAppVersion": "0.3.7", "main": "main.js",
    });
    assert_eq!(
        err_of(&mismatch, "example-plugin", "0.3.7"),
        "Plugin id must match its lowercase-hyphen folder name"
    );
    assert_eq!(
        err_of(&manifest(), "../example-plugin", "0.3.7"),
        "Plugin id must match its lowercase-hyphen folder name"
    );
    for folder in [
        "Example-Plugin",
        "a--b",
        "-ab",
        "ab-",
        "a_b",
        "a.b",
        "a/b",
        "",
        "a b",
    ] {
        assert!(!is_plugin_id(folder), "{folder}");
    }
    for ok in ["a", "a1", "123", "example-plugin", "a-b-c2"] {
        assert!(is_plugin_id(ok), "{ok}");
    }
    // A numeric-only id is a valid plugin id (and a JS array-index key).
    let numeric = json!({
        "apiVersion": 1, "id": "123", "name": "N",
        "version": "1.0.0", "minAppVersion": "0.1.0", "main": "main.js",
    });
    assert!(parse_plugin_manifest(&numeric, "123", "0.3.7").is_ok());
}

#[test]
fn api_version_must_be_exactly_1() {
    // parity: plugins.ts:394; plugins-contract.test.ts:13
    for bad in [2, 0, -1] {
        let mut m = manifest();
        m.as_object_mut()
            .unwrap()
            .insert("apiVersion".into(), json!(bad));
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            "Unsupported plugin apiVersion (expected 1)"
        );
    }
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("apiVersion".into(), json!("1"));
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "Unsupported plugin apiVersion (expected 1)"
    );
    let mut m = manifest();
    m.as_object_mut().unwrap().remove("apiVersion");
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "Unsupported plugin apiVersion (expected 1)"
    );
    // JS `1.0 === 1`: a float spelling of 1 passes.
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("apiVersion".into(), json!(1.0));
    assert!(parse_plugin_manifest(&m, "example-plugin", "0.3.7").is_ok());
}

#[test]
fn required_string_fields_are_named_in_order() {
    // parity: plugins.ts:395-397 — name, version, minAppVersion, in order.
    for (key, expected) in [
        ("name", "Manifest name is required"),
        ("version", "Manifest version is required"),
        ("minAppVersion", "Manifest minAppVersion is required"),
    ] {
        for bad_value in [Value::Null, json!(""), json!("   "), json!(4)] {
            let mut m = manifest();
            m.as_object_mut().unwrap().insert(key.into(), bad_value);
            assert_eq!(err_of(&m, "example-plugin", "0.3.7"), expected, "{key}");
        }
        let mut m = manifest();
        m.as_object_mut().unwrap().remove(key);
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            expected,
            "missing {key}"
        );
    }
    // name is reported before version when both are bad.
    let m = json!({"apiVersion": 1, "id": "example-plugin"});
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "Manifest name is required"
    );
}

#[test]
fn versions_must_be_numeric_triples() {
    // parity: plugins.ts:398-403; plugins-contract.test.ts:20 ("01.0.0")
    for bad in [
        "1.0", "1.0.0.0", "01.0.0", "1.02.0", "v1.0.0", "1..0", "1.0.x", ".1.0", "1.0.",
    ] {
        let mut m = manifest();
        m.as_object_mut()
            .unwrap()
            .insert("version".into(), json!(bad));
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            "Versions must have three numeric components (x.y.z)",
            "version={bad}"
        );
        let mut m = manifest();
        m.as_object_mut()
            .unwrap()
            .insert("minAppVersion".into(), json!(bad));
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            "Versions must have three numeric components (x.y.z)",
            "minAppVersion={bad}"
        );
    }
    // A malformed app version fails the same way (plugins.ts:405).
    assert_eq!(
        err_of(&manifest(), "example-plugin", "0.3"),
        "Versions must have three numeric components (x.y.z)"
    );
    for ok in ["0.0.0", "10.20.30", "0.3.7"] {
        let mut m = manifest();
        m.as_object_mut()
            .unwrap()
            .insert("version".into(), json!(ok));
        assert!(
            parse_plugin_manifest(&m, "example-plugin", "0.3.7").is_ok(),
            "{ok}"
        );
    }
}

#[test]
fn min_app_version_must_not_exceed_app_version() {
    // parity: plugins.ts:404-410; plugins-contract.test.ts:14-17
    assert_eq!(
        err_of(&manifest(), "example-plugin", "0.3.6"),
        "Requires LearnHarness 0.3.7 or newer"
    );
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("minAppVersion".into(), json!("0.4.0"));
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.99"),
        "Requires LearnHarness 0.4.0 or newer"
    );
    // Equal and newer app versions pass; comparison is component-wise,
    // so 1.0.0 > 0.3.7 even though 0 < 3 in the second component.
    assert!(parse_plugin_manifest(&manifest(), "example-plugin", "0.3.7").is_ok());
    assert!(parse_plugin_manifest(&manifest(), "example-plugin", "0.4.0").is_ok());
    assert!(parse_plugin_manifest(&manifest(), "example-plugin", "1.0.0").is_ok());
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("minAppVersion".into(), json!("1.0.0"));
    assert_eq!(
        err_of(&m, "example-plugin", "0.9.9"),
        "Requires LearnHarness 1.0.0 or newer"
    );
}

#[test]
fn structure_parse_skips_app_compatibility() {
    // parity: plugins.ts:386-388 (parsePluginManifestStructure)
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("minAppVersion".into(), json!("99.0.0"));
    assert!(parse_plugin_manifest_structure(&m, "example-plugin").is_ok());
    assert!(parse_plugin_manifest(&m, "example-plugin", "1.0.0").is_err());
    // ...but structural rules still apply.
    m.as_object_mut()
        .unwrap()
        .insert("apiVersion".into(), json!(2));
    assert_eq!(
        parse_plugin_manifest_structure(&m, "example-plugin").unwrap_err(),
        "Unsupported plugin apiVersion (expected 1)"
    );
}

#[test]
fn description_and_author_must_be_strings() {
    // parity: plugins.ts:411-413; plugins-contract.test.ts:20 (description: 4)
    for key in ["description", "author"] {
        for bad in [json!(4), Value::Null, json!([]), json!({})] {
            let mut m = manifest();
            m.as_object_mut().unwrap().insert(key.into(), bad);
            assert_eq!(
                err_of(&m, "example-plugin", "0.3.7"),
                format!("Manifest {key} must be a string")
            );
        }
    }
}

#[test]
fn entry_files_must_be_root_files_with_the_right_extension() {
    // parity: plugins.ts:414-416; plugins-contract.test.ts:25-30
    for bad in [
        "../main.js",
        "data/main.js",
        "/main.js",
        "assets/main.js",
        "main.cjs",
        "main.js?x",
        ".env.js",
        "main\\x.js",
        "main.min",
        "main.JS",
        "",
        "a b.js",
        "bé.main.js",
    ] {
        let mut m = manifest();
        m.as_object_mut().unwrap().insert("main".into(), json!(bad));
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            "Manifest main must name a root .js file",
            "main={bad:?}"
        );
    }
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("backend".into(), json!("backend.js"));
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "Manifest backend must name a root .cjs file"
    );
    let mut m = manifest();
    m.as_object_mut()
        .unwrap()
        .insert("styles".into(), json!("styles.scss"));
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "Manifest styles must name a root .css file"
    );
    for bad in [json!(4), Value::Null] {
        let mut m = manifest();
        m.as_object_mut().unwrap().insert("main".into(), bad);
        assert_eq!(
            err_of(&m, "example-plugin", "0.3.7"),
            "Manifest main must name a root .js file"
        );
    }
    // Dotted/dashed/underscored root names are fine.
    let mut m = manifest();
    let obj = m.as_object_mut().unwrap();
    obj.insert("main".into(), json!("my-app.min_1.js"));
    obj.insert("styles".into(), json!("a.css"));
    assert!(parse_plugin_manifest(&m, "example-plugin", "0.3.7").is_ok());
}

#[test]
fn needs_an_entry_and_styles_needs_main() {
    // parity: plugins.ts:417-418; plugins-contract.test.ts:20,30
    let mut m = manifest();
    let obj = m.as_object_mut().unwrap();
    obj.remove("main");
    obj.remove("backend");
    obj.remove("styles");
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "A plugin needs a main or backend entry"
    );

    let mut m = manifest();
    m.as_object_mut().unwrap().remove("main");
    assert_eq!(
        err_of(&m, "example-plugin", "0.3.7"),
        "styles requires a frontend main entry"
    );
}

#[test]
fn version_comparison_is_numeric_and_componentwise() {
    use std::cmp::Ordering;
    assert_eq!(
        compare_plugin_versions("1.0.0", "1.0.0"),
        Some(Ordering::Equal)
    );
    assert_eq!(
        compare_plugin_versions("0.10.0", "0.9.9"),
        Some(Ordering::Greater)
    );
    assert_eq!(
        compare_plugin_versions("0.3.7", "1.0.0"),
        Some(Ordering::Less)
    );
    assert_eq!(
        compare_plugin_versions("2.0.0", "1.9.9"),
        Some(Ordering::Greater)
    );
    assert_eq!(compare_plugin_versions("1.0", "1.0.0"), None);
}

#[test]
fn repository_and_sha256_patterns() {
    // parity: community-catalog.ts:10-11
    for ok in ["owner/repo", "a-b/c_d.e-f", "A0/x", "o/r"] {
        assert!(is_repository_path(ok), "{ok}");
    }
    for bad in [
        "/repo",
        "owner/",
        "owner/repo/extra",
        "-owner/repo",
        "owner/-repo",
        "owner/.repo",
        "owner repo/x",
        "own_er/repo",
        "owner/re po",
    ] {
        assert!(!is_repository_path(bad), "{bad}");
    }
    assert!(is_repository_path(&format!("{}/{}", "o".repeat(39), "r")));
    assert!(!is_repository_path(&format!("{}/{}", "o".repeat(40), "r")));
    assert!(is_repository_path(&format!("o/{}", "r".repeat(100))));
    assert!(!is_repository_path(&format!("o/{}", "r".repeat(101))));

    let sha = "a".repeat(64);
    assert!(is_sha256_hex(&sha));
    assert!(!is_sha256_hex(&"A".repeat(64)));
    assert!(!is_sha256_hex(&"a".repeat(63)));
    assert!(!is_sha256_hex(&"g".repeat(64)));
}

#[test]
fn plugin_info_shapes() {
    // parity: plugins.ts:44-57; plugin-host.ts:189 (discovered), :491 (blocked)
    let manifest = parse_plugin_manifest(&manifest(), "example-plugin", "0.3.7").unwrap();
    let info = PluginInfo::discovered(
        "example-plugin".into(),
        PluginOrigin::Community,
        manifest,
        "abc123".into(),
    );
    assert!(!info.enabled);
    assert_eq!(info.status, PluginStatus::Disabled);
    assert_eq!(info.origin.as_str(), "community");
    assert_eq!(info.name(), Some("Example"));
    assert_eq!(info.version(), Some("1.0.0"));
    assert!(!info.restart_required());
    assert_eq!(info.error, None);
    let text = serde_json::to_string(&info).unwrap();
    assert!(text.contains(r#""origin":"community""#), "{text}");
    assert!(text.contains(r#""status":"disabled""#), "{text}");
    assert!(!text.contains("restartRequired"), "{text}");
    assert!(!text.contains("repository"), "{text}");

    let blocked = PluginInfo::blocked("broken".into(), PluginOrigin::Core, "boom".into());
    assert_eq!(blocked.status, PluginStatus::Error);
    assert_eq!(blocked.revision, "");
    assert_eq!(blocked.error.as_deref(), Some("boom"));
    assert_eq!(blocked.manifest, None);
    assert_eq!(blocked.name(), None);

    // Round-trip through serde keeps the TS wire shape.
    let back: PluginInfo = serde_json::from_str(&text).unwrap();
    assert_eq!(back.id, "example-plugin");
    assert_eq!(back.manifest.unwrap().id, "example-plugin");
}

fn state_value() -> Value {
    json!({
        "version": 1,
        "enabled": {"flashcards": true, "drawing-pad": false},
        "communityEnabled": true,
        "catalog": {
            "some-plugin": {
                "repository": "owner/repo",
                "revision": "a".repeat(64),
                "tree": "b".repeat(64),
            }
        },
    })
}

#[test]
fn plugins_state_default_and_helpers() {
    // parity: plugin-host.ts:118 (absent-file default)
    let state = PluginsState::default();
    assert_eq!(state.version, 1);
    assert!(state.enabled.is_empty());
    assert!(!state.community_enabled);
    assert!(state.catalog.is_empty());
    // New plugins start disabled.
    assert!(!state.is_enabled("flashcards"));
    assert_eq!(
        state.to_value(),
        json!({"version": 1, "enabled": {}, "communityEnabled": false, "catalog": {}})
    );

    let mut state = PluginsState::default();
    state.set_enabled("flashcards", true);
    state.set_enabled("drawing-pad", false);
    assert!(state.is_enabled("flashcards"));
    assert!(!state.is_enabled("drawing-pad"));
    assert!(!state.is_enabled("never-seen"));
    // Existing keys keep position, new keys append (JS assignment).
    state.set_enabled("flashcards", false);
    let keys: Vec<&String> = state.enabled.keys().collect();
    assert_eq!(keys, ["flashcards", "drawing-pad"]);
    assert!(!state.is_enabled("flashcards"));
}

#[test]
fn plugins_state_parse_valid_and_normalizes() {
    // parity: plugin-host.ts:120-136
    let state = PluginsState::parse(&state_value()).unwrap();
    assert!(state.is_enabled("flashcards"));
    assert!(!state.is_enabled("drawing-pad"));
    assert!(state.community_enabled);
    let install = state.catalog_install("some-plugin").unwrap();
    assert_eq!(install.repository, "owner/repo");
    assert_eq!(install.revision, "a".repeat(64));
    assert_eq!(install.tree, "b".repeat(64));

    // Unknown top-level and install fields are dropped (:133, :136).
    let mut v = state_value();
    v.as_object_mut()
        .unwrap()
        .insert("future".into(), json!(true));
    v["catalog"]["some-plugin"]
        .as_object_mut()
        .unwrap()
        .insert("extra".into(), json!(1));
    let state = PluginsState::parse(&v).unwrap();
    assert!(!state.to_value().as_object().unwrap().contains_key("future"));
    let install = state.catalog_install("some-plugin").unwrap();
    assert!(install.extra.is_empty());

    // Absent communityEnabled/catalog read as false/{} (:127, :136).
    let minimal = json!({"version": 1, "enabled": {}});
    let state = PluginsState::parse(&minimal).unwrap();
    assert!(!state.community_enabled);
    assert!(state.catalog.is_empty());

    // Field order of to_value mirrors the TS State literal (:136).
    let value = state.to_value();
    let keys: Vec<&String> = value.as_object().unwrap().keys().collect();
    assert_eq!(keys, ["version", "enabled", "communityEnabled", "catalog"]);
}

#[test]
fn plugins_state_parse_refusals() {
    // parity: plugin-host.ts:121-132 — every message verbatim.
    for bad in [
        Value::Null,
        json!([]),
        json!({"version": 2, "enabled": {}}),
        json!({"enabled": {}}),
        json!({"version": 1}),
        json!({"version": 1, "enabled": []}),
        json!({"version": "1", "enabled": {}}),
    ] {
        assert_eq!(
            PluginsState::parse(&bad).unwrap_err(),
            "Invalid or unsupported plugins-state.json",
            "{bad}"
        );
    }
    for enabled in [
        json!({"MixedCase": true}),
        json!({"with.dot": true}),
        json!({"ok-plugin": "yes"}),
        json!({"ok-plugin": 1}),
    ] {
        let v = json!({"version": 1, "enabled": enabled});
        assert_eq!(
            PluginsState::parse(&v).unwrap_err(),
            "Invalid plugins-state.json enabled entry",
            "{v}"
        );
    }
    let v = json!({"version": 1, "enabled": {}, "communityEnabled": "yes"});
    assert_eq!(
        PluginsState::parse(&v).unwrap_err(),
        "Invalid community plugin mode"
    );
    for catalog in [
        json!({"Bad_ID": {"repository": "o/r", "revision": "a".repeat(64), "tree": "b".repeat(64)}}),
        json!({"ok-plugin": []}),
        json!({"ok-plugin": {"repository": "not a repo", "revision": "a".repeat(64), "tree": "b".repeat(64)}}),
        json!({"ok-plugin": {"repository": "o/r", "revision": "A".repeat(64), "tree": "b".repeat(64)}}),
        json!({"ok-plugin": {"repository": "o/r", "revision": "a".repeat(64)}}),
        json!({"ok-plugin": {"repository": "o/r", "revision": "a".repeat(63), "tree": "b".repeat(64)}}),
    ] {
        let v = json!({"version": 1, "enabled": {}, "catalog": catalog});
        assert_eq!(
            PluginsState::parse(&v).unwrap_err(),
            "Invalid catalog plugin state entry",
            "{v}"
        );
    }
    // catalog present but not an object gets the state-level message
    // (plugin-host.ts:130).
    for catalog in [json!(4), json!([]), json!("x"), Value::Null] {
        let v = json!({"version": 1, "enabled": {}, "catalog": catalog});
        assert_eq!(
            PluginsState::parse(&v).unwrap_err(),
            "Invalid catalog plugin state",
            "{v}"
        );
    }
}

#[test]
fn catalog_install_round_trip_through_state() {
    let mut state = PluginsState::default();
    state.set_catalog_install(
        "some-plugin",
        &CatalogInstall {
            repository: "owner/repo".into(),
            revision: "a".repeat(64),
            tree: "b".repeat(64),
            extra: Map::new(),
        },
    );
    let reparsed = PluginsState::parse(&state.to_value()).unwrap();
    assert_eq!(
        reparsed.catalog_install("some-plugin"),
        state.catalog_install("some-plugin")
    );
}
