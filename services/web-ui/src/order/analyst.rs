//! "Ask the analyst" on the ticket (DECISIONS 24; operator request
//! 2026-10-19: "have the trading analyst suggest a bracket").
//!
//! Pure: what the panel says about an ask, and what using its answer changes.
//! An answer is used only on the operator's click, only when core-api's own
//! check passed it, and only while the ticket is still the instrument, side
//! and entry it was asked for; it fills the take-profit and stop-loss and
//! nothing else. Review recomputes the reward/risk from the prices on the
//! ticket, and the operator's own submit sends the order.

use contracts::levels_ask::{status, AnalystAskView};

use crate::order::levels::{limit_conflicts, still_applies, LevelsAsk};
use crate::order::ticket::{InstrumentChoice, OrderDraft};

/// How long the ticket keeps reading an ask before it stops: past core-api's
/// queue expiry (2 minutes) and a claim's lease, so the last read is final.
pub const POLL_MS: u32 = 2000;
pub const POLL_READS: u32 = 90;

/// Where an ask stands on the ticket.
#[derive(Debug, Clone, PartialEq)]
pub enum AnalystUi {
    /// Sent; core-api has not answered yet.
    Asking,
    /// Queued or being answered.
    Waiting(AnalystAskView),
    /// Answered, failed or expired.
    Final(AnalystAskView),
    /// core-api would not take it; its own words.
    Refused(String),
    /// The ask may not have arrived.
    Unreachable,
}

impl AnalystUi {
    /// The state a read of the ask puts it in.
    pub fn from_view(v: AnalystAskView) -> AnalystUi {
        if status::is_final(&v.status) {
            AnalystUi::Final(v)
        } else {
            AnalystUi::Waiting(v)
        }
    }

    pub fn in_flight(&self) -> bool {
        matches!(self, AnalystUi::Asking | AnalystUi::Waiting(_))
    }
}

/// The draft with the analyst's take-profit and stop-loss, everything else
/// as it was. `None` unless the ask was answered, core-api's check passed
/// it, it was asked for what the draft still is, and the ticket's stop-loss
/// limit would not be stranded on the wrong side of its stop.
pub fn apply(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
    asked: &LevelsAsk,
    v: &AnalystAskView,
) -> Option<OrderDraft> {
    if v.status != status::DONE
        || v.instrument_id != asked.instrument_id
        || !v.check.as_ref().is_some_and(|c| c.ok)
        || !still_applies(d, choices, asked)
    {
        return None;
    }
    let p = v.proposal.as_ref()?;
    let stop = p.stop.normalize().to_string();
    if limit_conflicts(d, &asked.side, &stop) {
        return None;
    }
    let mut out = d.clone();
    out.take_profit_price = p.target.normalize().to_string();
    out.stop_loss_price = stop;
    Some(out)
}

/// What the panel says about an ask, in order: one headline, the analyst's
/// rationale (its own words, shown as text), notes, and why the answer
/// cannot be used.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Lines {
    pub headline: String,
    pub rationale: Option<String>,
    pub notes: Vec<String>,
    pub problems: Vec<String>,
}

