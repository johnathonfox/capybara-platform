//! Seed a freshly-booted strategy engine with historical bars.
//!
//! **A runner starts with an empty indicator.** Before this existed it built
//! history from the live feed alone, so a spec with a 120-bar z-score lookback
//! on 5m bars needed ~10 hours of REGULAR SESSION — a day and a half of trading
//! — before it could produce its first signal, and every restart reset the
//! clock. `soxs-intraday-mean-reversion` v3 was activated on 2026-08-17 at
//! 17:58 ET and could not have signalled through the whole of the next session:
//! at the 09:40 entry its own backtest found, the live engine held ten 5m
//! buckets against the 120 it needed.
//!
//! That is a backtest/live divergence of the exact kind CLAUDE.md principle 8
//! forbids: the same spec, given three years of history in the backtest and
//! nothing at all live, is not the same strategy. Deploys are frequent, so the
//! blind window was a permanent condition rather than a startup transient.
//!
//! Seeding reads the SAME `md_bars_1m` rows through the SAME
//! `marketdata_store::fetch_bars` the gate uses, with the SAME session filter,
//! so a warm engine holds what the backtest held.
//!
//! **No order can escape.** `StrategyEngine::on_bar` returns intents and this
//! module drops them on the floor; the sink is never involved. Replaying
//! history through the live dispatch path would place orders for trades that
//! happened days ago.

use spec_engine::{Bar, EvalCtx, StrategyEngine};

/// How many timeframe bars of history to seed.
///
/// The engine does not expose its warm-up requirement, and the deepest lookback
/// a spec can ask for is bounded by the schema (`lookback_bars` <= 500, SMA
/// `slow` likewise). Seeding a fixed generous count is simpler than deriving it
/// per signal type and cannot under-seed; over-seeding costs a few thousand
/// rows read once at boot.
const SEED_BARS: i64 = 600;

/// The seed window in nanoseconds, in WALL-CLOCK terms.
///
/// Deliberately generous relative to `SEED_BARS`: an equity session is 6.5h of
/// a 24h day and closed at weekends, so 600 five-minute bars span far more
/// calendar time than 600 * 5 minutes. Over-reaching costs one larger query;
/// under-reaching silently seeds a short history, which is the failure this
/// module exists to remove.
fn window_ns(timeframe: contracts::spec::Timeframe) -> i64 {
    let minutes_per_bar = match timeframe {
        contracts::spec::Timeframe::M1 => 1,
        contracts::spec::Timeframe::M5 => 5,
        contracts::spec::Timeframe::M15 => 15,
        contracts::spec::Timeframe::H1 => 60,
        contracts::spec::Timeframe::D1 => 60 * 24,
    };
    // x8 covers the session/weekend duty cycle for equities and is harmless for
    // crypto, which trades continuously and simply gets more than it needs.
    SEED_BARS * minutes_per_bar * 8 * 60 * 1_000_000_000
}

/// A context for feeding the engine bars it must NOT trade on.
///
/// Replaying history is about indicator state, not about reconstructing what
/// the account looked like at each historical bar. No position, and equity
/// figures that cannot trip a kill switch — a replayed drawdown would halt the
/// strategy before it ever traded.
///
/// Shared with the live loop's stale-bar path (`driver::run_consumer_loop`),
/// which faces the identical problem from the other direction: a Kafka backlog
/// must warm the indicators without reaching the broker. Two copies of this
/// would be two chances to forget the kill-switch reasoning.
pub fn neutral_ctx() -> EvalCtx<'static> {
    let equity = rust_decimal::Decimal::from(1_000_000);
    EvalCtx {
        positions: &[],
        equity,
        day_start_equity: equity,
        peak_equity: equity,
        news: None,
        funding: None,
    }
}

/// Outcome of a seeding attempt, for logging and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seeded {
    pub raw_bars: usize,
    pub timeframe_bars: usize,
}

