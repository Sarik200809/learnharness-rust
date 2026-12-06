//! Relative times for the session list. TS `timeAgo` (`components/sidebar.tsx:276`).

use chrono::{DateTime, Local, Utc};

/// "just now", "5m ago", "3h ago", "2d ago", then the local date `YYYY-MM-DD`.
pub fn time_ago(iso: &str, now: DateTime<Utc>) -> String {
    let Ok(then) = DateTime::parse_from_rfc3339(iso) else { return String::new() };
    let ms = (now - then.with_timezone(&Utc)).num_milliseconds();
    if ms < 60_000 {
        return "just now".into();
    }
    let min = ms / 60_000;
    if min < 60 {
        return format!("{min}m ago");
    }
    let h = min / 60;
    if h < 24 {
        return format!("{h}h ago");
    }
    let d = h / 24;
    if d < 7 {
        return format!("{d}d ago");
    }
    then.with_timezone(&Local).format("%Y-%m-%d").to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ladder_matches_ts() {
        let now = DateTime::parse_from_rfc3339("2026-12-06T12:00:00.000Z").unwrap().with_timezone(&Utc);
        assert_eq!(time_ago("2026-12-06T11:59:30.000Z", now), "just now");
        assert_eq!(time_ago("2026-12-06T11:55:00.000Z", now), "5m ago");
        assert_eq!(time_ago("2026-12-06T09:00:00.000Z", now), "3h ago");
        assert_eq!(time_ago("2026-12-04T12:00:00.000Z", now), "2d ago");
        assert_eq!(time_ago("2026-11-20T12:00:00.000Z", now).len(), 10);
        assert_eq!(time_ago("garbage", now), "");
    }
}
