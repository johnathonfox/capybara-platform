//! The deterministic gate for trade ideas (DECISIONS 21).
//!
//! "Never trust model-stated numbers" (LESSONS / DECISIONS 16): every number
//! that decides the verdict is recomputed here from the idea's own entry,
//! stop and target, and the reference price comes from OUR context snapshot,
//! never from the model. A stated risk/reward that disagrees with the
//! recomputed one is itself a violation, even when the recomputed value
//! clears the floor.
//!
//! Price-based and side-aware, unlike `promotion::geometry` (which works on
//! spec percentages). The SEMANTICS match `promotion::check`: same 1.5 floor,
//! stated vs recomputed always checked.
//!
//! Pure: no I/O, no clock. agent-runner runs it before reporting a result,
//! and core-api runs it again on receipt and stores its own verdict — a
//! service token must never be able to self-assert "passed".
//!
//! Fails closed: a missing reference price, or unknown shortability on a
//! short, is a violation. Unknown earnings is a flag, never a silent pass.
use contracts::idea::{Direction, Rating, TradeIdea};

pub mod levels;
use rust_decimal::Decimal;
use serde::{Deserialize, Serialize};

/// Thresholds, one place. Defaults follow the legacy system and the
/// strategy gate.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IdeaGateConfig {
    /// Recomputed reward/risk must be at least this. Legacy and
    /// `promotion::check` both use 1.5.
    pub min_risk_reward: Decimal,
    /// |stated − recomputed| above this is a violation. Wider than the
    /// strategy gate's 0.01 because price levels make 2-decimal R:R noisy.
    pub stated_tolerance: Decimal,
    /// Entry must sit within this percent of the reference price (legacy
    /// `ENTRY_BAND_PCT`).
    pub entry_band_pct: Decimal,
    /// A stop closer than this fraction of ATR(14) is flagged as noise.
    pub noise_stop_atr_fraction: Decimal,
}

impl Default for IdeaGateConfig {
    fn default() -> Self {
        Self {
            min_risk_reward: Decimal::new(15, 1),
            stated_tolerance: Decimal::new(5, 2),
            entry_band_pct: Decimal::from(5),
            noise_stop_atr_fraction: Decimal::new(5, 1),
        }
    }
}

/// Facts from our own context snapshot. Nothing here comes from the model.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GateContext {
    /// The symbol the committee was asked about.
    pub expected_symbol: String,
    /// Last price from the snapshot. `None` or non-positive fails closed.
    pub reference_px: Option<Decimal>,
    /// The scan's deterministic direction, if the idea came from a scan.
    pub direction_hint: Option<Direction>,
    /// Alpaca's `shortable` for the symbol; `None` = unknown.
    pub shortable: Option<bool>,
    /// ATR(14) on daily bars, if computed.
    pub atr14: Option<Decimal>,
    /// Trading days to the next earnings report; `None` = unknown.
    pub earnings_in_days: Option<u32>,
    /// Trading days since a report already out, when the context found one
    /// in its lookback (operator 2026-10-28: an issued report is a past
    /// catalyst, not upcoming risk). Absent in contexts stored before it.
    #[serde(default)]
    pub earnings_reported_days_ago: Option<u32>,
    /// Trading days ahead the earnings calendar was read for and listed no
    /// report for the symbol (operator 2026-12-14: an empty window is a
    /// checked answer, not an unknown one). `None` when the calendar was not
    /// read, or found a report. Absent in contexts stored before it.
    #[serde(default)]
    pub earnings_clear_days: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum Verdict {
    Pass,
    Fail,
}

/// Numbers recomputed from the levels. Only present when the levels exist
/// and the geometry is valid.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Recomputed {
    pub risk_per_share: Decimal,
    pub reward_per_share: Decimal,
    pub risk_reward: Decimal,
    /// |entry − reference| / reference × 100.
    pub entry_distance_pct: Option<Decimal>,
}