pub fn lines(ui: &AnalystUi) -> Lines {
    let mut l = Lines::default();
    match ui {
        AnalystUi::Asking => l.headline = "Asking the analyst…".into(),
        AnalystUi::Refused(why) => l.headline = format!("The analyst was not asked: {why}"),
        AnalystUi::Unreachable => {
            l.headline = "Could not reach core-api: the ask may not have arrived.".into()
        }
        AnalystUi::Waiting(v) => {
            l.headline = if v.status == status::CLAIMED {
                "The analyst is answering…".into()
            } else {
                "Waiting for the analyst…".into()
            }
        }
        AnalystUi::Final(v) => match v.status.as_str() {
            status::EXPIRED => l.headline = "Nobody answered in time: ask again.".into(),
            status::DONE => match (&v.proposal, &v.check) {
                (Some(p), Some(c)) => {
                    let rr = c
                        .risk_reward
                        .map(|r| r.normalize().to_string())
                        .unwrap_or_else(|| "—".into());
                    let atr = c
                        .stop_atr
                        .map(|k| format!(" · stop {} ATR", k.normalize()))
                        .unwrap_or_default();
                    l.headline = format!(
                        "Analyst: Stop {} · Target {} · R:R {rr} (rechecked){atr}",
                        p.stop.normalize(),
                        p.target.normalize()
                    );
                    let why = p.rationale.trim();
                    if !why.is_empty() {
                        l.rationale = Some(why.to_string());
                    }
                    if c.stated_differs {
                        if let Some(s) = p.stated_risk_reward {
                            l.notes.push(format!(
                                "The analyst stated R:R {}; its prices give {rr}.",
                                s.normalize()
                            ));
                        }
                    }
                    if !c.ok {
                        l.problems = c.reasons.clone();
                    }
                }
                _ => l.headline = "The answer could not be read.".into(),
            },
            _ => {
                l.headline = format!(
                    "The analyst could not answer: {}",
                    v.error.as_deref().unwrap_or("no reason given")
                )
            }
        },
    }
    if let AnalystUi::Final(v) = ui {
        let model = v
            .model
            .as_deref()
            .map(|m| format!("{m}, "))
            .unwrap_or_default();
        if let Some(cost) = v.cost_usd {
            l.notes
                .push(format!("{model}${} spent.", cost.round_dp(4).normalize()));
        }
    }
    l
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::instrument_choices;
    use contracts::levels_ask::{AnalystCheck, AnalystProposal};
    use rust_decimal::Decimal;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn draft() -> OrderDraft {
        let mut x = OrderDraft::blank("AAPL.US");
        x.order_type = "limit".into();
        x.limit_price = "100".into();
        x.bracket = true;
        x.size = "1".into();
        x
    }

    fn asked() -> LevelsAsk {
        LevelsAsk {
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: d("100"),
            from_quote: false,
        }
    }

    fn view(status: &str, ok: bool) -> AnalystAskView {
        AnalystAskView {
            id: "la_x".into(),
            status: status.into(),
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            entry: d("100"),
            from_quote: false,
            created_at_ns: 0,
            proposal: Some(AnalystProposal {
                stop: d("97.00"),
                target: d("106"),
                stated_risk_reward: Some(d("2.5")),
                rationale: "Under the 3-day low; target at the 10-day high.".into(),
            }),
            model: Some("claude-opus-5-5".into()),
            check: Some(AnalystCheck {
                ok,
                reasons: if ok {
                    vec![]
                } else {
                    vec!["reward/risk 1.2 is below 1.5".into()]
                },
                risk_reward: Some(d("2")),
                stop_atr: Some(d("1.5")),
                stated_differs: true,
                ..AnalystCheck::default()
            }),
            error: None,
            cost_usd: Some(d("0.0412")),
        }
    }

    #[test]
    fn a_checked_answer_fills_only_the_two_levels() {
        let c = instrument_choices();
        let out = apply(&draft(), &c, &asked(), &view(status::DONE, true)).unwrap();
        assert_eq!(
            (out.take_profit_price.as_str(), out.stop_loss_price.as_str()),
            ("106", "97")
        );
        let mut back = out.clone();
        back.take_profit_price.clear();
        back.stop_loss_price.clear();
        assert_eq!(back, draft(), "nothing else moved");
    }

    #[test]
    fn an_answer_is_not_used_unless_checked_current_and_safe() {
        let c = instrument_choices();
        // core-api's check refused it.
        assert_eq!(
            apply(&draft(), &c, &asked(), &view(status::DONE, false)),
            None
        );
        // Not answered yet, or failed.
        for s in [
            status::QUEUED,
            status::CLAIMED,
            status::FAILED,
            status::EXPIRED,
        ] {
            assert_eq!(apply(&draft(), &c, &asked(), &view(s, true)), None, "{s}");
        }
        // The entry moved since the ask.
        let mut moved = draft();
        moved.limit_price = "101".into();
        assert_eq!(apply(&moved, &c, &asked(), &view(status::DONE, true)), None);
        // A stop-loss limit above the analyst's stop would strand the leg.
        let mut limit = draft();
        limit.stop_loss_limit_price = "98".into();
        assert_eq!(apply(&limit, &c, &asked(), &view(status::DONE, true)), None);
    }

    #[test]
    fn the_panel_says_what_was_proposed_why_and_what_was_found() {
        let l = lines(&AnalystUi::Final(view(status::DONE, false)));
        assert_eq!(
            l.headline,
            "Analyst: Stop 97 · Target 106 · R:R 2 (rechecked) · stop 1.5 ATR"
        );
        assert_eq!(
            l.rationale.as_deref(),
            Some("Under the 3-day low; target at the 10-day high.")
        );
        assert!(l
            .notes
            .iter()
            .any(|n| n == "The analyst stated R:R 2.5; its prices give 2."));
        assert!(l
            .notes
            .iter()
            .any(|n| n == "claude-opus-5-5, $0.0412 spent."));
        assert_eq!(l.problems, vec!["reward/risk 1.2 is below 1.5".to_string()]);
        let ok = lines(&AnalystUi::Final(view(status::DONE, true)));
        assert!(ok.problems.is_empty());
        // The other states, in words.
        let mut failed = view(status::FAILED, false);
        failed.error = Some("unusable answer: not JSON".into());
        assert_eq!(
            lines(&AnalystUi::Final(failed)).headline,
            "The analyst could not answer: unusable answer: not JSON"
        );
        assert!(lines(&AnalystUi::Final(view(status::EXPIRED, false)))
            .headline
            .contains("ask again"));
        assert!(lines(&AnalystUi::Waiting(view(status::CLAIMED, false)))
            .headline
            .contains("answering"));
        assert!(lines(&AnalystUi::Refused(
            "the analyst is not armed on this host".into()
        ))
        .headline
        .ends_with("not armed on this host"));
        assert!(AnalystUi::from_view(view(status::QUEUED, false)).in_flight());
        assert!(!AnalystUi::from_view(view(status::DONE, true)).in_flight());
    }
}
