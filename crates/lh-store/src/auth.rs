//! The flat `{ENV_VAR: key}` file. TS: `src/store/auth.ts`, with the env
//! precedence of `src/server/keys.ts`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};

use lh_core::custom_provider_auth::{parse_custom_auth_binding, CustomAuthBinding};

use crate::atomic::{create_parent, is_truly_absent, write_text_atomic};
use crate::auth_keys::{
    AUTH_KEY_IDS, CUSTOM_AUTH_BINDING, CUSTOM_PROVIDER_ENV_VAR, PROVIDER_ENV_VARS,
};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS runs every read-modify-write on one thread; this does the same job.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

/// Custom transcription credentials are private to their one API base URL.
/// Never project the record into the ordinary key inventory or environment.
/// TS: `CUSTOM_STT_AUTH` (`src/store/auth.ts:30`).
pub const CUSTOM_STT_AUTH: &str = "LH_CUSTOM_STT_AUTH";

/// The bound custom-transcription credential. TS: `CustomSttAuth`
/// (`src/store/auth.ts:31`): stored as an object value
/// `{"baseUrl": .., "key": ..}` under [`CUSTOM_STT_AUTH`], never as a
/// plain env-style string entry.
#[derive(Clone, PartialEq, Eq)]
pub struct CustomSttAuth {
    /// The normalized API base the key is bound to.
    pub base_url: String,
    pub key: String,
}

/// The key is a secret: `Debug` (log lines, panic messages) must
/// never print it.
impl std::fmt::Debug for CustomSttAuth {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("CustomSttAuth")
            .field("base_url", &self.base_url)
            .field("key", &"[REDACTED]")
            .finish()
    }
}

/// Hand scan of the TS credential grammar `/^[!-~]{1,8192}$/`
/// (`src/store/auth.ts:161`, `src/server/custom-stt-key.ts:44`): 1–8192
/// printable-ASCII bytes, no spaces or controls. (ASCII-only, so bytes
/// and JS UTF-16 units coincide.)
pub fn is_valid_custom_stt_key(key: &str) -> bool {
    let bytes = key.as_bytes();
    !bytes.is_empty()
        && bytes.len() <= 8192
        && bytes.iter().all(|b| (0x21..=0x7e).contains(b))
}

/// The key file. It is re-read on every access, so hand edits take effect.
/// This type has no `Debug` view of any key.
#[derive(Debug, Clone)]
pub struct AuthStore {
    file: PathBuf,
}

/// `LH_IGNORE_ENV_KEYS=1`: environment keys do not count, only the file does.
/// TS: `envKeysIgnored`.
fn env_keys_ignored() -> bool {
    std::env::var_os("LH_IGNORE_ENV_KEYS").is_some_and(|v| v == "1")
}

/// Is `name` set in the real environment (under the switch above, never)?
/// This process never writes keys into its own environment.
fn real_env_has(name: &str) -> bool {
    let valid = !name.is_empty() && !name.contains(['=', '\0']);
    valid && !env_keys_ignored() && std::env::var_os(name).is_some()
}

impl AuthStore {
    pub fn new(auth_file: &Path) -> Self {
        Self {
            file: auth_file.to_path_buf(),
        }
    }

    /// The strict read behind every write: only an absent file is empty.
    /// TS: `readStoredMap`.
    fn read_strict(&self) -> Result<Map<String, Value>, StoreError> {
        let bytes = match fs::read(&self.file) {
            Ok(bytes) => bytes,
            Err(e) if e.kind() == io::ErrorKind::NotFound && is_truly_absent(&self.file) => {
                return Ok(Map::new());
            }
            Err(e) => {
                return Err(StoreError::AuthStorage {
                    kind: Some(e.kind()),
                })
            }
        };
        match parse_ts_json(&String::from_utf8_lossy(&bytes)) {
            Ok(Value::Object(map)) => Ok(map),
            // The parse error is dropped on purpose: it could quote a secret.
            _ => Err(StoreError::AuthStorage { kind: None }),
        }
    }

    /// The string entries in file order.
    fn entries(&self) -> Vec<(String, String)> {
        match self.read_strict() {
            Ok(map) => map
                .into_iter()
                // TS `stringVars` (`auth.ts:81-85`): the custom-STT record is
                // excluded from the ordinary string projection even when a
                // hand edit stores it as a plain string.
                .filter(|(k, _)| k != CUSTOM_STT_AUTH)
                .filter_map(|(k, v)| match v {
                    Value::String(s) => Some((k, s)),
                    _ => None,
                })
                .collect(),
            Err(_) => {
                tracing::warn!("auth file is unreadable or corrupt; reading it as empty");
                Vec::new()
            }
        }
    }

