//! Pure presentation formatters matching `learnharness/components/usage-format.ts`,
//! `confidence-rail.tsx`, and `question-dock.tsx`.

/// Six confidence stops (TS `CONFIDENCE_STOPS`).
pub const CONFIDENCE_STOPS: [u8; 6] = [0, 30, 50, 70, 90, 100];

/// Six confidence colors from red → emerald (TS `CONFIDENCE_COLORS`).
pub const CONFIDENCE_COLORS: [u32; 6] = [
    0xef4444, // 0
    0xf97316, // 30
    0xeab308, // 50
    0x84cc16, // 70
    0x22c55e, // 90
    0x10b981, // 100
];

/// Default confidence stop index (50%).
pub const DEFAULT_CONFIDENCE_INDEX: usize = 2;

/// Map a confidence value (0–100) to the nearest stop index.
pub fn nearest_confidence_index(value: u8) -> usize {
    let mut best = 0;
    let mut best_dist = value.abs_diff(CONFIDENCE_STOPS[0]);
    for (i, &stop) in CONFIDENCE_STOPS.iter().enumerate().skip(1) {
        let d = value.abs_diff(stop);
        if d < best_dist {
            best = i;
            best_dist = d;
        }
    }
    best
}

/// Strip vendor prefix (`deepseek/deepseek-v4.1-flash` → `deepseek-v4.1-flash`).
/// Mirrors `learnharness/components/usage-format.ts:prettyModel`.
pub fn pretty_model(id: &str) -> String {
    match id.rfind('/') {
        Some(idx) => id[idx + 1..].to_string(),
        None => id.to_string(),
    }
}

/// Format token count (`36851` → `"36.9k"`, `38000` → `"38k"`, `1234567` → `"1.2M"`).
/// Mirrors `learnharness/components/usage-format.ts:formatTokens`.
pub fn format_tokens(n: u64) -> String {
    if n >= 1_000_000 {
        let v = (n as f64 / 1e6 * 10.0).round() / 10.0;
        if (v - v.trunc()).abs() < 1e-6 {
            format!("{}M", v as u64)
        } else {
            format!("{v:.1}M")
        }
    } else if n >= 1_000 {
        let v = (n as f64 / 1e3 * 10.0).round() / 10.0;
        if (v - v.trunc()).abs() < 1e-6 {
            format!("{}k", v as u64)
        } else {
            format!("{v:.1}k")
        }
    } else {
        n.to_string()
    }
}

/// Format USD cost (`>= $1` → 2 decimals, smaller → 4 decimals).
/// Mirrors `learnharness/components/usage-format.ts:formatUsd`.
pub fn format_usd(c: f64) -> String {
    if c >= 1.0 {
        format!("${c:.2}")
    } else {
        format!("${c:.4}")
    }
}

/// Exact uppercase eyebrow label for a question card (`question-dock.tsx:questionCardLabel`).
pub fn question_card_label(tool: &str, question_type: Option<&str>) -> &'static str {
    match tool {
        "probe" => "PROBE",
        "recall" => "RECALL",
        "quiz" => {
            if question_type == Some("predict") {
                "PREDICTION"
            } else {
                "CHECK"
            }
        }
        "explain" => "EXPLAIN",
        "ask_user_question" => "QUESTION",
        _ => "QUESTION",
    }
}

/// Option display letter (`1` → `"A"`, `2` → `"B"`, …).
pub fn option_letter(pos_zero_based: usize) -> String {
    let ch = (b'A' + (pos_zero_based as u8).min(25)) as char;
    ch.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn formatters_match_ts() {
        // parity: learnharness/components/usage-format.ts
        assert_eq!(pretty_model("deepseek/deepseek-v4.1-flash"), "deepseek-v4.1-flash");
        assert_eq!(pretty_model("claude-sonnet-4"), "claude-sonnet-4");
        assert_eq!(format_tokens(36851), "36.9k");
        assert_eq!(format_tokens(38000), "38k");
        assert_eq!(format_tokens(11468), "11.5k");
        assert_eq!(format_tokens(1_200_000), "1.2M");
        assert_eq!(format_usd(0.0209), "$0.0209");
        assert_eq!(format_usd(1.5), "$1.50");
        assert_eq!(question_card_label("probe", None), "PROBE");
        assert_eq!(question_card_label("quiz", Some("predict")), "PREDICTION");
        assert_eq!(question_card_label("quiz", Some("check")), "CHECK");
        assert_eq!(question_card_label("recall", None), "RECALL");
        assert_eq!(question_card_label("explain", None), "EXPLAIN");
        assert_eq!(question_card_label("ask_user_question", None), "QUESTION");
    }
}
