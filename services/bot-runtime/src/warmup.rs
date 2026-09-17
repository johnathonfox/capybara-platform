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
//! **No order can escape.** History goes through `StrategyEngine::warm`, which
//! returns nothing and advances only indicator and cadence state; the sink is
//! never involved. (It used to go through `on_bar` with an empty context and
//! drop the intents, which kept orders out but corrupted position tracking and
//! DCA buy counters -- #84, #85.)

use spec_engine::timeframe::Roller;
use spec_engine::{Bar, StrategyEngine};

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

/// Outcome of a seeding attempt, for logging and metrics.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Seeded {
    pub raw_bars: usize,
    pub timeframe_bars: usize,
    /// Minutes of the still-open bucket handed to the live roller.
    pub open_minutes: usize,
    /// The last seeded 1m bar; the live loop drops anything at or before it.
    pub through_ns: Option<i64>,
}

/// History split at the boundary the live feed takes over from (#87).
#[derive(Debug, Clone, PartialEq)]
pub struct SeedSplit {
    /// Timeframe buckets that have ENDED, newest `SEED_BARS` of them.
    pub complete: Vec<Bar>,
    /// The 1m bars of the bucket still open at `now`, oldest first. They belong
    /// to the live roller, which completes that bucket from the live minutes.
    pub open_minutes: Vec<Bar>,
    /// The last stored 1m bar.
    pub through_ns: Option<i64>,
}

/// Split stored 1m history into buckets to warm the engine with and the
/// minutes of the bucket that is still open.
///
/// Seeding the open bucket as if complete made it reach the engine twice: once
/// here, partial, and again when the live roller rebuilt it from later minutes
/// with the wrong open, high and low.
pub fn split_seed(raw: &[Bar], timeframe: contracts::spec::Timeframe, now_ns: i64) -> SeedSplit {
    let through_ns = raw.last().map(|b| b.ts_ns);
    let width = spec_engine::timeframe::bucket_width_ns(timeframe);
    let open_from = match (timeframe, raw.last()) {
        (contracts::spec::Timeframe::M1, _) | (_, None) => raw.len(),
        (_, Some(last)) => {
            let bucket = last.ts_ns.div_euclid(width) * width;
            if bucket + width > now_ns {
                raw.iter()
                    .position(|b| b.ts_ns.div_euclid(width) * width == bucket)
                    .unwrap_or(raw.len())
            } else {
                raw.len()
            }
        }
    };
    let rolled = spec_engine::timeframe::roll_up(&raw[..open_from], timeframe);
    let complete = rolled
        .iter()
        .rev()
        .take(SEED_BARS as usize)
        .rev()
        .copied()
        .collect();
    SeedSplit {
        complete,
        open_minutes: raw[open_from..].to_vec(),
        through_ns,
    }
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
    roller: &mut Roller,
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

    let split = split_seed(&raw, timeframe, now_ns);
    for bar in &split.complete {
        engine.warm(symbol, bar);
    }
    // The open bucket continues in the live roller; nothing is emitted, because
    // every one of these minutes falls in the same bucket.
    for minute in &split.open_minutes {
        let _ = roller.push(*minute);
    }
    let seed = &split.complete;

    metrics::counter!("bot_warmup_bars_total").increment(seed.len() as u64);
    Some(Seeded {
        raw_bars: raw.len(),
        timeframe_bars: seed.len(),
        open_minutes: split.open_minutes.len(),
        through_ns: split.through_ns,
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

    fn m(minute: i64, close: i64) -> Bar {
        let d = rust_decimal::Decimal::from(close);
        Bar {
            open: d,
            high: d,
            low: d,
            close: d,
            volume: rust_decimal::Decimal::ONE,
            ts_ns: minute * 60 * 1_000_000_000,
        }
    }

    /// #87. The last rolled bucket used to be seeded even while it was still
    /// open, and the live roller then built the SAME bucket again from the
    /// minutes after it -- a duplicate, with the wrong open/high/low, fed to
    /// the indicators on every restart. The open bucket's minutes now go to the
    /// live roller instead, so it completes exactly once.
    #[test]
    fn the_still_open_bucket_is_handed_to_the_roller_not_the_engine() {
        // 15m buckets: [0,15) complete, [15,30) open at minute 17.
        let raw = [m(0, 1), m(14, 2), m(15, 3), m(16, 4)];
        let split = split_seed(&raw, Timeframe::M15, 17 * 60 * 1_000_000_000);
        assert_eq!(split.complete.len(), 1);
        assert_eq!(split.complete[0].close, rust_decimal::Decimal::from(2));
        assert_eq!(split.open_minutes.len(), 2);
        assert_eq!(split.through_ns, Some(16 * 60 * 1_000_000_000));
    }

    /// A bucket that has ENDED (the market closed, or no minute arrived since)
    /// is complete even though no later bar closed it.
    #[test]
    fn an_ended_bucket_is_complete() {
        let raw = [m(0, 1), m(14, 2)];
        let split = split_seed(&raw, Timeframe::M15, 40 * 60 * 1_000_000_000);
        assert_eq!(split.complete.len(), 1);
        assert!(split.open_minutes.is_empty());
    }

    /// 1m is a pass-through: every stored minute is a closed bar.
    #[test]
    fn one_minute_bars_are_all_complete() {
        let raw = [m(0, 1), m(1, 2)];
        let split = split_seed(&raw, Timeframe::M1, 2 * 60 * 1_000_000_000);
        assert_eq!(split.complete.len(), 2);
        assert!(split.open_minutes.is_empty());
    }

    #[test]
    fn empty_history_seeds_nothing() {
        let split = split_seed(&[], Timeframe::M15, 0);
        assert!(split.complete.is_empty() && split.open_minutes.is_empty());
        assert_eq!(split.through_ns, None);
    }

    /// Warm-up feeds bars through `StrategyEngine::warm`, which returns
    /// nothing. The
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
        let mut roller = Roller::new(Timeframe::M5);
        if let Some(engine) = engine.as_mut() {
            returns_only_a_report(seed_engine(
                engine,
                &mut roller,
                "SOXS.US",
                common::session::Session::UsRegularHours,
                Timeframe::M5,
                0,
            ));
        }
    }
}
