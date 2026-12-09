//! The custom endpoint's credential binding: pure validity/matching rules.
//! TS: `src/core/custom-provider-auth.ts` (binding record, `parseCustomAuthBinding`,
//! `customBindingMatches`) and `normalizeBaseUrl` in `src/core/settings.ts:295-307`
//! (the single canonical base-URL form, mirrored here because the binding's
//! validity law is "normalized-equal-itself").
//!
//! The binding record lives in the auth file under [`CUSTOM_AUTH_BINDING`] as a
//! JSON string; it binds one credential to one endpoint URL + auth mode. It is
//! written by the custom endpoint editor (TS `custom-provider-http.ts` POST
//! commit) and read by the sync that installs the `custom` provider.

use serde::{Deserialize, Serialize};

use crate::settings::CustomProviderSettings;

/// TS: `CUSTOM_AUTH_BINDING` (`src/core/custom-provider-auth.ts:4`).
pub const CUSTOM_AUTH_BINDING: &str = "__learnharness_custom_provider_binding";

/// The custom provider id. TS: `CUSTOM_PROVIDER.id` (`src/core/auth-keys.ts:154-158`).
pub const CUSTOM_PROVIDER_ID: &str = "custom";

/// The custom endpoint's reserved env var. TS: `CUSTOM_PROVIDER.envVar`.
pub const CUSTOM_PROVIDER_ENV_VAR: &str = "CUSTOM_OPENAI_API_KEY";

/// The custom provider's display label. TS: `CUSTOM_PROVIDER.label`.
pub const CUSTOM_PROVIDER_LABEL: &str = "Custom endpoint";

/// TS: `CustomAuthBinding.authMode` values (`custom-provider-auth.ts:9`).
pub const AUTH_MODE_API_KEY: &str = "apiKey";
/// TS: `CustomAuthBinding.authMode` values.
pub const AUTH_MODE_KEYLESS: &str = "keyless";
/// TS: `CustomAuthBinding.authMode` values.
pub const AUTH_MODE_DISABLED: &str = "disabled";

// ─── normalizeBaseUrl ───────────────────────────────────────────────────────

/// ECMAScript `String.prototype.trim` whitespace (WhiteSpace + line
/// terminators), as TS's `.trim()` calls see it.
fn is_js_trim_char(c: char) -> bool {
    matches!(c, '\t'..='\r' | ' ' | '\u{00a0}' | '\u{1680}' | '\u{2000}'..='\u{200a}' | '\u{2028}' | '\u{2029}' | '\u{202f}' | '\u{205f}' | '\u{3000}' | '\u{feff}')
}

pub fn js_trim(s: &str) -> &str {
    s.trim_matches(is_js_trim_char)
}

/// Canonical base-URL form (TS `normalizeBaseUrl`, `src/core/settings.ts:295-307`):
/// JS-trim, parse with the WHATWG URL parser (the `url` crate — the same parser
/// lh-store's sanitizer uses), require http(s), reject any non-empty
/// username/password or query/fragment (and any literal `?`/`#` in the trimmed
/// input, as TS does), then strip trailing slashes from the serialized URL.
/// `""` for anything invalid ("not configured").
pub fn normalize_base_url(raw: &str) -> String {
    let value = js_trim(raw);
    if value.is_empty() {
        return String::new();
    }
    let Ok(url) = url::Url::parse(value) else {
        return String::new();
    };
    if url.scheme() != "http" && url.scheme() != "https" {
        return String::new();
    }
    // TS: `url.username || url.password || url.search || url.hash ||
    // value.includes("?") || value.includes("#")` — an empty query or
    // fragment still rejects via the literal `?`/`#` check (and via
    // `query()`/`fragment()` returning `Some("")`).
    let password_nonempty = url.password().is_some_and(|p| !p.is_empty());
    if !url.username().is_empty()
        || password_nonempty
        || url.query().is_some()
        || url.fragment().is_some()
        || value.contains('?')
        || value.contains('#')
    {
        return String::new();
    }
    url.as_str().trim_end_matches('/').to_string()
}

