//! Plugin manifest, host info and enable-state contracts.
//! TS: `src/core/plugins.ts` (`PluginManifest` :30-43, `PluginInfo` :44-57,
//! `parsePluginManifest`/`parsePluginManifestFields` :381-422),
//! `src/server/plugin-host.ts` (`Package` snapshot info :189, blocked info
//! :491, `readState` :117-137), `src/core/community-catalog.ts`
//! (`REPOSITORY_PATTERN`/`SHA256_PATTERN` :10-11).
//! Spec 05 §2.1, spec 01 §2.11 (state shape).

use std::cmp::Ordering;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// TS: `PLUGIN_API_VERSION` (`src/core/plugins.ts:24`).
pub const PLUGIN_API_VERSION: i64 = 1;

/// TS: `PLUGIN_ID_PATTERN` (`src/core/plugins.ts:25`):
/// `^[a-z0-9]+(?:-[a-z0-9]+)*$` — lowercase alnum groups joined by single
/// hyphens.
pub fn is_plugin_id(id: &str) -> bool {
    !id.is_empty()
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
        && id
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// TS: `REPOSITORY_PATTERN` (`src/core/community-catalog.ts:10`):
/// `^[A-Za-z0-9][A-Za-z0-9-]{0,38}/[A-Za-z0-9_][A-Za-z0-9_.-]{0,99}$`.
pub fn is_repository_path(repository: &str) -> bool {
    let Some((owner, repo)) = repository.split_once('/') else {
        return false;
    };
    if repo.contains('/') {
        return false;
    }
    let owner_ok = (1..=39).contains(&owner.len())
        && owner
            .bytes()
            .enumerate()
            .all(|(i, b)| b.is_ascii_alphanumeric() || (i > 0 && b == b'-'));
    let repo_ok = (1..=100).contains(&repo.len())
        && repo.bytes().enumerate().all(|(i, b)| {
            b.is_ascii_alphanumeric() || b == b'_' || (i > 0 && (b == b'.' || b == b'-'))
        });
    // The second segment's hyphen/dot tail is `[A-Za-z0-9_.-]` only after the
    // first char; the check above already admits `_` at position 0 only
    // through the first-char class, so verify position 0 strictly.
    let repo_first_ok = repo
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_');
    owner_ok && repo_ok && repo_first_ok
}

/// TS: `SHA256_PATTERN` (`src/core/community-catalog.ts:11`):
/// `^[a-f0-9]{64}$` (lowercase only).
pub fn is_sha256_hex(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// A manifest `x.y.z` triple (`src/core/plugins.ts:398-401`):
/// `^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)$`, compared numerically
/// component by component. Components are read as JS `Number`s (f64), so
/// over-long digit strings round the same way they do in TS.
/// Returns `None` when the shape is wrong.
pub fn parse_version_triple(version: &str) -> Option<[f64; 3]> {
    let mut parts = version.split('.');
    let mut triple = [0.0f64; 3];
    for slot in &mut triple {
        let part = parts.next()?;
        if part.is_empty()
            || !part.bytes().all(|b| b.is_ascii_digit())
            || (part.len() > 1 && part.starts_with('0'))
        {
            return None;
        }
        *slot = part.parse::<f64>().ok()?;
    }
    if parts.next().is_some() {
        return None;
    }
    Some(triple)
}

/// Lexicographic-numeric version comparison (`src/core/plugins.ts:406-409`;
/// `compareCommunityVersions`, `src/core/community-catalog.ts:106-109`).
/// `None` when either side is not a well-formed `x.y.z` triple.
pub fn compare_plugin_versions(a: &str, b: &str) -> Option<Ordering> {
    let left = parse_version_triple(a)?;
    let right = parse_version_triple(b)?;
    for i in 0..3 {
        match left[i].partial_cmp(&right[i]) {
            Some(Ordering::Equal) | None => {}
            Some(ord) => return Some(ord),
        }
    }
    Some(Ordering::Equal)
}

/// Root-level entry file name (`src/core/plugins.ts:415`):
/// `^[A-Za-z0-9][A-Za-z0-9._-]*$` plus the exact extension.
fn entry_file_ok(value: &str, ext: &str) -> bool {
    let mut bytes = value.bytes();
    let first_ok = bytes.next().is_some_and(|b| b.is_ascii_alphanumeric());
    first_ok
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'.' || b == b'_' || b == b'-')
        && value.ends_with(ext)
}

/// A validated plugin manifest. TS: `PluginManifest`
/// (`src/core/plugins.ts:30-43`); parse through
/// [`parse_plugin_manifest`], which drops unknown fields exactly like the
/// TS parser (`:419-421` returns only the known keys). The flattened
/// `extra` map exists so a hand-built or deserialized manifest can carry
/// forward fields this build does not know; the parser leaves it empty.
///
/// TS: `PluginManifest` (`src/core/plugins.ts:30-43`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct PluginManifest {
    pub api_version: i64,
    pub id: String,
    pub name: String,
    pub version: String,
    pub min_app_version: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub main: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub backend: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub styles: Option<String>,
    /// Fields this build does not know yet; preserved verbatim when a
    /// manifest is constructed or deserialized directly. The TS parser
    /// drops them (`src/core/plugins.ts:419-421`), so
    /// [`parse_plugin_manifest`] never fills this map.
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn version_or_err(s: &Value) -> Result<[f64; 3], String> {
    let text = s.as_str().unwrap_or("");
    parse_version_triple(text)
        .ok_or_else(|| "Versions must have three numeric components (x.y.z)".to_string())
}

/// TS: `parsePluginManifest` (`src/core/plugins.ts:381-383`): structural
/// validation plus the `minAppVersion <= appVersion` compatibility check.
/// Error strings are the TS throw messages verbatim. Unknown fields are
/// dropped, matching the TS return shape (`:419-421`).
pub fn parse_plugin_manifest(
    value: &Value,
    folder: &str,
    app_version: &str,
) -> Result<PluginManifest, String> {
    parse_plugin_manifest_fields(value, folder, Some(app_version))
}

/// TS: `parsePluginManifestStructure` (`src/core/plugins.ts:386-388`):
/// structural validation for catalog discovery, independent of app
/// compatibility.
pub fn parse_plugin_manifest_structure(
    value: &Value,
    folder: &str,
) -> Result<PluginManifest, String> {
    parse_plugin_manifest_fields(value, folder, None)
}

fn parse_plugin_manifest_fields(
    value: &Value,
    folder: &str,
    app_version: Option<&str>,
) -> Result<PluginManifest, String> {
    // Parity: learnharness/src/core/plugins.ts:391-422.
    let Some(m) = value.as_object() else {
        return Err("manifest.json must be an object".to_string());
    };
    if !is_plugin_id(folder) || m.get("id").and_then(Value::as_str) != Some(folder) {
        return Err("Plugin id must match its lowercase-hyphen folder name".to_string());
    }
    if m.get("apiVersion").and_then(Value::as_f64) != Some(PLUGIN_API_VERSION as f64) {
        return Err("Unsupported plugin apiVersion (expected 1)".to_string());
    }
    for key in ["name", "version", "minAppVersion"] {
        let present = m.get(key).and_then(Value::as_str);
        if present.is_none_or(|s| s.trim().is_empty()) {
            return Err(format!("Manifest {key} is required"));
        }
    }
    version_or_err(m.get("version").unwrap_or(&Value::Null))?;
    let required = version_or_err(m.get("minAppVersion").unwrap_or(&Value::Null))?;
    if let Some(app) = app_version {
        let actual = parse_version_triple(app)
            .ok_or_else(|| "Versions must have three numeric components (x.y.z)".to_string())?;
        for i in 0..3 {
            if actual[i] > required[i] {
                break;
            }
            if actual[i] < required[i] {
                return Err(format!(
                    "Requires LearnHarness {} or newer",
                    m.get("minAppVersion")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                ));
            }
        }
    }
    for key in ["description", "author"] {
        if let Some(v) = m.get(key) {
            if !v.is_string() {
                return Err(format!("Manifest {key} must be a string"));
            }
        }
    }
    for (key, ext) in [("main", ".js"), ("backend", ".cjs"), ("styles", ".css")] {
        if let Some(v) = m.get(key) {
            let ok = v.as_str().is_some_and(|s| entry_file_ok(s, ext));
            if !ok {
                return Err(format!("Manifest {key} must name a root {ext} file"));
            }
        }
    }
    let entry = |key: &str| m.get(key).and_then(Value::as_str);
    if entry("main").is_none() && entry("backend").is_none() {
        return Err("A plugin needs a main or backend entry".to_string());
    }
    if entry("styles").is_some() && entry("main").is_none() {
        return Err("styles requires a frontend main entry".to_string());
    }
    let opt = |key: &str| entry(key).map(str::to_string);
    Ok(PluginManifest {
        api_version: PLUGIN_API_VERSION,
        id: folder.to_string(),
        name: entry("name").unwrap_or_default().to_string(),
        version: entry("version").unwrap_or_default().to_string(),
        min_app_version: entry("minAppVersion").unwrap_or_default().to_string(),
        description: opt("description"),
        author: opt("author"),
        main: opt("main"),
        backend: opt("backend"),
        styles: opt("styles"),
        extra: Map::new(),
    })
}

/// Host-owned package provenance. TS: `origin: "core" | "community"`
/// (`src/core/plugins.ts:46-47`), never read from a manifest.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginOrigin {
    Core,
    #[default]
    Community,
}

