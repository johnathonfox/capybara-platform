//! An ordered, no-secrets record of every stage's prompt-label + output —
//! provenance/debugging data carried on `Candidate`. Never holds a prompt's
//! system text or a raw untrusted snippet, only the model's output text.

use llm::Tier;

#[derive(Debug, Clone, PartialEq)]
pub struct TranscriptEntry {
    pub label: String,
    pub tier: Tier,
    pub output: String,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Transcript {
    entries: Vec<TranscriptEntry>,
}

impl Transcript {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn push(&mut self, entry: TranscriptEntry) {
        self.entries.push(entry);
    }

    pub fn entries(&self) -> &[TranscriptEntry] {
        &self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn transcript_preserves_push_order() {
        let mut t = Transcript::new();
        t.push(TranscriptEntry {
            label: "analyst".to_string(),
            tier: Tier::Cheap,
            output: "finding".to_string(),
        });
        t.push(TranscriptEntry {
            label: "architect".to_string(),
            tier: Tier::Frontier,
            output: "spec".to_string(),
        });

        let labels: Vec<&str> = t.entries().iter().map(|e| e.label.as_str()).collect();
        assert_eq!(labels, vec!["analyst", "architect"]);
    }

    #[test]
    fn a_new_transcript_starts_empty() {
        assert_eq!(Transcript::new().entries().len(), 0);
    }
}