    /// The saved string values; an absent or corrupt file is empty.
    /// TS: `authVars`.
    pub fn load(&self) -> BTreeMap<String, String> {
        self.entries().into_iter().collect()
    }

    /// Save a value, or with `None` remove it (removing an absent one writes
    /// nothing). Other entries are preserved as they are. The file is replaced
    /// atomically at mode 0600, and never when it cannot be read reliably.
    /// Key shape checks belong to the caller (TS `src/server/keys.ts`).
    /// TS: `setAuthVar` / `deleteAuthVar`.
    pub fn set(&self, env_var: &str, value: Option<String>) -> Result<(), StoreError> {
        if env_var == CUSTOM_AUTH_BINDING
            || env_var == CUSTOM_PROVIDER_ENV_VAR
            || env_var == CUSTOM_STT_AUTH
        {
            return Err(StoreError::ReservedAuthVar);
        }
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut map = self.read_strict()?;
        match value {
            Some(value) => {
                map.insert(env_var.to_string(), Value::String(value));
            }
            None => {
                if map.shift_remove(env_var).is_none() {
                    return Ok(());
                }
            }
        }
        let text = format!("{}\n", to_ts_json(&Value::Object(map)));
        create_parent(&self.file)
            .and_then(|()| write_text_atomic(&self.file, &text, Some(0o600), false))
            .map_err(|e| StoreError::AuthStorage {
                kind: Some(e.kind()),
            })
    }

    /// The strict custom read (TS `readCustomMap`, `src/store/auth.ts:129-134`):
    /// the strict map, plus validation of just the custom pair — a present
    /// binding must parse, a present custom key must be a string. Any failure
    /// is an error (the TS `customAuthState` catch → `readable: false`), never
    /// a silent empty.
    fn read_custom_map(&self) -> Result<Map<String, Value>, StoreError> {
        let map = self.read_strict()?;
        if let Some(raw) = map.get(CUSTOM_AUTH_BINDING) {
            let valid = raw
                .as_str()
                .is_some_and(|s| parse_custom_auth_binding(s).is_some());
            if !valid {
                return Err(StoreError::AuthStorage { kind: None });
            }
        }
        if let Some(key) = map.get(CUSTOM_PROVIDER_ENV_VAR) {
            if !key.is_string() {
                return Err(StoreError::AuthStorage { kind: None });
            }
        }
        Ok(map)
    }

    /// One immutable snapshot of the custom pair (TS `readCustomAuth`,
    /// `src/store/auth.ts:139-142`): the parsed binding and the file key, as
    /// captured together. Keyless callers never need the key — but taking
    /// the snapshot is still one atomic record read.
    pub fn read_custom_auth(
        &self,
    ) -> Result<(Option<CustomAuthBinding>, Option<String>), StoreError> {
        let map = self.read_custom_map()?;
        let binding = map
            .get(CUSTOM_AUTH_BINDING)
            .and_then(Value::as_str)
            .and_then(parse_custom_auth_binding);
        let file_key = map
            .get(CUSTOM_PROVIDER_ENV_VAR)
            .and_then(Value::as_str)
            .map(str::to_string);
        Ok((binding, file_key))
    }

