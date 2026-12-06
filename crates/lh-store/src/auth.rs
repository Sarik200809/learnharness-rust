//! The flat `{ENV_VAR: key}` file. TS: `src/store/auth.ts`, with the env
//! precedence of `src/server/keys.ts`.

use std::collections::BTreeMap;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use serde_json::{Map, Value};

use crate::atomic::{create_parent, is_truly_absent, write_text_atomic};
use crate::auth_keys::{
    AUTH_KEY_IDS, CUSTOM_AUTH_BINDING, CUSTOM_PROVIDER_ENV_VAR, PROVIDER_ENV_VARS,
};
use crate::error::StoreError;
use crate::json::{parse_ts_json, to_ts_json};

/// TS runs every read-modify-write on one thread; this does the same job.
static WRITE_LOCK: Mutex<()> = Mutex::new(());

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
        if env_var == CUSTOM_AUTH_BINDING || env_var == CUSTOM_PROVIDER_ENV_VAR {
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
            if name != CUSTOM_AUTH_BINDING && present && !out.iter().any(|n| n == name) {
                out.push(name.to_string());
            }
        }
        out
    }
}