/// Lowercase-hex 32-char id (TS `/^[a-f0-9]{32}$/`): the binding nonce shape in
/// `parseCustomAuthBinding` and the settings sanitizer's `credentialBindingId`.
pub fn is_binding_id(id: &str) -> bool {
    id.len() == 32
        && id
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

// ─── the binding record ─────────────────────────────────────────────────────

/// The endpoint-bound credential authorization record. TS: `CustomAuthBinding`
/// (`src/core/custom-provider-auth.ts:5-12`). Serializes (compact, field order
/// `version,id,baseUrl,authMode,fileKeyBaseUrl`) to the string stored in the
/// auth record — the TS `JSON.stringify(binding)` shape.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CustomAuthBinding {
    pub version: u32,
    pub id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_url: Option<String>,
    pub auth_mode: String,
    /// A shadowed file key keeps its own destination when an env key moves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_key_base_url: Option<String>,
}

/// Parse + validate a stored binding string. TS: `parseCustomAuthBinding`
/// (`custom-provider-auth.ts:13-23`) — exact validity law:
/// version 1, id 32 lowercase hex, authMode in the enum, baseUrl required
/// unless disabled, and baseUrl/fileKeyBaseUrl each normalized-equal-themselves
/// (non-empty strings). Unknown fields are ignored (TS returns picked fields).
/// `None` for anything else, including unparseable JSON.
pub fn parse_custom_auth_binding(raw: &str) -> Option<CustomAuthBinding> {
    let value: serde_json::Value = serde_json::from_str(raw).ok()?;
    let b = value.as_object()?;
    // version: TS `b.version !== 1` — JS equality, so 1.0 counts; 1.5/"1" do not.
    let version_ok = b
        .get("version")
        .and_then(serde_json::Value::as_f64)
        .is_some_and(|n| n == 1.0);
    if !version_ok {
        return None;
    }
    let id = b.get("id").and_then(serde_json::Value::as_str)?;
    if !is_binding_id(id) {
        return None;
    }
    let auth_mode = b.get("authMode").and_then(serde_json::Value::as_str)?;
    if !matches!(auth_mode, AUTH_MODE_API_KEY | AUTH_MODE_KEYLESS | AUTH_MODE_DISABLED) {
        return None;
    }
    // TS: `b.authMode !== "disabled" && b.baseUrl === undefined` → invalid.
    if auth_mode != AUTH_MODE_DISABLED && b.get("baseUrl").is_none() {
        return None;
    }
    let normalized_or_invalid = |key: &str| -> Option<Option<String>> {
        match b.get(key) {
            None => Some(None),
            Some(serde_json::Value::String(s)) if !s.is_empty() && normalize_base_url(s) == *s => {
                Some(Some(s.clone()))
            }
            Some(_) => None,
        }
    };
    let base_url = normalized_or_invalid("baseUrl")?;
    let file_key_base_url = normalized_or_invalid("fileKeyBaseUrl")?;
    Some(CustomAuthBinding {
        version: 1,
        id: id.to_string(),
        base_url,
        auth_mode: auth_mode.to_string(),
        file_key_base_url,
    })
}

/// Does the stored binding authorize this settings section? TS:
/// `customBindingMatches` (`custom-provider-auth.ts:24-26`): the base URL is
/// non-empty, a binding exists and is not disabled, and the nonce, base URL
/// and auth mode all agree exactly.
pub fn custom_binding_matches(
    cp: Option<&CustomProviderSettings>,
    binding: Option<&CustomAuthBinding>,
) -> bool {
    let Some(cp) = cp else { return false };
    if cp.base_url.is_empty() {
        return false;
    }
    let Some(binding) = binding else { return false };
    binding.auth_mode != AUTH_MODE_DISABLED
        && cp.credential_binding_id.as_deref() == Some(binding.id.as_str())
        && binding.base_url.as_deref() == Some(cp.base_url.as_str())
        && cp.auth_mode.as_deref() == Some(binding.auth_mode.as_str())
}