/// Enforced: any one fails the idea.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Violation {
    SymbolMismatch {
        expected: String,
        got: String,
    },
    /// The committee said HOLD: no trade.
    Hold,
    MissingLevels,
    /// Long needs stop < entry < target; short needs target < entry < stop.
    BadGeometry,
    RiskRewardBelowFloor {
        recomputed: Decimal,
        floor: Decimal,
    },
    StatedMismatch {
        stated: Decimal,
        recomputed: Decimal,
    },
    NoReferencePrice,
    EntryOutsideBand {
        distance_pct: Decimal,
        band_pct: Decimal,
    },
    /// More decimal places than the broker accepts (2 at or above $1, else 4).
    BadTickSize {
        field: String,
    },
    RatingDirectionMismatch,
    DirectionHintMismatch {
        hint: Direction,
    },
    ShortNotShortable,
    ShortabilityUnknown,
}

/// Shown to the operator; never fails the idea.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub enum Flag {
    EarningsWithinHorizon {
        days: u32,
    },
    EarningsUnknown,
    /// The calendar was read and lists no report for this many trading days,
    /// which covers the holding period: earnings are not a risk to this idea.
    NoEarningsWithin {
        days: u32,
    },
    /// The last report is already out: its reaction is in the price, and
    /// the next one is not inside the calendar's lookahead.
    EarningsReported {
        days_ago: u32,
    },
    /// Stop is inside normal daily noise.
    NoiseStop {
        stop_distance: Decimal,
        atr14: Decimal,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct IdeaGateReport {
    pub verdict: Verdict,
    pub recomputed: Option<Recomputed>,
    pub violations: Vec<Violation>,
    pub flags: Vec<Flag>,
}

/// Run every check. Total: never panics, always returns a report.
pub fn check_idea(idea: &TradeIdea, ctx: &GateContext, cfg: &IdeaGateConfig) -> IdeaGateReport {
    let mut violations = Vec::new();
    let mut flags = Vec::new();

    if idea.symbol != ctx.expected_symbol {
        violations.push(Violation::SymbolMismatch {
            expected: ctx.expected_symbol.clone(),
            got: idea.symbol.clone(),
        });
    }

    match idea.rating.direction() {
        None => violations.push(Violation::Hold),
        Some(d) if d != idea.direction => violations.push(Violation::RatingDirectionMismatch),
        Some(_) => {}
    }
    if let Some(hint) = ctx.direction_hint {
        if hint != idea.direction {
            violations.push(Violation::DirectionHintMismatch { hint });
        }
    }

    if idea.direction == Direction::Short {
        match ctx.shortable {
            Some(true) => {}
            Some(false) => violations.push(Violation::ShortNotShortable),
            None => violations.push(Violation::ShortabilityUnknown),
        }
    }

    let reference = ctx.reference_px.filter(|p| *p > Decimal::ZERO);
    if reference.is_none() {
        violations.push(Violation::NoReferencePrice);
    }

    let mut recomputed = None;
    match (idea.entry, idea.stop, idea.target) {
        (Some(entry), Some(stop), Some(target)) => {
            for (field, px) in [("entry", entry), ("stop", stop), ("target", target)] {
                if !tick_ok(px) {
                    violations.push(Violation::BadTickSize {
                        field: field.to_string(),
                    });
                }
            }
            // Checked arithmetic throughout: the gate must be total for any
            // Decimal a model can produce, never a panic in core-api.
            match geometry(idea.direction, entry, stop, target)
                .and_then(|(risk, reward)| Some((risk, reward, reward.checked_div(risk)?)))
            {
                None => violations.push(Violation::BadGeometry),
                Some((risk, reward, rr)) => {
                    if rr < cfg.min_risk_reward {
                        violations.push(Violation::RiskRewardBelowFloor {
                            recomputed: rr,
                            floor: cfg.min_risk_reward,
                        });
                    }
                    if let Some(stated) = idea.stated_metrics.as_ref().and_then(|m| m.risk_reward) {
                        if (stated - rr).abs() > cfg.stated_tolerance {
                            violations.push(Violation::StatedMismatch {
                                stated,
                                recomputed: rr,
                            });
                        }
                    }
                    let entry_distance_pct =
                        reference.map(|r| (entry - r).abs() / r * Decimal::ONE_HUNDRED);
                    if let Some(distance_pct) = entry_distance_pct {
                        if distance_pct > cfg.entry_band_pct {
                            violations.push(Violation::EntryOutsideBand {
                                distance_pct,
                                band_pct: cfg.entry_band_pct,
                            });
                        }
                    }
                    if let Some(atr14) = ctx.atr14.filter(|a| *a > Decimal::ZERO) {
                        let noise = atr14
                            .checked_mul(cfg.noise_stop_atr_fraction)
                            .unwrap_or(Decimal::MAX);
                        if risk < noise {
                            flags.push(Flag::NoiseStop {
                                stop_distance: risk,
                                atr14,
                            });
                        }
                    }
                    recomputed = Some(Recomputed {
                        risk_per_share: risk,
                        reward_per_share: reward,
                        risk_reward: rr,
                        entry_distance_pct,
                    });
                }
            }
        }
        _ if idea.rating == Rating::Hold => {}
        _ => violations.push(Violation::MissingLevels),
    }

    if let Some(days_ago) = ctx.earnings_reported_days_ago {
        flags.push(Flag::EarningsReported { days_ago });
    }
    match ctx.earnings_in_days {
        // A fresh report explains the empty lookahead: the next is a
        // quarter away, not unknown.
        None if ctx.earnings_reported_days_ago.is_some() => {}
        // A checked, empty calendar that covers the hold: nothing to worry
        // about. One shorter than the hold leaves the rest unknown.
        None => match ctx.earnings_clear_days {
            Some(days) if days >= u32::from(idea.horizon_days) => {
                flags.push(Flag::NoEarningsWithin { days })
            }
            _ => flags.push(Flag::EarningsUnknown),
        },
        Some(days) if days <= u32::from(idea.horizon_days) => {
            flags.push(Flag::EarningsWithinHorizon { days })
        }
        Some(_) => {}
    }

    IdeaGateReport {
        verdict: if violations.is_empty() {
            Verdict::Pass
        } else {
            Verdict::Fail
        },
        recomputed,
        violations,
        flags,
    }
}

/// `(risk, reward)` per share, both strictly positive, or `None` if the
/// levels are not ordered for the side or any level is non-positive.
pub fn geometry(
    direction: Direction,
    entry: Decimal,
    stop: Decimal,
    target: Decimal,
) -> Option<(Decimal, Decimal)> {
    if entry <= Decimal::ZERO || stop <= Decimal::ZERO || target <= Decimal::ZERO {
        return None;
    }
    let (risk, reward) = match direction {
        Direction::Long => (entry.checked_sub(stop)?, target.checked_sub(entry)?),
        Direction::Short => (stop.checked_sub(entry)?, entry.checked_sub(target)?),
    };
    (risk > Decimal::ZERO && reward > Decimal::ZERO).then_some((risk, reward))
}

/// US equity tick rule: at most 2 decimal places at or above $1, at most 4
/// below. Trailing zeros don't count (`182.50` is 2 places).
pub fn tick_ok(px: Decimal) -> bool {
    let places = px.normalize().scale();
    if px >= Decimal::ONE {
        places <= 2
    } else {
        places <= 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea::{parse_and_validate, Confidence, StatedIdeaMetrics};
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    fn long() -> TradeIdea {
        parse_and_validate(include_str!(
            "../../../contracts/schemas/examples/trade_idea/long-breakout.json"
        ))
        .unwrap()
    }

    fn short() -> TradeIdea {
        TradeIdea {
            direction: Direction::Short,
            rating: Rating::Sell,
            entry: Some(d("182.50")),
            stop: Some(d("186.00")),
            target: Some(d("175.00")),
            stated_metrics: None,
            ..long()
        }
    }

    fn ctx() -> GateContext {
        GateContext {
            expected_symbol: "NVDA".into(),
            reference_px: Some(d("181.90")),
            direction_hint: None,
            shortable: Some(true),
            atr14: Some(d("5.00")),
            earnings_in_days: Some(30),
            earnings_reported_days_ago: None,
            earnings_clear_days: None,
        }
    }

    #[test]
    fn a_checked_empty_calendar_covering_the_hold_is_not_unknown() {
        let mut c = ctx();
        c.earnings_in_days = None;
        let horizon = u32::from(long().horizon_days);
        c.earnings_clear_days = Some(horizon);
        let r = check_idea(&long(), &c, &IdeaGateConfig::default());
        assert!(r.flags.contains(&Flag::NoEarningsWithin { days: horizon }));
        assert!(!r.flags.contains(&Flag::EarningsUnknown));
        // A window shorter than the hold leaves its tail unknown.
        c.earnings_clear_days = Some(horizon - 1);
        let r = check_idea(&long(), &c, &IdeaGateConfig::default());
        assert!(r.flags.contains(&Flag::EarningsUnknown));
        // A context stored before the field reads as not checked.
        let mut v = serde_json::to_value(&c).unwrap();
        v.as_object_mut().unwrap().remove("earnings_clear_days");
        let old: GateContext = serde_json::from_value(v).unwrap();
        assert_eq!(old.earnings_clear_days, None);
    }

    fn codes(r: &IdeaGateReport) -> Vec<String> {
        r.violations
            .iter()
            .map(|v| {
                format!("{v:?}")
                    .split([' ', '{', '('])
                    .next()
                    .unwrap()
                    .to_string()
            })
            .collect()
    }

    #[test]
    fn the_example_passes_and_r_r_is_recomputed() {
        let r = check_idea(&long(), &ctx(), &IdeaGateConfig::default());
        assert_eq!(r.verdict, Verdict::Pass, "{:?}", r.violations);
        let rc = r.recomputed.unwrap();
        assert_eq!(rc.risk_per_share, d("6.50"));
        assert_eq!(rc.reward_per_share, d("12.50"));
        // 12.50 / 6.50 = 1.923..., stated 1.92 is within tolerance.
        assert!(rc.risk_reward > d("1.92") && rc.risk_reward < d("1.93"));
        assert!(r.flags.is_empty());
    }

    /// The legacy bug: the model overstated R:R to pass its own gate.
    #[test]
    fn an_inflated_stated_r_r_fails_even_when_the_real_one_passes() {
        let mut idea = long();
        idea.stated_metrics = Some(StatedIdeaMetrics {
            risk_reward: Some(d("3.0")),
        });
        let r = check_idea(&idea, &ctx(), &IdeaGateConfig::default());
        assert_eq!(r.verdict, Verdict::Fail);
        assert_eq!(codes(&r), ["StatedMismatch"]);
    }

    #[test]
    fn r_r_below_the_floor_fails() {
        let mut idea = long();
        idea.target = Some(d("190.00")); // reward 7.50 / risk 6.50 = 1.15
        idea.stated_metrics = None;
        let r = check_idea(&idea, &ctx(), &IdeaGateConfig::default());
        assert_eq!(codes(&r), ["RiskRewardBelowFloor"]);
    }

    #[test]
    fn levels_on_the_wrong_side_fail_geometry() {
        let mut idea = long();
        idea.stop = Some(d("185.00")); // stop above entry on a long
        let r = check_idea(&idea, &ctx(), &IdeaGateConfig::default());
        assert_eq!(codes(&r), ["BadGeometry"]);
        assert!(r.recomputed.is_none());
    }

    #[test]
    fn a_valid_short_passes_and_mirrored_geometry_holds() {
        let r = check_idea(&short(), &ctx(), &IdeaGateConfig::default());
        assert_eq!(r.verdict, Verdict::Pass, "{:?}", r.violations);
        assert_eq!(r.recomputed.unwrap().risk_per_share, d("3.50"));
    }

    #[test]
    fn shorts_fail_closed_on_shortability() {
        let mut c = ctx();
        c.shortable = Some(false);
        assert_eq!(
            codes(&check_idea(&short(), &c, &IdeaGateConfig::default())),
            ["ShortNotShortable"]
        );
        c.shortable = None;
        assert_eq!(
            codes(&check_idea(&short(), &c, &IdeaGateConfig::default())),
            ["ShortabilityUnknown"]
        );
        // A long never needs shortability.
        assert_eq!(
            check_idea(&long(), &c, &IdeaGateConfig::default()).verdict,
            Verdict::Pass
        );
    }

    #[test]
    fn no_reference_price_fails_closed() {
        let mut c = ctx();
        c.reference_px = None;
        assert!(codes(&check_idea(&long(), &c, &IdeaGateConfig::default()))
            .contains(&"NoReferencePrice".to_string()));
        c.reference_px = Some(Decimal::ZERO);
        assert!(codes(&check_idea(&long(), &c, &IdeaGateConfig::default()))
            .contains(&"NoReferencePrice".to_string()));
    }

    #[test]
    fn entry_far_from_the_reference_price_fails() {
        let mut c = ctx();
        c.reference_px = Some(d("170.00")); // entry 182.50 is 7.35% away
        assert_eq!(
            codes(&check_idea(&long(), &c, &IdeaGateConfig::default())),
            ["EntryOutsideBand"]
        );
    }

    #[test]
    fn hold_is_a_rejection_not_an_error() {
        let hold = parse_and_validate(include_str!(
            "../../../contracts/schemas/examples/trade_idea/hold.json"
        ))
        .unwrap();
        let mut c = ctx();
        c.expected_symbol = "BRK.B".into();
        let r = check_idea(&hold, &c, &IdeaGateConfig::default());
        assert_eq!(codes(&r), ["Hold"]);
    }

    #[test]
    fn rating_and_hint_must_agree_with_direction() {
        let mut idea = long();
        idea.rating = Rating::Sell;
        assert!(
            codes(&check_idea(&idea, &ctx(), &IdeaGateConfig::default()))
                .contains(&"RatingDirectionMismatch".to_string())
        );
        let mut c = ctx();
        c.direction_hint = Some(Direction::Short);
        assert!(codes(&check_idea(&long(), &c, &IdeaGateConfig::default()))
            .contains(&"DirectionHintMismatch".to_string()));
    }

    #[test]
    fn symbol_must_be_the_one_asked_about() {
        let mut c = ctx();
        c.expected_symbol = "AMD".into();
        assert_eq!(
            codes(&check_idea(&long(), &c, &IdeaGateConfig::default())),
            ["SymbolMismatch"]
        );
    }

    #[test]
    fn missing_levels_on_a_trade_rating_fail() {
        let mut idea = long();
        idea.target = None;
        assert_eq!(
            codes(&check_idea(&idea, &ctx(), &IdeaGateConfig::default())),
            ["MissingLevels"]
        );
    }

    #[test]
    fn tick_size_rule() {
        assert!(tick_ok(d("182.50")));
        assert!(tick_ok(d("182.500000")));
        assert!(!tick_ok(d("182.505")));
        assert!(tick_ok(d("0.1234")));
        assert!(!tick_ok(d("0.12345")));
        let mut idea = long();
        idea.entry = Some(d("182.505"));
        assert!(
            codes(&check_idea(&idea, &ctx(), &IdeaGateConfig::default()))
                .contains(&"BadTickSize".to_string())
        );
    }

    #[test]
    fn earnings_and_noise_stops_are_flags_not_failures() {
        let mut c = ctx();
        c.earnings_in_days = Some(3);
        c.atr14 = Some(d("20.00")); // stop distance 6.50 < 0.5 × 20
        let r = check_idea(&long(), &c, &IdeaGateConfig::default());
        assert_eq!(r.verdict, Verdict::Pass);
        assert!(r.flags.contains(&Flag::EarningsWithinHorizon { days: 3 }));
        assert!(r.flags.iter().any(|f| matches!(f, Flag::NoiseStop { .. })));
        c.earnings_in_days = None;
        assert!(check_idea(&long(), &c, &IdeaGateConfig::default())
            .flags
            .contains(&Flag::EarningsUnknown));
    }

    #[test]
    fn a_report_already_out_is_a_flag_and_not_unknown() {
        let mut c = ctx();
        c.earnings_in_days = None;
        c.earnings_reported_days_ago = Some(1);
        let r = check_idea(&long(), &c, &IdeaGateConfig::default());
        assert_eq!(r.verdict, Verdict::Pass);
        assert!(r.flags.contains(&Flag::EarningsReported { days_ago: 1 }));
        assert!(!r.flags.contains(&Flag::EarningsUnknown));
        // An upcoming one inside the horizon is still flagged beside it.
        c.earnings_in_days = Some(2);
        let r = check_idea(&long(), &c, &IdeaGateConfig::default());
        assert!(r.flags.contains(&Flag::EarningsWithinHorizon { days: 2 }));
        assert!(r.flags.contains(&Flag::EarningsReported { days_ago: 1 }));
        // A context stored before the field reads as no report.
        let mut v = serde_json::to_value(ctx()).unwrap();
        v.as_object_mut()
            .unwrap()
            .remove("earnings_reported_days_ago");
        let back: GateContext = serde_json::from_value(v).unwrap();
        assert_eq!(back.earnings_reported_days_ago, None);
    }

    #[test]
    fn report_round_trips_through_json() {
        let r = check_idea(&short(), &ctx(), &IdeaGateConfig::default());
        let back: IdeaGateReport =
            serde_json::from_str(&serde_json::to_string(&r).unwrap()).unwrap();
        assert_eq!(r, back);
    }

    #[test]
    fn extreme_values_never_panic() {
        let tiny = Decimal::new(1, 28);
        for (e, s, t, r) in [
            (Decimal::MAX, tiny, Decimal::MAX, Decimal::MAX),
            (
                Decimal::MAX,
                Decimal::MAX - Decimal::ONE,
                Decimal::MAX,
                tiny,
            ),
            (tiny, Decimal::new(5, 28), Decimal::MAX, tiny),
            (Decimal::MIN, Decimal::MIN, Decimal::MIN, Decimal::MIN),
        ] {
            for dir in [Direction::Long, Direction::Short] {
                let idea = TradeIdea {
                    direction: dir,
                    rating: if dir == Direction::Long {
                        Rating::Buy
                    } else {
                        Rating::Sell
                    },
                    entry: Some(e),
                    stop: Some(s),
                    target: Some(t),
                    ..long()
                };
                let mut c = ctx();
                c.reference_px = Some(r);
                c.atr14 = Some(Decimal::MAX);
                let _ = check_idea(&idea, &c, &IdeaGateConfig::default());
            }
        }
    }

    fn any_dec() -> impl proptest::strategy::Strategy<Value = Option<Decimal>> {
        use proptest::prelude::*;
        prop_oneof![
            Just(None),
            (-1_000_000i64..10_000_000i64, 0u32..6).prop_map(|(m, s)| Some(Decimal::new(m, s))),
        ]
    }

    proptest::proptest! {
        /// Total, and only ever Pass with valid geometry and R:R at the floor.
        #[test]
        fn gate_is_total_and_pass_implies_safe_geometry(
            entry in any_dec(), stop in any_dec(), target in any_dec(),
            reference in any_dec(), stated in any_dec(),
            short_side in proptest::bool::ANY,
            rating in 0u8..5, conf in 0u8..3,
        ) {
            let rating = [Rating::Buy, Rating::Overweight, Rating::Hold, Rating::Underweight, Rating::Sell][rating as usize];
            let confidence = [Confidence::Low, Confidence::Medium, Confidence::High][conf as usize];
            let direction = if short_side { Direction::Short } else { Direction::Long };
            let idea = TradeIdea {
                direction, rating, confidence, entry, stop, target,
                stated_metrics: Some(StatedIdeaMetrics { risk_reward: stated }),
                ..long()
            };
            let mut c = ctx();
            c.reference_px = reference;
            let cfg = IdeaGateConfig::default();
            let r = check_idea(&idea, &c, &cfg);
            if r.verdict == Verdict::Pass {
                let (e, s, t) = (entry.unwrap(), stop.unwrap(), target.unwrap());
                let (risk, reward) = geometry(direction, e, s, t).unwrap();
                proptest::prop_assert!(reward / risk >= cfg.min_risk_reward);
                proptest::prop_assert_eq!(rating.direction(), Some(direction));
                proptest::prop_assert!(reference.unwrap() > Decimal::ZERO);
            }
        }
    }
}
