//! The analyst's one call: core-api's facts in, a stop and a target out.
//!
//! The facts are core-api's own (split-adjusted daily bars, ATR, the
//! rule-based suggestion, the gap tails): no news and no free text, so
//! nothing here needs the guardrail. The answer is a final output, held
//! strict (unknown keys refused) with one retry that names what was wrong;
//! core-api checks it again either way and the operator decides.

use contracts::levels_ask::{AnalystContext, AnalystProposal};
use llm::{CompletionRequest, LlmError, Message, Provider, Role, Router, Sleeper, Tier};
use rust_decimal::Decimal;
use serde_json::Value;

use crate::lenient::extract_json;
use crate::prompts::PromptStore;

/// The prompt file (`prompts/levels_analyst.md`).
pub const ROLE: &str = "levels_analyst";
/// Room for the JSON and a short rationale; the per-ask cap reserves it.
pub const MAX_TOKENS: u32 = 700;

#[derive(Debug, thiserror::Error)]
pub enum AskError {
    #[error("missing prompt {0}")]
    MissingPrompt(String),
    #[error(transparent)]
    Llm(#[from] LlmError),
    #[error("unusable answer: {0}")]
    Unparseable(String),
}

/// The user message: the ask and core-api's facts, as plain lines.
pub fn render(c: &AnalystContext) -> String {
    let side = if c.side == "sell" {
        "SELL (a short entry: the stop goes above, the target below)"
    } else {
        "BUY (a long entry: the stop goes below, the target above)"
    };
    let entry = if c.from_quote {
        format!(
            "{} (a market order: the {} it would fill at)",
            c.entry,
            if c.side == "sell" { "bid" } else { "ask" }
        )
    } else {
        c.entry.to_string()
    };
    let mut s = format!(
        "Instrument: {} ({})\nSide: {side}\nEntry: {entry}\nATR(14): {}\n\
         Rule-based suggestion (1 ATR stop, 2R target): stop {}, target {}\n",
        c.symbol, c.instrument_id, c.atr14, c.rule_stop, c.rule_target
    );
    match (c.gap_p1_pct, c.gap_samples) {
        (Some(p1), Some(n)) => s.push_str(&format!(
            "Overnight gaps over {n} nights: 1% opened at or below {p1}%{}\n",
            c.gap_p99_pct
                .map(|p| format!(", 1% at or above {p}%"))
                .unwrap_or_default()
        )),
        _ => s.push_str("Overnight gaps: not known for this instrument.\n"),
    }
    s.push_str(&format!(
        "Completed daily bars, oldest first ({}): date high low close\n",
        c.bars.len()
    ));
    for b in &c.bars {
        s.push_str(&format!("{} {} {} {}\n", b.date, b.high, b.low, b.close));
    }
    s
}

/// The answer as a proposal, or why it is not one. Prices may come as JSON
/// strings or numbers; a number is read from its own text, never through a
/// float.
pub fn parse(raw: &str) -> Result<AnalystProposal, String> {
    let mut v: Value =
        serde_json::from_str(extract_json(raw)).map_err(|e| format!("not JSON: {e}"))?;
    let obj = v
        .as_object_mut()
        .ok_or_else(|| "not a JSON object".to_string())?;
    for key in ["stop", "target", "stated_risk_reward"] {
        if let Some(Value::Number(n)) = obj.get(key) {
            let text = n.to_string();
            obj.insert(key.to_string(), Value::String(text));
        }
    }
    let p: AnalystProposal = serde_json::from_value(v).map_err(|e| e.to_string())?;
    if p.stop <= Decimal::ZERO || p.target <= Decimal::ZERO {
        return Err("stop and target must be positive prices".into());
    }
    if p.rationale.trim().is_empty() {
        return Err("the rationale is empty".into());
    }
    Ok(p)
}

/// Ask the analyst; one retry when the answer is not a proposal.
pub async fn ask<P: Provider, S: Sleeper>(
    router: &Router<P, S>,
    prompts: &PromptStore,
    c: &AnalystContext,
) -> Result<(AnalystProposal, String), AskError> {
    let system = prompts
        .get(ROLE)
        .ok_or_else(|| AskError::MissingPrompt(ROLE.to_string()))?;
    let facts = render(c);
    let mut messages = vec![Message {
        cache: false,
        role: Role::User,
        content: facts,
    }];
    let mut last_err = String::new();
    for _ in 0..2 {
        let resp = router
            .complete(CompletionRequest {
                tier: Tier::Frontier,
                system: system.clone(),
                messages: messages.clone(),
                max_tokens: MAX_TOKENS,
                temperature: Decimal::ZERO,
                label: ROLE.to_string(),
            })
            .await?;
        match parse(&resp.text) {
            Ok(p) => return Ok((p, resp.model.0)),
            Err(e) => {
                last_err = e.clone();
                messages.push(Message {
                    cache: false,
                    role: Role::Assistant,
                    content: resp.text,
                });
                messages.push(Message {
                    cache: false,
                    role: Role::User,
                    content: format!(
                        "That answer could not be used: {e}. Reply with only the JSON object \
                         {{\"stop\": \"...\", \"target\": \"...\", \"stated_risk_reward\": \"...\", \
                         \"rationale\": \"...\"}} and nothing else."
                    ),
                });
            }
        }
    }
    Err(AskError::Unparseable(last_err))
}

/// A context for tests here and in the worker's.
#[cfg(test)]
pub(crate) fn tests_context() -> AnalystContext {
    use contracts::levels_ask::AnalystBar;
    use std::str::FromStr;
    let d = |s: &str| Decimal::from_str(s).unwrap();
    AnalystContext {
        instrument_id: "AAPL.US".into(),
        symbol: "AAPL".into(),
        side: "buy".into(),
        entry: d("338.2"),
        from_quote: true,
        atr14: d("4.123"),
        bars: vec![AnalystBar {
            date: "2026-10-16".into(),
            high: d("340.1"),
            low: d("335.2"),
            close: d("338"),
        }],
        rule_stop: d("334.07"),
        rule_target: d("346.46"),
        gap_p1_pct: Some(d("-3.1")),
        gap_p99_pct: Some(d("2.8")),
        gap_samples: Some(752),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn context() -> AnalystContext {
        super::tests_context()
    }

    #[test]
    fn the_facts_name_the_side_entry_bars_and_gaps() {
        let s = render(&context());
        assert!(s.contains("Side: BUY"), "{s}");
        assert!(
            s.contains("Entry: 338.2 (a market order: the ask it would fill at)"),
            "{s}"
        );
        assert!(s.contains("ATR(14): 4.123"), "{s}");
        assert!(s.contains("stop 334.07, target 346.46"), "{s}");
        assert!(
            s.contains("752 nights") && s.contains("-3.1%") && s.contains("2.8%"),
            "{s}"
        );
        assert!(s.contains("2026-10-16 340.1 335.2 338"), "{s}");
        let mut sell = context();
        sell.side = "sell".into();
        sell.gap_p1_pct = None;
        let s = render(&sell);
        assert!(
            s.contains("Side: SELL") && s.contains("the bid it would fill at"),
            "{s}"
        );
        assert!(s.contains("not known"), "{s}");
    }

    #[test]
    fn an_answer_is_read_strictly_and_its_numbers_exactly() {
        let p = parse(
            "Here you go:\n```json\n{\"stop\": 333.95, \"target\": \"347.8\", \
             \"stated_risk_reward\": 2.1, \"rationale\": \"under Friday's low\"}\n```",
        )
        .unwrap();
        assert_eq!(p.stop, d("333.95"));
        assert_eq!(p.target, d("347.8"));
        assert_eq!(p.stated_risk_reward, Some(d("2.1")));
        for bad in [
            "no json at all",
            r#"{"stop": "1", "target": "2"}"#,
            r#"{"stop": "1", "target": "2", "rationale": "x", "entry": "3"}"#,
            r#"{"stop": "0", "target": "2", "rationale": "x"}"#,
            r#"{"stop": "1", "target": "2", "rationale": "  "}"#,
        ] {
            assert!(parse(bad).is_err(), "{bad}");
        }
    }
}
