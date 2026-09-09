//! CoT-leak validator (design doc Router step 4): strips
//! `<start>...<end>` blocks (default `<think>...</think>`, both markers
//! configurable) from a provider's response text before it ever reaches an
//! agent's downstream reasoning. An unterminated start marker drops the
//! remainder of the text rather than letting a partial leak through.
//!
//! That drop is SILENT to the caller in the sense that it returns a shorter
//! string, not an error — and on 2026-08-19 that produced a genuinely
//! confusing diagnosis: a DeepSeek response was truncated to 194 chars and
//! surfaced downstream as "lenient parse failed: EOF while parsing a string
//! at line 1 column 194", which reads like a JSON bug rather than a CoT
//! strip. So `strip_cot` now REPORTS whether it truncated. The security
//! behaviour is unchanged (a partial CoT still never escapes); the router
//! logs and meters the event so the next occurrence is self-explaining.

/// The outcome of a strip: the cleaned text, plus whether an unterminated
/// start marker forced us to drop a tail. `unterminated` is a diagnostic, not
/// a failure — the caller decides what to do with it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stripped {
    pub text: String,
    pub unterminated: bool,
}

impl Stripped {
    fn clean(text: String) -> Self {
        Self {
            text,
            unterminated: false,
        }
    }
}

pub fn strip_cot(text: &str, start: &str, end: &str) -> Stripped {
    if start.is_empty() {
        return Stripped::clean(text.to_string());
    }
    let mut result = String::new();
    let mut remaining = text;
    loop {
        match remaining.find(start) {
            Some(start_idx) => {
                result.push_str(&remaining[..start_idx]);
                let after_start = &remaining[start_idx + start.len()..];
                match after_start.find(end) {
                    Some(end_idx) => {
                        remaining = &after_start[end_idx + end.len()..];
                    }
                    None => {
                        // Unterminated marker: never let a partial leak
                        // through. Flagged so the caller can say WHY the text
                        // got shorter instead of leaving a parse error to
                        // explain it.
                        return Stripped {
                            text: result,
                            unterminated: true,
                        };
                    }
                }
            }
            None => {
                result.push_str(remaining);
                return Stripped::clean(result);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_a_single_think_block() {
        let out = strip_cot(
            "<think>secret plan</think>final answer",
            "<think>",
            "</think>",
        );
        assert_eq!(out.text, "final answer");
        assert!(!out.unterminated);
    }

    #[test]
    fn strips_multiple_think_blocks() {
        let out = strip_cot(
            "<think>a</think>keep1<think>b</think>keep2",
            "<think>",
            "</think>",
        );
        assert_eq!(out.text, "keep1keep2");
        assert!(!out.unterminated);
    }

    #[test]
    fn strip_to_empty_when_the_whole_response_is_reasoning() {
        let out = strip_cot("<think>only reasoning</think>", "<think>", "</think>");
        assert_eq!(out.text, "");
        assert!(!out.unterminated);
    }

    #[test]
    fn text_without_markers_passes_through_unchanged() {
        let out = strip_cot("plain answer, no leak", "<think>", "</think>");
        assert_eq!(out.text, "plain answer, no leak");
        assert!(!out.unterminated);
    }

    #[test]
    fn an_unterminated_marker_drops_the_remainder_rather_than_leaking_it() {
        let out = strip_cot("kept<think>never closed", "<think>", "</think>");
        assert_eq!(out.text, "kept");
        assert!(
            out.unterminated,
            "the truncation must be reported, not silent"
        );
    }
}