impl PluginOrigin {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginOrigin::Core => "core",
            PluginOrigin::Community => "community",
        }
    }
}

/// TS: `status: "disabled" | "active" | "error"` (`src/core/plugins.ts:53`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PluginStatus {
    #[default]
    Disabled,
    Active,
    Error,
}

impl PluginStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            PluginStatus::Disabled => "disabled",
            PluginStatus::Active => "active",
            PluginStatus::Error => "error",
        }
    }
}

/// What the host reports about one package. TS: `PluginInfo`
/// (`src/core/plugins.ts:44-57`); construction in
/// `src/server/plugin-host.ts:189` (discovered) and `:491` (blocked).
/// `name`/`description`/`author`/`version` live on the manifest in TS;
/// the accessors below delegate there.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginInfo {
    pub id: String,
    pub origin: PluginOrigin,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub manifest: Option<PluginManifest>,
    /// Verified catalog source for the installed build, not a manifest
    /// claim (`src/core/plugins.ts:49-50`).
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub repository: Option<String>,
    /// TS `restartRequired` (`src/core/plugins.ts:51`): present only once
    /// the host has determined a restart is needed.
    #[serde(
        rename = "restartRequired",
        skip_serializing_if = "Option::is_none",
        default
    )]
    pub restart_required: Option<bool>,
    pub enabled: bool,
    pub status: PluginStatus,
    #[serde(skip_serializing_if = "Option::is_none", default)]
    pub error: Option<String>,
    /// Identifies the loaded build (`src/core/plugins.ts:55-56`); empty
    /// for a package that never parsed.
    pub revision: String,
}

