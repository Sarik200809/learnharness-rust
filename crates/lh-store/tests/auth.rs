//! Key file behavior. parity: learnharness/src/store/auth.ts,
//! src/server/keys.ts — spec 01. All values are fake.

use std::fs;

use lh_store::{AuthStore, StoreError};

#[test]
fn set_and_remove_preserve_unknown_fields_and_order() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("user/auth.json");
    let store = AuthStore::new(&file);
    assert!(store.load().is_empty());
    store.set("LH_TEST_A", None).unwrap();
    assert!(!file.exists(), "removing an absent key writes nothing");

    fs::create_dir_all(file.parent().unwrap()).unwrap();
    fs::write(
        &file,
        r#"{"LH_TEST_A":"one","future":{"n":1},"LH_TEST_B":"two","LH_TEST_C":"three"}"#,
    )
    .unwrap();
    assert_eq!(
        store.load().len(),
        3,
        "non-strings drop from the ordinary read"
    );
    store.set("LH_TEST_A", Some("uno".into())).unwrap();
    store.set("LH_TEST_B", None).unwrap();
    assert_eq!(
        fs::read_to_string(&file).unwrap(),
        "{\n\t\"LH_TEST_A\": \"uno\",\n\t\"future\": {\n\t\t\"n\": 1\n\t},\n\t\"LH_TEST_C\": \"three\"\n}\n"
    );
}

#[cfg(unix)]
#[test]
fn the_file_is_written_0600() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("auth.json");
    let store = AuthStore::new(&file);
    store.set("LH_TEST_A", Some("one".into())).unwrap();
    let mode = || fs::metadata(&file).unwrap().permissions().mode() & 0o777;
    assert_eq!(mode(), 0o600);
    fs::set_permissions(&file, fs::Permissions::from_mode(0o644)).unwrap();
    store.set("LH_TEST_B", Some("two".into())).unwrap();
    assert_eq!(mode(), 0o600);
}

#[test]
fn a_corrupt_file_reads_empty_and_is_never_overwritten() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("auth.json");
    let store = AuthStore::new(&file);
    for body in ["{ \"LH_TEST_A\": \"secret-value\",, }", "[1]", "null", ""] {
        fs::write(&file, body).unwrap();
        assert!(store.load().is_empty());
        let err = store.set("LH_TEST_B", Some("two".into())).unwrap_err();
        assert!(matches!(err, StoreError::AuthStorage { .. }));
        assert_eq!(err.to_string(), "Authorization storage unavailable");
        assert!(!format!("{err:?}").contains("secret"));
        assert_eq!(fs::read_to_string(&file).unwrap(), body);
    }
}

#[cfg(unix)]
#[test]
fn a_dangling_symlink_is_not_an_absent_file() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("auth.json");
    std::os::unix::fs::symlink(tmp.path().join("gone/auth.json"), &file).unwrap();
    assert!(AuthStore::new(&file)
        .set("LH_TEST_A", Some("one".into()))
        .is_err());
}

#[test]
fn reserved_names_are_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let store = AuthStore::new(&tmp.path().join("auth.json"));
    for name in [
        "CUSTOM_OPENAI_API_KEY",
        "__learnharness_custom_provider_binding",
    ] {
        assert!(matches!(
            store.set(name, Some("x".into())),
            Err(StoreError::ReservedAuthVar)
        ));
    }
}

#[test]
fn the_real_environment_wins() {
    // These variables are only ever set, never removed, and no other test in
    // this binary reads them.
    std::env::set_var("LH_TEST_SHADOWED", "from-env");
    std::env::set_var("OPENROUTER_API_KEY", "from-env");
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("auth.json");
    fs::write(
        &file,
        r#"{"LH_TEST_SHADOWED":"from-file","LH_TEST_FILE_ONLY":"from-file","__learnharness_custom_provider_binding":"{}","CUSTOM_OPENAI_API_KEY":"c","":"x","A=B":"y"}"#,
    )
    .unwrap();
    let store = AuthStore::new(&file);
    let env = store.env_for_providers();
    let names: Vec<&str> = env.iter().map(|(n, _)| n.as_str()).collect();
    assert!(names.contains(&"LH_TEST_FILE_ONLY"));
    assert!(!names.contains(&"LH_TEST_SHADOWED"));
    assert!(!names.contains(&"__learnharness_custom_provider_binding"));
    assert!(!names.contains(&"") && !names.contains(&"A=B"));
    assert_eq!(store.load()["LH_TEST_SHADOWED"], "from-file");

    let present = store.present_keys();
    for name in [
        "LH_TEST_SHADOWED",
        "LH_TEST_FILE_ONLY",
        "OPENROUTER_API_KEY",
        "CUSTOM_OPENAI_API_KEY",
    ] {
        assert_eq!(present.iter().filter(|n| *n == name).count(), 1, "{name}");
    }
    assert!(!present
        .iter()
        .any(|n| n == "__learnharness_custom_provider_binding"));
}
