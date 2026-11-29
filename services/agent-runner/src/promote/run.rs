//! `promote`: the end-to-end orchestrator — `run_and_fold`, then (when
//! armed) register the spec and submit the promotion report. A `Fail`
//! verdict is a VALID outcome, never an error — it is still
//! registered+recorded when armed, exactly like a `Pass` (cardinal rule
//! #1: the deterministic gate decides; a rejection is a decision, not a
//! failure of this function).

use promotion::check::Verdict;
use promotion::report::PromotionReport;

use crate::pipeline::run::Candidate;
use crate::promote::backtest::run_and_fold;
use crate::promote::client::{RegistryClient, RemoteStatus};
use crate::promote::{PromoteConfig, PromoteError};

#[derive(Debug, Clone, PartialEq)]
pub struct PromotionOutcome {
    pub report: PromotionReport,
    pub verdict: Verdict,
    /// `Some((id, version, status))` when armed and submitted; `None` on a
    /// dry run (`AGENT_SUBMIT_ENABLED=false` / `cfg.submit_enabled`).
    pub submitted: Option<(String, i32, RemoteStatus)>,
}

/// Run the backtest + fold the gate for `candidate`, then — only when
/// `cfg.submit_enabled` — register the spec and submit the resulting
/// report. Disarmed: returns the report with `submitted: None`, no client
/// call at all (a pure dry run).
pub async fn promote(
    candidate: &Candidate,
    bars: &[spec_engine::Bar],
    cfg: &PromoteConfig,
    client: &impl RegistryClient,
) -> Result<PromotionOutcome, PromoteError> {
    let report = run_and_fold(
        &candidate.spec,
        &candidate.claims,
        bars,
        &cfg.backtest,
        &cfg.gate,
    )?;
    let verdict = report.gate.verdict;

    if !cfg.submit_enabled {
        tracing::info!(
            spec_id = %report.spec_id,
            verdict = ?verdict,
            "promote: dry run (submit disarmed), not submitting to the registry"
        );
        return Ok(PromotionOutcome {
            report,
            verdict,
            submitted: None,
        });
    }

    let registered = client.register(&candidate.spec).await?;
    let mut report = report;
    report.version = Some(registered.version);
    let status = client
        .submit_promotion(&registered.id, registered.version, &report)
        .await?;
    tracing::info!(
        spec_id = %registered.id,
        version = registered.version,
        verdict = ?verdict,
        status = ?status,
        "promote: submitted to the registry"
    );
    Ok(PromotionOutcome {
        report,
        verdict,
        submitted: Some((registered.id, registered.version, status)),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::pipeline::transcript::Transcript;
    use crate::promote::client::{FakeCall, FakeRegistryClient};
    use contracts::spec::{
        AnySpec, DataFeed, Entry, EntryRule, Evaluate, Exit, OrderType, Risk, Schedule, Signal,
        Sizing, SpecAssetClass, StrategySpec, Timeframe, Universe, UniverseStatic,
    };
    use promotion::claims::StatedMetrics;
    use rust_decimal::Decimal;

    fn geometry_clean_spec() -> AnySpec {
        AnySpec::V1(StrategySpec {
            spec_version: "0.1".to_string(),
            id: "promote-run-test".to_string(),
            name: None,
            notes: None,
            universe: Universe::Static(UniverseStatic {
                asset_class: SpecAssetClass::UsEquity,
                symbols: vec!["AAPL.US".to_string()],
            }),
            data: vec![DataFeed::Bars1m],
            signals: vec![Signal::SmaCross {
                id: "fast_slow".to_string(),
                fast: 2,
                slow: 3,
            }],
            entry: Entry {
                rule: EntryRule::AllSignals,
                order_type: OrderType::Market,
                limit_offset_bps: None,
            },
            exit: Exit {
                stop_loss_pct: 4.0,
                take_profit_pct: Some(6.0),
                trailing_stop_pct: None,
                time_stop_bars: None,
                atr: None,
            },
            sizing: Sizing::FixedFraction { position_pct: 25.0 },
            risk: Risk {
                max_positions: 5,
                max_gross_exposure: 1.25,
                daily_loss_kill_pct: 5.0,
                max_drawdown_kill_pct: 25.0,
                venue_deviation_max_bps: None,
            },
            schedule: Schedule {
                sessions: Default::default(),
                evaluate: Evaluate::OnBarClose,
                timeframe: Timeframe::D1,
            },
        })
    }

    fn candidate_with(spec: AnySpec, risk_reward: Decimal) -> Candidate {
        let recomputed = promotion::geometry::recompute(&spec);
        let claims = StatedMetrics {
            risk_reward: Some(risk_reward),
            expected_return_pct: None,
            max_loss_pct: None,
        };
        let gate = promotion::check::check(
            recomputed,
            Some(claims),
            &promotion::check::GateConfig::default(),
        );
        Candidate {
            spec,
            claims,
            gate,
            transcript: Transcript::new(),
        }
    }

    fn bar(ts_ns: i64, price: &str) -> spec_engine::Bar {
        let p: Decimal = price.parse().unwrap();
        spec_engine::Bar {
            ts_ns,
            open: p,
            high: p,
            low: p,
            close: p,
            // Non-zero: a zero-volume bar is now "nothing traded" and
            // fills nothing (backtester's volume gate).
            volume: Decimal::ONE,
        }
    }

    const DAY_NS: i64 = 86_400_000_000_000;

    fn flat_bars() -> Vec<spec_engine::Bar> {
        (0..5).map(|i| bar(i * DAY_NS, "10.0")).collect()
    }

    fn test_cfg(submit_enabled: bool) -> PromoteConfig {
        PromoteConfig {
            submit_enabled,
            core_api_url: "http://unused.invalid".to_string(),
            bot_service_token: Some("test-token".to_string()),
            backtest: backtester::BacktestConfig {
                capital: Decimal::from(100_000),
                fee_bps: Decimal::ZERO,
                slippage_bps: Decimal::ZERO,
                extended_slippage_bps: Decimal::ZERO,
                equity_fee_bps: None,
                equity_slippage_bps: None,
            },
            gate: promotion::check::GateConfig::default(),
        }
    }

    #[tokio::test]
    async fn disarmed_never_calls_the_registry_client() {
        let candidate = candidate_with(geometry_clean_spec(), Decimal::new(15, 1));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "should-not-be-used".to_string(),
                version: 1,
            },
            crate::promote::RemoteStatus::Approved,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(false), &client)
            .await
            .unwrap();

        assert_eq!(outcome.submitted, None);
        assert!(client.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn armed_calls_register_then_submit_promotion_with_the_right_args() {
        let candidate = candidate_with(geometry_clean_spec(), Decimal::new(15, 1));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "promote-run-test".to_string(),
                version: 7,
            },
            crate::promote::RemoteStatus::Approved,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(true), &client)
            .await
            .unwrap();

        assert_eq!(
            outcome.submitted,
            Some((
                "promote-run-test".to_string(),
                7,
                crate::promote::RemoteStatus::Approved
            ))
        );
        let calls = client.calls.lock().unwrap();
        assert_eq!(calls.len(), 2);
        match &calls[0] {
            FakeCall::Register(spec) => assert_eq!(spec, &candidate.spec),
            other => panic!("expected Register first, got {other:?}"),
        }
        match &calls[1] {
            FakeCall::SubmitPromotion {
                id,
                version,
                report,
            } => {
                assert_eq!(id, "promote-run-test");
                assert_eq!(*version, 7);
                assert_eq!(report.version, Some(7));
            }
            other => panic!("expected SubmitPromotion second, got {other:?}"),
        }
    }

    /// A `Fail` verdict, ARMED, is a valid outcome — it is still
    /// registered+submitted (the registry records it as rejected), and
    /// `promote` returns `Ok`, never an error.
    #[tokio::test]
    async fn a_fail_verdict_armed_still_registers_and_submits_and_returns_ok() {
        // stated risk_reward=4.0 mismatches the spec's own geometry
        // (1.5), tripping `StatedNeqRecomputed` and failing the gate —
        // exactly the "never trust model-stated numbers" cardinal case.
        let candidate = candidate_with(geometry_clean_spec(), Decimal::from(4));
        let client = FakeRegistryClient::new(
            crate::promote::Registered {
                id: "promote-run-test".to_string(),
                version: 3,
            },
            crate::promote::RemoteStatus::Rejected,
        );

        let outcome = promote(&candidate, &flat_bars(), &test_cfg(true), &client)
            .await
            .unwrap();

        assert_eq!(outcome.verdict, promotion::check::Verdict::Fail);
        assert!(outcome.submitted.is_some());
        assert_eq!(client.calls.lock().unwrap().len(), 2);
    }
}
