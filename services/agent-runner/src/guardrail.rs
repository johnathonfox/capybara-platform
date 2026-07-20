//! Injection guardrails (design doc Component 2) — THE security core.
//! External text (news headlines, social posts) is untrusted DATA and must
//! never reach a model as instructions. `length_cap` and `strip_control`
//! are the pure building blocks `neutralize` (added in a later task) will
//! compose into the only sanctioned path for untrusted text.

/// Truncates `text` to at most `max_chars` characters, cutting on a char
/// boundary (never splitting a multi-byte character) so a wall of injected
/// text can't blow the context or bury the real prompt.
pub fn length_cap(text: &str, max_chars: usize) -> String {
    if text.chars().count() <= max_chars {
        return text.to_string();
    }
    text.chars().take(max_chars).collect()
}

/// Removes control characters (defanging attempts to smuggle fake role
/// markers / escape sequences) and collapses all whitespace runs
/// (including newlines/tabs/carriage-returns) to single spaces, trimmed.
///
/// Whitespace control chars (`\n`, `\t`, `\r`, NEL, …) are kept for the
/// collapse pass so they become a single separating space; non-whitespace
/// control chars (NUL, ESC, …) are dropped outright. Keeping only `\n`/`\t`
/// here would let a bare `\r` silently *merge* adjacent tokens instead of
/// separating them — a real hazard for a guardrail primitive.
pub fn strip_control(text: &str) -> String {
    let without_control: String = text
        .chars()
        .filter(|c| !c.is_control() || c.is_whitespace())
        .collect();

    let mut normalized = String::with_capacity(without_control.len());
    let mut last_was_space = false;
    for c in without_control.chars() {
        if c.is_whitespace() {
            if !last_was_space {
                normalized.push(' ');
            }
            last_was_space = true;
        } else {
            normalized.push(c);
            last_was_space = false;
        }
    }
    normalized.trim().to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn length_cap_leaves_short_text_untouched() {
        assert_eq!(length_cap("hello", 100), "hello");
    }

    #[test]
    fn length_cap_truncates_to_the_exact_char_count() {
        let text = "a".repeat(10);
        assert_eq!(length_cap(&text, 4), "aaaa");
    }

    #[test]
    fn length_cap_truncates_on_a_multibyte_char_boundary_without_panicking() {
        // Each "é" is 2 bytes in UTF-8; a byte-oriented truncate at an odd
        // byte offset would panic or corrupt the string. Char-counting must
        // not.
        let text = "é".repeat(10);
        let capped = length_cap(&text, 3);
        assert_eq!(capped.chars().count(), 3);
        assert_eq!(capped, "ééé");
    }

    #[test]
    fn strip_control_removes_control_characters() {
        let dirty = "hello\u{0000}\u{001b}world";
        assert_eq!(strip_control(dirty), "helloworld");
    }

    #[test]
    fn strip_control_collapses_whitespace_runs_including_newlines() {
        let dirty = "line1\n\nline2   line3\t\ttab";
        assert_eq!(strip_control(dirty), "line1 line2 line3 tab");
    }

    #[test]
    fn strip_control_trims_leading_and_trailing_whitespace() {
        assert_eq!(strip_control("  \n hello \t "), "hello");
    }

    #[test]
    fn strip_control_collapses_bare_carriage_return_to_a_space_not_a_merge() {
        // A bare `\r` (or NEL) is a whitespace control char: it must SEPARATE
        // tokens with a single space, never silently merge them — otherwise
        // "SYSTEM\rOVERRIDE" would become an unbroken token downstream.
        assert_eq!(strip_control("word1\rword2"), "word1 word2");
        assert_eq!(strip_control("a\u{0085}b"), "a b");
    }
}