/// THE single source of "is the custom endpoint usable?": a non-empty base
/// URL. Key presence is deliberately excluded (keyless local servers allowed).
/// TS: `customProviderUsable` (`src/core/settings.ts:311-315`).
pub fn custom_provider_usable(cp: Option<&CustomProviderSettings>) -> bool {
    cp.is_some_and(|cp| !cp.base_url.is_empty())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::Settings;
    use serde_json::json;

    const ID: &str = "0123456789abcdef0123456789abcdef";

    fn binding_json(overrides: serde_json::Value) -> String {
        let mut base = json!({
            "version": 1, "id": ID, "baseUrl": "http://127.0.0.1:11434/v1", "authMode": "apiKey"
        });
        base.as_object_mut()
            .unwrap()
            .extend(overrides.as_object().unwrap().clone());
        base.to_string()
    }

    // parity: learnharness/src/core/custom-provider-auth.ts:13-23
    #[test]
    fn parse_accepts_well_formed_bindings() {
        let b = parse_custom_auth_binding(&binding_json(json!({}))).expect("valid");
        assert_eq!(b.version, 1);
        assert_eq!(b.id, ID);
        assert_eq!(b.base_url.as_deref(), Some("http://127.0.0.1:11434/v1"));
        assert_eq!(b.auth_mode, "apiKey");
        assert_eq!(b.file_key_base_url, None);

        let keyless = binding_json(json!({"authMode": "keyless", "fileKeyBaseUrl": "https://api.example.com"}));
        let b = parse_custom_auth_binding(&keyless).expect("keyless valid");
        assert_eq!(b.auth_mode, "keyless");
        assert_eq!(b.file_key_base_url.as_deref(), Some("https://api.example.com"));

        // Disabled needs no baseUrl; unknown fields are ignored (TS pick).
        let disabled = json!({"version": 1, "id": ID, "authMode": "disabled", "extra": 9}).to_string();
        let b = parse_custom_auth_binding(&disabled).expect("disabled valid");
        assert_eq!(b.base_url, None);
    }

    // parity: learnharness/src/core/custom-provider-auth.ts:13-23
    #[test]
    fn parse_rejects_every_invalidity_the_ts_guard_rejects() {
        let cases = [
            "not json".to_string(),
            "[1,2]".to_string(),
            "null".to_string(),
            binding_json(json!({"version": 2})),
            binding_json(json!({"version": "1"})),
            binding_json(json!({"version": 1.5})),
            binding_json(json!({"id": "0123456789ABCDEF0123456789abcdef"})),
            binding_json(json!({"id": "0123456789abcdef0123456789abcde"})), // 31 chars
            binding_json(json!({"id": "0123456789abcdef0123456789abcdef0"})), // 33 chars
            binding_json(json!({"id": "gh23456789abcdef0123456789abcdef"})),
            binding_json(json!({"id": 42})),
            binding_json(json!({"authMode": "oauth"})),
            binding_json(json!({"authMode": ""})),
            // baseUrl missing for a non-disabled mode.
            json!({"version": 1, "id": ID, "authMode": "apiKey"}).to_string(),
            json!({"version": 1, "id": ID, "authMode": "keyless"}).to_string(),
            // baseUrl present but not normalized-equal-itself / not a string / empty.
            binding_json(json!({"baseUrl": "http://127.0.0.1:11434/v1/"})),
            binding_json(json!({"baseUrl": "http://127.0.0.1:11434/v1?x=1"})),
            binding_json(json!({"baseUrl": " http://127.0.0.1:11434/v1"})),
            binding_json(json!({"baseUrl": ""})),
            binding_json(json!({"baseUrl": null})),
            binding_json(json!({"baseUrl": 8080})),
            binding_json(json!({"baseUrl": "ftp://example.com/v1"})),
            binding_json(json!({"baseUrl": "http://user@example.com/v1"})),
            // fileKeyBaseUrl judged by the same law.
            binding_json(json!({"fileKeyBaseUrl": "https://api.example.com/"})),
            binding_json(json!({"fileKeyBaseUrl": ""})),
            binding_json(json!({"fileKeyBaseUrl": null})),
        ];
        for raw in cases {
            assert_eq!(parse_custom_auth_binding(&raw), None, "must reject: {raw}");
        }
    }

    #[test]
    fn parse_serializes_back_in_ts_field_order() {
        let b = parse_custom_auth_binding(&binding_json(json!({
            "fileKeyBaseUrl": "http://127.0.0.1:11434/v1"
        })))
        .unwrap();
        assert_eq!(
            serde_json::to_string(&b).unwrap(),
            format!(
                r#"{{"version":1,"id":"{ID}","baseUrl":"http://127.0.0.1:11434/v1","authMode":"apiKey","fileKeyBaseUrl":"http://127.0.0.1:11434/v1"}}"#
            )
        );
        // And the serialized form re-parses (the write-side round-trip guard).
        let again = parse_custom_auth_binding(&serde_json::to_string(&b).unwrap()).unwrap();
        assert_eq!(again, b);
    }

    fn cp_with(mutate: impl FnOnce(&mut CustomProviderSettings)) -> CustomProviderSettings {
        let mut cp = CustomProviderSettings {
            credential_binding_id: Some(ID.to_string()),
            auth_mode: Some("apiKey".to_string()),
            base_url: "http://127.0.0.1:11434/v1".to_string(),
            models: vec![],
            overrides: Default::default(),
            manual_models: vec![],
        };
        mutate(&mut cp);
        cp
    }

    fn binding() -> CustomAuthBinding {
        CustomAuthBinding {
            version: 1,
            id: ID.to_string(),
            base_url: Some("http://127.0.0.1:11434/v1".to_string()),
            auth_mode: "apiKey".to_string(),
            file_key_base_url: None,
        }
    }

    // parity: learnharness/src/core/custom-provider-auth.ts:24-26
    #[test]
    fn binding_matches_requires_exact_agreement() {
        let b = binding();
        assert!(custom_binding_matches(Some(&cp_with(|_| {})), Some(&b)));
        // Every coordinate drifting breaks the match.
        assert!(!custom_binding_matches(
            Some(&cp_with(|c| c.credential_binding_id = Some("f".repeat(32)))),
            Some(&b)
        ));
        assert!(!custom_binding_matches(
            Some(&cp_with(|c| c.base_url = "http://127.0.0.1:9999/v1".to_string())),
            Some(&b)
        ));
        assert!(!custom_binding_matches(
            Some(&cp_with(|c| c.auth_mode = Some("keyless".to_string()))),
            Some(&b)
        ));
        assert!(!custom_binding_matches(Some(&cp_with(|c| c.base_url.clear())), Some(&b)));
        assert!(!custom_binding_matches(
            Some(&cp_with(|c| c.credential_binding_id = None)),
            Some(&b)
        ));
        assert!(!custom_binding_matches(None, Some(&b)));
        assert!(!custom_binding_matches(Some(&cp_with(|_| {})), None));
        // A disabled binding never matches, nor one with no baseUrl.
        let mut disabled = b.clone();
        disabled.auth_mode = "disabled".to_string();
        disabled.base_url = None;
        assert!(!custom_binding_matches(Some(&cp_with(|_| {})), Some(&disabled)));
    }

    // parity: learnharness/src/core/settings.ts:295-315
    #[test]
    fn normalize_and_usable_mirror_ts() {
        assert_eq!(normalize_base_url(" http://x.test/v1/ "), "http://x.test/v1");
        assert_eq!(normalize_base_url("http://x.test"), "http://x.test");
        assert_eq!(normalize_base_url("https://x.test:443/v1"), "https://x.test/v1");
        assert_eq!(normalize_base_url(""), "");
        assert_eq!(normalize_base_url("x.test/v1"), "");
        assert_eq!(normalize_base_url("ftp://x.test"), "");
        assert_eq!(normalize_base_url("http://x.test/v1?a=1"), "");
        assert_eq!(normalize_base_url("http://u:p@x.test/v1"), "");
        assert!(custom_provider_usable(Some(&cp_with(|_| {}))));
        assert!(!custom_provider_usable(Some(&cp_with(|c| c.base_url.clear()))));
        assert!(!custom_provider_usable(None));
        // The accessor feeds the same predicate (settings section absent → None).
        let s: Settings = serde_json::from_value(json!({"version": 1})).unwrap();
        assert!(!custom_provider_usable(s.custom_provider().as_ref()));
    }
}