/// Fetch history for `symbol` and replay it through `engine`, discarding every
/// intent.
///
/// Failure is NOT fatal and is the reason this returns `Option`: a runner that
/// cannot reach the marketdata database should still start and trade once it
/// has warmed from the live feed, exactly as it did before. It is logged at
/// error because a silently cold engine is what this module exists to stop.
pub async fn seed_engine(
    engine: &mut StrategyEngine,
    symbol: &str,
    session: common::session::Session,
    timeframe: contracts::spec::Timeframe,
    now_ns: i64,
) -> Option<Seeded> {
    let cfg = marketdata_store::PgConfig::from_env();
    let pool = match marketdata_store::connect(&cfg).await {
        Ok(p) => p,
        Err(e) => {
            tracing::error!(error = %e, "warm-up: cannot reach marketdata; starting COLD");
            metrics::counter!("bot_warmup_failures_total").increment(1);
            return None;
        }
    };
    let from_ns = now_ns.saturating_sub(window_ns(timeframe));
    let raw =
        match marketdata_store::fetch_bars(&pool, symbol, "1m", None, session, from_ns, now_ns)
            .await
        {
            Ok(b) => b,
            Err(e) => {
                tracing::error!(error = %e, symbol, "warm-up: bar fetch failed; starting COLD");
                metrics::counter!("bot_warmup_failures_total").increment(1);
                return None;
            }
        };

    let rolled = spec_engine::timeframe::roll_up(&raw, timeframe);
    // The LAST bar is deliberately included: the live loop only ever sees bars
    // after this instant, so dropping it would leave a one-bar hole between
    // seeded history and the live feed.
    let seed: Vec<Bar> = rolled
        .iter()
        .rev()
        .take(SEED_BARS as usize)
        .rev()
        .copied()
        .collect();

    let ctx = neutral_ctx();
    for bar in &seed {
        // Intents DISCARDED. This is the whole safety property of warm-up.
        let _ = engine.on_bar(symbol, bar, &ctx);
    }

    metrics::counter!("bot_warmup_bars_total").increment(seed.len() as u64);
    Some(Seeded {
        raw_bars: raw.len(),
        timeframe_bars: seed.len(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::Timeframe;

    /// The seed window must be far longer than `SEED_BARS * bar_length`,
    /// because an equity session is 6.5h of a 24h day and closed at weekends.
    /// Sizing it naively would silently seed a fraction of the history asked
    /// for — the same class of quiet shortfall this module exists to remove.
    #[test]
    fn the_seed_window_allows_for_sessions_and_weekends() {
        let hours = |tf| window_ns(tf) as f64 / 3_600.0 / 1e9;
        // 600 five-minute bars is 50 hours of pure bar time; an equity session
        // delivers 6.5h a day, so 50h of bars needs ~8 trading days.
        assert!(
            hours(Timeframe::M5) > 50.0 * 6.0,
            "5m window {}h is too tight for session duty cycle",
            hours(Timeframe::M5)
        );
        // Strictly increasing in bar length — a 1h spec needs far more
        // calendar than a 1m one.
        assert!(hours(Timeframe::M1) < hours(Timeframe::M5));
        assert!(hours(Timeframe::M5) < hours(Timeframe::M15));
        assert!(hours(Timeframe::M15) < hours(Timeframe::H1));
        assert!(hours(Timeframe::H1) < hours(Timeframe::D1));
    }

    /// Warm-up feeds bars through `StrategyEngine::on_bar`, which RETURNS
    /// intents rather than acting on them, and this module drops them. The
    /// sink is never reachable from here — replaying history through the live
    /// dispatch path would place orders for trades that happened days ago.
    ///
    /// Asserted structurally: the future's OUTPUT is `Option<Seeded>`, a plain
    /// report, and `seed_engine` accepts no sink and no client to submit
    /// through. If a sink were ever threaded in, this stops compiling — which
    /// is the point, because the safety property is "there is no route", not
    /// "we remembered not to use it".
    #[tokio::test]
    async fn seeding_reports_rather_than_acting() {
        fn returns_only_a_report<F>(_: F)
        where
            F: std::future::Future<Output = Option<Seeded>>,
        {
        }
        let mut engine = None::<StrategyEngine>;
        if let Some(engine) = engine.as_mut() {
            returns_only_a_report(seed_engine(
                engine,
                "SOXS.US",
                common::session::Session::UsRegularHours,
                Timeframe::M5,
                0,
            ));
        }
    }
}
