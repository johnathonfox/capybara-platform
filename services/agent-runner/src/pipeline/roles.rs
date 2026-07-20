//! Prompt-file stem constants (design doc Component: role names). Each
//! constant is both the `PromptStore::get` lookup key and the file stem
//! under `services/agent-runner/prompts/<ROLE>.md`.

pub const ANALYST: &str = "analyst";
pub const DEBATE_BULL: &str = "debate_bull";
pub const DEBATE_BEAR: &str = "debate_bear";
pub const DEBATE_JUDGE: &str = "debate_judge";
pub const ARCHITECT: &str = "architect";
pub const RISK_CRITIC: &str = "risk_critic";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn role_consts_match_the_expected_prompt_file_stems() {
        assert_eq!(ANALYST, "analyst");
        assert_eq!(DEBATE_BULL, "debate_bull");
        assert_eq!(DEBATE_BEAR, "debate_bear");
        assert_eq!(DEBATE_JUDGE, "debate_judge");
        assert_eq!(ARCHITECT, "architect");
        assert_eq!(RISK_CRITIC, "risk_critic");
    }
}