impl PluginInfo {
    /// A freshly discovered package: disabled, no error. TS:
    /// `plugin-host.ts:189`.
    pub fn discovered(
        id: String,
        origin: PluginOrigin,
        manifest: PluginManifest,
        revision: String,
    ) -> Self {
        Self {
            id,
            origin,
            manifest: Some(manifest),
            repository: None,
            restart_required: None,
            enabled: false,
            status: PluginStatus::Disabled,
            error: None,
            revision,
        }
    }

    /// A package that failed to load at all. TS: `plugin-host.ts:491`.
    pub fn blocked(id: String, origin: PluginOrigin, error: String) -> Self {
        Self {
            id,
            origin,
            manifest: None,
            repository: None,
            restart_required: None,
            enabled: false,
            status: PluginStatus::Error,
            error: Some(error),
            revision: String::new(),
        }
    }

    pub fn restart_required(&self) -> bool {
        self.restart_required.unwrap_or(false)
    }

    pub fn name(&self) -> Option<&str> {
        self.manifest.as_ref().map(|m| m.name.as_str())
    }

    pub fn description(&self) -> Option<&str> {
        self.manifest
            .as_ref()
            .and_then(|m| m.description.as_deref())
    }

    pub fn author(&self) -> Option<&str> {
        self.manifest.as_ref().and_then(|m| m.author.as_deref())
    }

    pub fn version(&self) -> Option<&str> {
        self.manifest.as_ref().map(|m| m.version.as_str())
    }
}

/// One verified catalog install. TS: `CatalogInstall`
/// (`src/server/plugin-host.ts:102`): `{repository, revision, tree}`.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CatalogInstall {
    pub repository: String,
    pub revision: String,
    pub tree: String,
    /// Unknown install fields; the TS state reader drops them
    /// (`plugin-host.ts:133` builds a fresh triple).
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

/// Persisted enable state (`<data>/plugins-state.json`). TS: `State`
/// (`src/server/plugin-host.ts:103`) as validated by `readState`
/// (`:117-137`). `enabled` and `catalog` keep their file/insertion order
/// (`serde_json::Map` with `preserve_order`, JS assignment semantics):
/// assigning an existing id keeps its position, a new id appends.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct PluginsState {
    pub version: i64,
    pub enabled: Map<String, Value>,
    #[serde(rename = "communityEnabled")]
    pub community_enabled: bool,
    pub catalog: Map<String, Value>,
}

