//! CoT-leak validator (design doc Router step 4): strips
//! `<start>...<end>` blocks (default `<think>...</think>`, both markers
//! configurable) from a provider's response text before it ever reaches an
//! agent's downstream reasoning. An unterminated start marker drops the
//! remainder of the text rather than letting a partial leak through.

pub fn strip_cot(text: &str, start: &str, end: &str) -> String {
    if start.is_empty() {
        return text.to_string();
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
                        // Unterminated marker: never let a partial leak through.
                        return result;
                    }
                }
            }
            None => {
                result.push_str(remaining);
                return result;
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
        assert_eq!(out, "final answer");
    }

    #[test]
    fn strips_multiple_think_blocks() {
        let out = strip_cot(
            "<think>a</think>keep1<think>b</think>keep2",
            "<think>",
            "</think>",
        );
        assert_eq!(out, "keep1keep2");
    }

    #[test]
    fn strip_to_empty_when_the_whole_response_is_reasoning() {
        let out = strip_cot("<think>only reasoning</think>", "<think>", "</think>");
        assert_eq!(out, "");
    }

    #[test]
    fn text_without_markers_passes_through_unchanged() {
        let out = strip_cot("plain answer, no leak", "<think>", "</think>");
        assert_eq!(out, "plain answer, no leak");
    }

    #[test]
    fn an_unterminated_marker_drops_the_remainder_rather_than_leaking_it() {
        let out = strip_cot("kept<think>never closed", "<think>", "</think>");
        assert_eq!(out, "kept");
    }
}