    /// Replace just the custom pair in ONE atomic record write (TS
    /// `writeCustomAuth`, `src/store/auth.ts:144-152`): `None` binding/file
    /// key deletes its entry. The binding is validated by round-tripping the
    /// exact string TS would store (`JSON.stringify(binding)`); unrelated
    /// entries are preserved verbatim. Unlike [`AuthStore::set`], the write
    /// happens even when nothing changes (TS `writeMap` is unconditional).
    pub fn write_custom_auth(
        &self,
        binding: Option<&CustomAuthBinding>,
        file_key: Option<&str>,
    ) -> Result<(), StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut map = self.read_custom_map()?;
        let binding_text = match binding {
            Some(binding) => {
                let text = serde_json::to_string(binding)
                    .map_err(|_| StoreError::AuthStorage { kind: None })?;
                if parse_custom_auth_binding(&text).is_none() {
                    return Err(StoreError::AuthStorage { kind: None });
                }
                Some(text)
            }
            None => None,
        };
        match file_key {
            Some(key) => {
                map.insert(CUSTOM_PROVIDER_ENV_VAR.to_string(), Value::String(key.to_string()));
            }
            None => {
                map.shift_remove(CUSTOM_PROVIDER_ENV_VAR);
            }
        }
        match binding_text {
            Some(text) => {
                map.insert(CUSTOM_AUTH_BINDING.to_string(), Value::String(text));
            }
            None => {
                map.shift_remove(CUSTOM_AUTH_BINDING);
            }
        }
        let text = format!("{}\n", to_ts_json(&Value::Object(map)));
        create_parent(&self.file)
            .and_then(|()| write_text_atomic(&self.file, &text, Some(0o600), false))
            .map_err(|e| StoreError::AuthStorage {
                kind: Some(e.kind()),
            })
    }

    /// Read the bound custom-transcription credential (TS
    /// `readCustomSttAuth`, `src/store/auth.ts:156-164`): malformed or
    /// absent records are unusable and read as `None` — the record must be
    /// an object with string `baseUrl` and a `key` matching
    /// `/^[!-~]{1,8192}$/`, and any storage failure is swallowed to `None`
    /// exactly like the TS try/catch.
    pub fn read_custom_stt_auth(&self) -> Option<CustomSttAuth> {
        let map = self.read_strict().ok()?;
        let raw = map.get(CUSTOM_STT_AUTH)?.as_object()?;
        let base_url = raw.get("baseUrl")?.as_str()?;
        let key = raw.get("key")?.as_str()?;
        if !is_valid_custom_stt_key(key) {
            return None;
        }
        Some(CustomSttAuth {
            base_url: base_url.to_string(),
            key: key.to_string(),
        })
    }

    /// Write (or with `None`, clear) the bound credential (TS
    /// `writeCustomSttAuth`, `src/store/auth.ts:166-174`): strict read
    /// first (a corrupt file errors and is never rewritten), unrelated
    /// entries preserved verbatim, one atomic write at mode 0600.
    /// Clearing an absent credential writes nothing (TS early return);
    /// setting one always writes, like TS `writeMap`.
    pub fn write_custom_stt_auth(
        &self,
        credential: Option<&CustomSttAuth>,
    ) -> Result<(), StoreError> {
        let _guard = WRITE_LOCK.lock().unwrap_or_else(PoisonError::into_inner);
        let mut map = self.read_strict()?;
        match credential {
            Some(credential) => {
                let mut record = Map::new();
                record.insert("baseUrl".into(), Value::String(credential.base_url.clone()));
                record.insert("key".into(), Value::String(credential.key.clone()));
                map.insert(CUSTOM_STT_AUTH.to_string(), Value::Object(record));
            }
            None => {
                if map.shift_remove(CUSTOM_STT_AUTH).is_none() {
                    return Ok(());
                }
            }
        }
        let text = format!("{}\n", to_ts_json(&Value::Object(map)));
        create_parent(&self.file)
            .and_then(|()| write_text_atomic(&self.file, &text, Some(0o600), false))
            .map_err(|e| StoreError::AuthStorage {
                kind: Some(e.kind()),
            })
    }

    /// Saved keys whose env var is not already set in the real environment
    /// (environment wins), for passing to a child process. TS: the fill-gap
    /// of `initAuthEnv`.
    pub fn env_for_providers(&self) -> Vec<(String, String)> {
        self.entries()
            .into_iter()
            .filter(|(name, value)| {
                // A hand-edited name or value the OS cannot carry is skipped.
                let passable =
                    !name.is_empty() && !name.contains(['=', '\0']) && !value.contains('\0');
                passable && name != CUSTOM_AUTH_BINDING && !real_env_has(name)
            })
            .collect()
    }

    /// Env var names that have a key from the environment or the file: curated
    /// keys, then other file entries, then provider keys found only in the
    /// environment. TS: the `present` rows of `resolveKeyStatuses`.
    pub fn present_keys(&self) -> Vec<String> {
        let file: Vec<String> = self.entries().into_iter().map(|(name, _)| name).collect();
        let mut out: Vec<String> = Vec::new();
        let names = AUTH_KEY_IDS
            .iter()
            .copied()
            .chain(file.iter().map(String::as_str))
            .chain(PROVIDER_ENV_VARS.iter().copied());
        for name in names {
            let present = real_env_has(name) || file.iter().any(|f| f == name);
            if name != CUSTOM_AUTH_BINDING
                && name != CUSTOM_STT_AUTH
                && present
                && !out.iter().any(|n| n == name)
            {
                out.push(name.to_string());
            }
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lh_core::custom_provider_auth::CUSTOM_AUTH_BINDING as CORE_BINDING_KEY;

    fn test_binding() -> CustomAuthBinding {
        CustomAuthBinding {
            version: 1,
            id: "0123456789abcdef0123456789abcdef".to_string(),
            base_url: Some("http://127.0.0.1:11434/v1".to_string()),
            auth_mode: "apiKey".to_string(),
            file_key_base_url: Some("http://127.0.0.1:11434/v1".to_string()),
        }
    }

    // parity: learnharness/src/store/auth.ts:139-152 readCustomAuth/writeCustomAuth
    #[test]
    fn custom_pair_round_trips_and_preserves_unrelated_entries() {
        assert_eq!(CUSTOM_AUTH_BINDING, CORE_BINDING_KEY);
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let store = AuthStore::new(&file);
        store.set("OPENROUTER_API_KEY", Some("or-key".into())).unwrap();

        // Absent pair reads as (None, None).
        assert_eq!(store.read_custom_auth().unwrap(), (None, None));

        let binding = test_binding();
        store
            .write_custom_auth(Some(&binding), Some("custom-secret"))
            .unwrap();
        let (read_binding, read_key) = store.read_custom_auth().unwrap();
        assert_eq!(read_binding, Some(binding.clone()));
        assert_eq!(read_key.as_deref(), Some("custom-secret"));
        // Unrelated entry untouched; binding stored as the JSON string TS writes.
        let raw: Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(raw["OPENROUTER_API_KEY"], "or-key");
        assert_eq!(
            raw[CUSTOM_AUTH_BINDING],
            serde_json::to_string(&binding).unwrap()
        );
        // The ordinary projection still surfaces both string entries (TS
        // stringVars keeps the custom key; only the binding is filtered
        // from env passing below).
        assert_eq!(store.load().get("OPENROUTER_API_KEY").map(String::as_str), Some("or-key"));

        // Deleting the pair removes both keys, keeps the rest.
        store.write_custom_auth(None, None).unwrap();
        assert_eq!(store.read_custom_auth().unwrap(), (None, None));
        let raw: Value =
            serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert!(raw.get(CUSTOM_AUTH_BINDING).is_none());
        assert!(raw.get(CUSTOM_PROVIDER_ENV_VAR).is_none());
        assert_eq!(raw["OPENROUTER_API_KEY"], "or-key");
    }

    // parity: learnharness/src/store/auth.ts:129-134 readCustomMap validation
    #[test]
    fn custom_reads_reject_malformed_pairs() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let store = AuthStore::new(&file);
        // Binding present but unparseable.
        fs::write(
            &file,
            format!("{{\n\t\"{CUSTOM_AUTH_BINDING}\": \"not-a-binding\"\n}}\n"),
        )
        .unwrap();
        assert!(store.read_custom_auth().is_err());
        // Binding present but not a string at all.
        fs::write(&file, format!("{{\n\t\"{CUSTOM_AUTH_BINDING}\": 7\n}}\n")).unwrap();
        assert!(store.read_custom_auth().is_err());
        // Custom key present but not a string.
        fs::write(
            &file,
            format!("{{\n\t\"{CUSTOM_PROVIDER_ENV_VAR}\": 7\n}}\n"),
        )
        .unwrap();
        assert!(store.read_custom_auth().is_err());
        // Corrupt file entirely.
        fs::write(&file, "{oops").unwrap();
        assert!(store.read_custom_auth().is_err());
    }

    // parity: learnharness/src/store/auth.ts:156-174 read/writeCustomSttAuth,
    // tests/batch-stt.test.ts:303-321 (bound, hidden, preserved, 0600)
    #[test]
    fn custom_stt_auth_round_trips_and_stays_hidden() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let store = AuthStore::new(&file);
        store.set("OPENROUTER_API_KEY", Some("or-key".into())).unwrap();
        assert_eq!(store.read_custom_stt_auth(), None);

        let cred = CustomSttAuth {
            base_url: "http://localhost:8000/v1".into(),
            key: "secret".into(),
        };
        store.write_custom_stt_auth(Some(&cred)).unwrap();
        assert_eq!(store.read_custom_stt_auth(), Some(cred.clone()));
        // Stored as the {baseUrl, key} object TS writes; unrelated entries kept.
        let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert_eq!(
            raw[CUSTOM_STT_AUTH],
            serde_json::json!({"baseUrl": "http://localhost:8000/v1", "key": "secret"})
        );
        assert_eq!(raw["OPENROUTER_API_KEY"], "or-key");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(
                fs::metadata(&file).unwrap().permissions().mode() & 0o777,
                0o600
            );
        }
        // Projection exclusion: never in load(), present_keys(), or the
        // sidecar env fill (TS auth.ts:83 stringVars filter).
        assert!(!store.load().contains_key(CUSTOM_STT_AUTH));
        assert!(!store.present_keys().iter().any(|k| k == CUSTOM_STT_AUTH));
        assert!(!store
            .env_for_providers()
            .iter()
            .any(|(k, _)| k == CUSTOM_STT_AUTH));
        // The generic write path refuses the reserved name (TS :136).
        assert!(matches!(
            store.set(CUSTOM_STT_AUTH, Some("x".into())),
            Err(StoreError::ReservedAuthVar)
        ));

        // Clear removes just the record; clearing again writes nothing.
        store.write_custom_stt_auth(None).unwrap();
        assert_eq!(store.read_custom_stt_auth(), None);
        let raw: Value = serde_json::from_str(&fs::read_to_string(&file).unwrap()).unwrap();
        assert!(raw.get(CUSTOM_STT_AUTH).is_none());
        assert_eq!(raw["OPENROUTER_API_KEY"], "or-key");
        let before = fs::read(&file).unwrap();
        store.write_custom_stt_auth(None).unwrap();
        assert_eq!(fs::read(&file).unwrap(), before);
    }

    // parity: learnharness/src/store/auth.ts:156-164 (malformed -> undefined)
    #[test]
    fn custom_stt_reads_malformed_as_none_and_writes_refuse_corrupt() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let store = AuthStore::new(&file);
        let cred = CustomSttAuth {
            base_url: "http://localhost:8000/v1".into(),
            key: "secret".into(),
        };
        for malformed in [
            format!("{{\"{CUSTOM_STT_AUTH}\": \"a-plain-string\"}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": {{\"baseUrl\": 7, \"key\": \"s\"}}}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": {{\"baseUrl\": \"b\"}}}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": {{\"key\": \"s\"}}}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": {{\"baseUrl\": \"b\", \"key\": \"\"}}}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": {{\"baseUrl\": \"b\", \"key\": \"has space\"}}}}"),
            format!("{{\"{CUSTOM_STT_AUTH}\": [\"b\", \"s\"]}}"),
        ] {
            fs::write(&file, &malformed).unwrap();
            assert_eq!(store.read_custom_stt_auth(), None, "must reject: {malformed}");
            // A hand-edited plain-string record is also hidden from load().
            assert!(!store.load().contains_key(CUSTOM_STT_AUTH));
        }
        // Key grammar boundaries: 8192 printable ASCII pass, 8193 fail.
        assert!(is_valid_custom_stt_key(&"k".repeat(8192)));
        assert!(!is_valid_custom_stt_key(&"k".repeat(8193)));
        assert!(!is_valid_custom_stt_key(""));
        assert!(is_valid_custom_stt_key("semi;ok?no"));
        assert!(is_valid_custom_stt_key("!~Az09_-."));
        // Corrupt file: reads swallow to None; writes error and preserve it
        // (TS writeCustomSttAuth strict read, batch-stt.test.ts:330-332).
        fs::write(&file, "{malformed").unwrap();
        assert_eq!(store.read_custom_stt_auth(), None);
        assert!(store.write_custom_stt_auth(Some(&cred)).is_err());
        assert_eq!(fs::read_to_string(&file).unwrap(), "{malformed");
    }

    #[test]
    fn custom_stt_auth_debug_redacts_the_key() {
        let cred = CustomSttAuth {
            base_url: "http://localhost:8000/v1".into(),
            key: "super-secret-key".into(),
        };
        let rendered = format!("{cred:?}");
        assert!(
            !rendered.contains("super-secret-key"),
            "Debug leaked the key: {rendered}"
        );
        assert!(rendered.contains("[REDACTED]"), "{rendered}");
        assert!(rendered.contains("http://localhost:8000/v1"), "{rendered}");
    }

    #[test]
    fn custom_write_validates_the_binding_it_stores() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("auth.json");
        let store = AuthStore::new(&file);
        let mut bad = test_binding();
        bad.id = "short".to_string();
        assert!(store.write_custom_auth(Some(&bad), Some("k")).is_err());
        // Nothing was written.
        assert!(!file.exists());
    }
}
