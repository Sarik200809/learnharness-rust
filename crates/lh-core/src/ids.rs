//! Record ids. TS: `src/store/chats.ts:40`, `src/core/native-messages.ts:203`
//! — `<prefix>_<Date.now() base36>_<first 8 chars of a random UUID>`.

use rand::Rng;

/// `chat_mv27rrra_feff23b6`-style id.
pub fn new_id(prefix: &str) -> String {
    let ms = chrono::Utc::now().timestamp_millis().max(0) as u64;
    let mut rng = rand::rng();
    let hex: String = (0..8)
        .map(|_| format!("{:x}", rng.random_range(0..16u8)))
        .collect();
    format!("{prefix}_{}_{hex}", to_base36(ms))
}

pub fn to_base36(mut n: u64) -> String {
    const DIGITS: &[u8] = b"0123456789abcdefghijklmnopqrstuvwxyz";
    if n == 0 {
        return "0".into();
    }
    let mut out = Vec::new();
    while n > 0 {
        out.push(DIGITS[(n % 36) as usize]);
        n /= 36;
    }
    out.reverse();
    String::from_utf8(out).unwrap_or_default()
}

/// Random UUIDv4 (`crypto.randomUUID()` shape).
/// TS: chat-handler turn-usage ids, `src/store/chats.ts` record ids.
pub fn uuid_v4() -> String {
    let mut b: [u8; 16] = rand::random();
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let hex: String = b.iter().map(|b| format!("{b:02x}")).collect();
    format!(
        "{}-{}-{}-{}-{}",
        &hex[..8],
        &hex[8..12],
        &hex[12..16],
        &hex[16..20],
        &hex[20..]
    )
}

/// Milliseconds since the epoch (Pi message `timestamp`).
pub fn now_ms() -> i64 {
    chrono::Utc::now().timestamp_millis()
}

/// `new Date().toISOString()` format: `2026-10-10T09:50:47.878Z`.
pub fn now_iso() -> String {
    chrono::Utc::now()
        .format("%Y-%m-%dT%H:%M:%S%.3fZ")
        .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn id_shape() {
        let id = new_id("chat");
        let re = regex::Regex::new(r"^chat_[0-9a-z]+_[0-9a-f]{8}$").unwrap();
        assert!(re.is_match(&id), "{id}");
    }
    #[test]
    fn base36() {
        assert_eq!(to_base36(35), "z");
        assert_eq!(to_base36(36), "10");
        // 1791625848004 ms is the golden fixture's first message time
        assert_eq!(to_base36(1_791_625_848_004).len(), 8);
    }
    #[test]
    fn uuid_shape() {
        let re = regex::Regex::new(
            r"^[0-9a-f]{8}-[0-9a-f]{4}-4[0-9a-f]{3}-[89ab][0-9a-f]{3}-[0-9a-f]{12}$",
        )
        .unwrap();
        assert!(re.is_match(&uuid_v4()));
    }
    #[test]
    fn iso_shape() {
        let re = regex::Regex::new(r"^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d\.\d{3}Z$").unwrap();
        assert!(re.is_match(&now_iso()));
    }
}
