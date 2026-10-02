//! Untrusted vendor text. News headlines and summaries are written by third
//! parties and may carry anything, including text aimed at a model. Here they
//! are only made safe to store and bounded in size; paraphrasing before a model
//! reads them belongs to agent-runner (CLAUDE.md legacy lessons).

/// Caps for news text, in characters. Values come from idea-scout's config,
/// never constants in this crate.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TextLimits {
    pub headline_chars: usize,
    pub summary_chars: usize,
}

/// Collapse every run of whitespace or control characters (newlines, tabs,
/// zero-width and bidi controls included) to one space, trim, and keep at
/// most `max_chars` characters. Truncation is on a char boundary.
pub fn clean(raw: &str, max_chars: usize) -> String {
    let mut out = String::with_capacity(raw.len().min(max_chars * 4));
    let mut pending_space = false;
    let mut kept = 0usize;
    for ch in raw.chars() {
        if is_separator(ch) {
            pending_space = kept > 0;
            continue;
        }
        if pending_space {
            if kept + 1 >= max_chars {
                break;
            }
            out.push(' ');
            kept += 1;
            pending_space = false;
        }
        if kept >= max_chars {
            break;
        }
        out.push(ch);
        kept += 1;
    }
    out
}

/// `None` for text that is absent or empty once cleaned.
pub fn clean_opt(raw: Option<&str>, max_chars: usize) -> Option<String> {
    raw.map(|r| clean(r, max_chars)).filter(|s| !s.is_empty())
}

fn is_separator(ch: char) -> bool {
    ch.is_whitespace()
        || ch.is_control()
        || matches!(
            ch,
            // zero-width space/joiners, word joiner, BOM
            '\u{200B}'..='\u{200D}' | '\u{2060}' | '\u{FEFF}'
            // bidi embedding, override and isolate controls
            | '\u{202A}'..='\u{202E}' | '\u{2066}'..='\u{2069}'
        )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn collapses_whitespace_and_controls() {
        assert_eq!(clean("  a\n\n\tb\u{0007}c  ", 100), "a b c");
    }

    #[test]
    fn strips_invisible_and_bidi_characters() {
        assert_eq!(
            clean("pay\u{200B}load \u{202E}evil\u{202C}", 100),
            "pay load evil"
        );
    }

    #[test]
    fn truncates_on_char_boundaries() {
        assert_eq!(clean("héllo wörld", 7), "héllo w");
        assert_eq!(clean("日本語のテキスト", 3), "日本語");
    }

    #[test]
    fn never_ends_with_a_space() {
        assert_eq!(clean("abc def", 4), "abc");
        assert_eq!(clean("abc def", 5), "abc d");
    }

    #[test]
    fn empty_after_cleaning_is_none() {
        assert_eq!(clean_opt(Some(" \n "), 10), None);
        assert_eq!(clean_opt(None, 10), None);
        assert_eq!(clean_opt(Some("x"), 10).as_deref(), Some("x"));
    }

    #[test]
    fn length_bound_holds_for_any_input() {
        for s in ["", "a", "a b c d e f", &"x ".repeat(500), &"é".repeat(500)] {
            for n in [0, 1, 2, 5, 50] {
                assert!(clean(s, n).chars().count() <= n, "{s:?} {n}");
            }
        }
    }
}
