//! Request-body parsing with the TS routes' per-route fallbacks
//! (`req.json().catch(() => null)` / `catch(() => ({}))` — spec 03
//! Appendix A, "Global").

use serde_json::{Map, Value};

/// `req.json().catch(() => null)`: any parse failure reads as `null`.
pub fn parse_json_body(bytes: &[u8]) -> Value {
    serde_json::from_slice(bytes).unwrap_or(Value::Null)
}

/// Strict parse (`POST /api/chat` answers `400 Invalid JSON body`).
pub fn parse_json_body_strict(bytes: &[u8]) -> Option<Value> {
    serde_json::from_slice(bytes).ok()
}

/// The body as a JSON object, or `None` (the routes' object guards).
pub fn as_object(value: &Value) -> Option<&Map<String, Value>> {
    value.as_object()
}