impl Default for PluginsState {
    /// TS: the absent-file default (`plugin-host.ts:118`):
    /// `{version: 1, enabled: {}, communityEnabled: false, catalog: {}}`.
    fn default() -> Self {
        Self {
            version: PLUGIN_API_VERSION,
            enabled: Map::new(),
            community_enabled: false,
            catalog: Map::new(),
        }
    }
}

impl PluginsState {
    /// TS `readState` validation (`src/server/plugin-host.ts:120-136`),
    /// minus the file-safety checks the store owns. Unknown top-level and
    /// catalog-install fields are dropped; a missing `communityEnabled`
    /// reads as false and a missing `catalog` as `{}`. Error strings are
    /// the TS throw messages verbatim.
    pub fn parse(value: &Value) -> Result<Self, String> {
        let Some(m) = value.as_object() else {
            return Err("Invalid or unsupported plugins-state.json".to_string());
        };
        if m.get("version").and_then(Value::as_f64) != Some(1.0)
            || !matches!(m.get("enabled"), Some(Value::Object(_)))
        {
            return Err("Invalid or unsupported plugins-state.json".to_string());
        }
        let mut enabled = Map::new();
        if let Some(Value::Object(entries)) = m.get("enabled") {
            for (id, flag) in entries {
                if !is_plugin_id(id) || !flag.is_boolean() {
                    return Err("Invalid plugins-state.json enabled entry".to_string());
                }
                enabled.insert(id.clone(), flag.clone());
            }
        }
        if let Some(v) = m.get("communityEnabled") {
            if !v.is_boolean() {
                return Err("Invalid community plugin mode".to_string());
            }
        }
        let mut catalog = Map::new();
        if let Some(c) = m.get("catalog") {
            let Some(entries) = c.as_object() else {
                return Err("Invalid catalog plugin state".to_string());
            };
            for (id, install) in entries {
                let valid = is_plugin_id(id)
                    && install.is_object()
                    && install
                        .get("repository")
                        .and_then(Value::as_str)
                        .is_some_and(is_repository_path)
                    && install
                        .get("revision")
                        .and_then(Value::as_str)
                        .is_some_and(is_sha256_hex)
                    && install
                        .get("tree")
                        .and_then(Value::as_str)
                        .is_some_and(is_sha256_hex);
                if !valid {
                    return Err("Invalid catalog plugin state entry".to_string());
                }
                let mut entry = Map::new();
                for key in ["repository", "revision", "tree"] {
                    entry.insert(
                        key.to_string(),
                        install.get(key).cloned().unwrap_or(Value::Null),
                    );
                }
                catalog.insert(id.clone(), Value::Object(entry));
            }
        }
        Ok(Self {
            version: PLUGIN_API_VERSION,
            enabled,
            community_enabled: m.get("communityEnabled") == Some(&Value::Bool(true)),
            catalog,
        })
    }

    /// The persisted object in TS field order (`plugin-host.ts:136`):
    /// `version, enabled, communityEnabled, catalog`.
    pub fn to_value(&self) -> Value {
        let mut map = Map::new();
        map.insert("version".into(), Value::from(self.version));
        map.insert("enabled".into(), Value::Object(self.enabled.clone()));
        map.insert(
            "communityEnabled".into(),
            Value::Bool(self.community_enabled),
        );
        map.insert("catalog".into(), Value::Object(self.catalog.clone()));
        Value::Object(map)
    }

    /// New plugins start disabled (`spec/05 §2.1`): only an explicit
    /// `true` enables. TS reads `state.enabled[id] === true`
    /// (`plugin-host.ts:510`).
    pub fn is_enabled(&self, id: &str) -> bool {
        self.enabled.get(id) == Some(&Value::Bool(true))
    }

    /// Record an explicit choice. Existing ids keep their position; new
    /// ids append (JS property assignment, `plugin-host.ts:842`).
    pub fn set_enabled(&mut self, id: &str, enabled: bool) {
        self.enabled.insert(id.to_string(), Value::Bool(enabled));
    }

    pub fn catalog_install(&self, id: &str) -> Option<CatalogInstall> {
        self.catalog
            .get(id)
            .and_then(|v| serde_json::from_value(v.clone()).ok())
    }

    pub fn set_catalog_install(&mut self, id: &str, install: &CatalogInstall) {
        if let Ok(value) = serde_json::to_value(install) {
            self.catalog.insert(id.to_string(), value);
        }
    }
}
