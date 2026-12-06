//! Session titles. TS: `titleFromPrompt` in `src/core/contracts/graph.ts`.

/// TS `TITLE_MAX_CHARS`.
pub const TITLE_MAX_CHARS: usize = 72;

/// Collapse whitespace; if longer than 72 characters, cut before the last
/// space within the first 72 (or at 72 for one long word) and append `…`.
/// Note: TS counts UTF-16 units; this counts chars (same for BMP text).
pub fn title_from_prompt(prompt: &str) -> String {
    let one_line = prompt.split_whitespace().collect::<Vec<_>>().join(" ");
    let chars: Vec<char> = one_line.chars().collect();
    if chars.len() <= TITLE_MAX_CHARS {
        return one_line;
    }
    let mut cut = None;
    for i in (1..=TITLE_MAX_CHARS).rev() {
        if chars[i - 1] == ' ' {
            cut = Some(i - 1);
            break;
        }
    }
    let cut = cut.unwrap_or(TITLE_MAX_CHARS);
    format!("{}…", chars[..cut].iter().collect::<String>())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn short_titles_pass_through_collapsed() {
        assert_eq!(title_from_prompt("  hello \n world "), "hello world");
    }
    #[test]
    fn golden_title() {
        let p = "test session, no probing or teaching required. follow my orders: explore my graph, ask a non-graded and a graded question. then spawn a researcher agent.";
        assert_eq!(title_from_prompt(p), "test session, no probing or teaching required. follow my orders:…");
    }
    #[test]
    fn one_long_word_is_split_at_the_cap() {
        let w = "a".repeat(100);
        assert_eq!(title_from_prompt(&w), format!("{}…", "a".repeat(72)));
    }
}
