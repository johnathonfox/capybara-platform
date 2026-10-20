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
//! Seeding reads the SAME `md_bars_1m` rows the gate's
//! `marketdata_store::fetch_bars` reads, through the SAME query and session
//! filter (`marketdata_store::for_each_bar`, streamed: `F-38`), so a warm
//! engine holds what the backtest held.
//!
//! **No order can escape.** History goes through `StrategyEngine::warm`, which
//! returns nothing and advances only indicator and cadence state; the sink is
//! never involved. (It used to go through `on_bar` with an empty context and
//! drop the intents, which kept orders out but corrupted position tracking and
//! DCA buy counters -- #84, #85.)

use std::collections::VecDeque;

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
    /// Minutes of the newest bucket handed to the live roller.
    pub open_minutes: usize,
    /// That bucket had ended by boot, so its decision is still owed (F-40).
    pub newest_ended: bool,
    /// The last seeded 1m bar; the live loop drops anything at or before it.
    pub through_ns: Option<i64>,
}

impl Seeded {
    /// The fetch worked but no complete bar reached the engine: nothing is
    /// stored for the window (an instrument whose history was never loaded,
    /// #255) or only the open bucket's minutes are. The engine is as cold as
    /// if the fetch had failed, so the runner must say so as loudly.
    pub fn is_cold(&self) -> bool {
        self.timeframe_bars == 0
    }
}

/// History split at the boundary the live feed takes over from (#87).
#[derive(Debug, Clone, PartialEq)]
pub struct SeedSplit {
    /// Timeframe buckets to warm the engine with, newest `SEED_BARS` of them:
    /// every stored bucket but the newest.
    pub complete: Vec<Bar>,
    /// The 1m bars of the newest stored bucket, oldest first. They belong to
    /// the live roller, which completes that bucket from the live minutes and
    /// hands it on when a later bucket's first minute arrives.
    pub open_minutes: Vec<Bar>,
    /// Whether that bucket had ended at `now`: it is complete, but its
    /// decision has not been taken (F-40).
    pub newest_ended: bool,
    /// The last stored 1m bar.
    pub through_ns: Option<i64>,
}

/// Split stored 1m history into buckets to warm the engine with and the
/// minutes of the newest bucket, which go to the live roller.
///
/// Seeding the open bucket as if complete made it reach the engine twice: once
/// here, partial, and again when the live roller rebuilt it from later minutes
/// with the wrong open, high and low (#87).
///
/// The newest bucket goes to the roller even when it has ENDED (F-40). Live, a
/// bucket is decided when the first minute of a later bucket arrives, so a
/// bucket with no later minute stored has not been decided yet. Warming it
/// skipped that decision for good: a daily runner restarted between one
/// session and the next lost the last session's bar.
pub fn split_seed(raw: &[Bar], timeframe: contracts::spec::Timeframe, now_ns: i64) -> SeedSplit {
    let mut seed = SeedBuilder::new(timeframe);
    for bar in raw {
        seed.push(*bar);
    }
    seed.finish(now_ns)
}

/// [`split_seed`] fed one 1m bar at a time, oldest first, holding only what
/// the split keeps: the newest `SEED_BARS` ended buckets, the bucket being
/// rolled, and that bucket's minutes (BACKLOG `F-38`).
///
/// The seed window is calendar time, not bars, and the paper host stores
/// three years of minutes. A daily spec's window reaches past all of them, so
/// holding them first, as a `Vec`, was most of a runner's 256 Mi.
/// `soxl-us-c48c` was OOM-killed on every boot until it was deactivated.
pub struct SeedBuilder {
    timeframe: contracts::spec::Timeframe,
    width: i64,
    roller: Roller,
    complete: VecDeque<Bar>,
    /// The bucket `roller` is building, and its minutes so far.
    bucket: Option<i64>,
    bucket_minutes: Vec<Bar>,
    through_ns: Option<i64>,
    raw: usize,
}

impl SeedBuilder {
    pub fn new(timeframe: contracts::spec::Timeframe) -> Self {
        Self {
            timeframe,
            width: spec_engine::timeframe::bucket_width_ns(timeframe),
            roller: Roller::new(timeframe),
            complete: VecDeque::with_capacity(SEED_BARS as usize),
            bucket: None,
            bucket_minutes: Vec::new(),
            through_ns: None,
            raw: 0,
        }
    }

    /// The next stored minute; they must arrive in time order, as
    /// `marketdata_store` yields them.
    pub fn push(&mut self, bar: Bar) {
        self.raw += 1;
        self.through_ns = Some(bar.ts_ns);
        if self.timeframe == contracts::spec::Timeframe::M1 {
            self.keep(bar);
            return;
        }
        let bucket = bar.ts_ns.div_euclid(self.width) * self.width;
        if self.bucket != Some(bucket) {
            self.bucket = Some(bucket);
            self.bucket_minutes.clear();
        }
        self.bucket_minutes.push(bar);
        if let Some(ended) = self.roller.push(bar) {
            self.keep(ended);
        }
    }

    /// How many minutes were pushed.
    pub fn raw_bars(&self) -> usize {
        self.raw
    }

    /// The split as of `now_ns`. The newest bucket's minutes go to the live
    /// roller, never the engine, whether it is still open (#87) or has ended
    /// (F-40). On 1m nothing is held: each minute is decided as it arrives.
    pub fn finish(self, now_ns: i64) -> SeedSplit {
        SeedSplit {
            complete: self.complete.into(),
            open_minutes: self.bucket_minutes,
            newest_ended: self.bucket.is_some_and(|b| b + self.width <= now_ns),
            through_ns: self.through_ns,
        }
    }

    fn keep(&mut self, bucket: Bar) {
        if self.complete.len() == SEED_BARS as usize {
            self.complete.pop_front();
        }
        self.complete.push_back(bucket);
    }
}

/// Give the newest bucket's minutes to the live roller. Nothing is emitted,
/// because every one of them falls in the same bucket.
pub fn hand_over(split: &SeedSplit, roller: &mut Roller) {
    for minute in &split.open_minutes {
        let _ = roller.push(*minute);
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
    // Streamed into the builder, never held whole (F-38): the window can
    // span years of minutes.
    let mut seed = SeedBuilder::new(timeframe);
    if let Err(e) =
        marketdata_store::for_each_bar(&pool, symbol, "1m", None, session, from_ns, now_ns, |bar| {
            seed.push(bar)
        })
        .await
    {
        tracing::error!(error = %e, symbol, "warm-up: bar fetch failed; starting COLD");
        metrics::counter!("bot_warmup_failures_total").increment(1);
        return None;
    }

    let raw_bars = seed.raw_bars();
    let split = seed.finish(now_ns);
    for bar in &split.complete {
        engine.warm(symbol, bar);
    }
    hand_over(&split, roller);
    let seed = &split.complete;

    metrics::counter!("bot_warmup_bars_total").increment(seed.len() as u64);
    Some(Seeded {
        raw_bars,
        timeframe_bars: seed.len(),
        open_minutes: split.open_minutes.len(),
        newest_ended: split.newest_ended,
        through_ns: split.through_ns,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::spec::Timeframe;

    fn seeded(raw_bars: usize, timeframe_bars: usize, open_minutes: usize) -> Seeded {
        Seeded {
            raw_bars,
            timeframe_bars,
            open_minutes,
            newest_ended: false,
            through_ns: None,
        }
    }

    /// #255: an empty window is a cold engine, not a seeded one, and so is a
    /// window holding only the open bucket's minutes.
    #[test]
    fn a_seed_with_no_complete_bar_is_cold() {
        assert!(seeded(0, 0, 0).is_cold(), "nothing stored");
        assert!(seeded(3, 0, 3).is_cold(), "only the open bucket");
        assert!(!seeded(600, 120, 0).is_cold());
    }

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
        assert!(!split.newest_ended);
        assert_eq!(split.through_ns, Some(16 * 60 * 1_000_000_000));
    }

    /// F-40. A bucket that has ENDED with no later minute stored has not been
    /// decided: live, it is decided when a later bucket's first minute
    /// arrives. It used to be warmed here as complete, so a daily runner
    /// restarted overnight never decided the last session's bar. It now goes
    /// to the roller like an open bucket, marked as ended.
    #[test]
    fn the_newest_bucket_goes_to_the_roller_even_when_it_has_ended() {
        let raw = [m(0, 1), m(14, 2), m(15, 3), m(29, 4)];
        let split = split_seed(&raw, Timeframe::M15, 40 * 60 * 1_000_000_000);
        assert_eq!(
            split.complete.len(),
            1,
            "[0,15) is followed by a stored minute"
        );
        assert_eq!(split.complete[0].close, rust_decimal::Decimal::from(2));
        assert_eq!(split.open_minutes, vec![m(15, 3), m(29, 4)]);
        assert!(split.newest_ended, "[15,30) ended at 30");
    }

    /// The same history read at the moment the bucket ends: ended at its
    /// boundary, open a nanosecond before it, and handed over either way.
    #[test]
    fn a_bucket_has_ended_from_its_boundary_on() {
        let raw = [m(15, 3), m(29, 4)];
        let at = |now_ns: i64| split_seed(&raw, Timeframe::M15, now_ns);
        let boundary = 30 * 60 * 1_000_000_000;
        assert!(at(boundary).newest_ended);
        assert!(!at(boundary - 1).newest_ended);
        assert_eq!(at(boundary).open_minutes, at(boundary - 1).open_minutes);
    }

    /// 1m is a pass-through: every stored minute is a closed bar.
    #[test]
    fn one_minute_bars_are_all_complete() {
        let raw = [m(0, 1), m(1, 2)];
        let split = split_seed(&raw, Timeframe::M1, 2 * 60 * 1_000_000_000);
        assert_eq!(split.complete.len(), 2);
        assert!(split.open_minutes.is_empty());
        assert!(!split.newest_ended);
    }

    #[test]
    fn empty_history_seeds_nothing() {
        let split = split_seed(&[], Timeframe::M15, 0);
        assert!(split.complete.is_empty() && split.open_minutes.is_empty());
        assert_eq!(split.through_ns, None);
    }

    /// F-38: a daily spec's window held every stored minute. The builder keeps
    /// the newest `SEED_BARS` days and the open day's minutes, however long
    /// the history it is fed.
    #[test]
    fn a_long_history_keeps_only_what_the_seed_needs() {
        const DAY: i64 = 24 * 60;
        let days = 2 * SEED_BARS;
        let now = (days * DAY + 10) * 60 * 1_000_000_000;
        let mut seed = SeedBuilder::new(Timeframe::D1);
        for minute in 0..days * DAY + 10 {
            if minute % 7 == 0 {
                seed.push(m(minute, minute));
            }
        }
        assert!(seed.complete.len() <= SEED_BARS as usize);
        assert!(seed.bucket_minutes.len() <= DAY as usize);
        let split = seed.finish(now);
        assert_eq!(split.complete.len(), SEED_BARS as usize);
        // The newest ended day is the one before the day still open at `now`.
        let last_day = split.complete.last().unwrap().ts_ns / (DAY * 60 * 1_000_000_000);
        assert_eq!(last_day, days - 1);
        let open_day = (days * DAY..days * DAY + 10).filter(|m| m % 7 == 0).count();
        assert_eq!(split.open_minutes.len(), open_day);
    }

    /// The slice algorithm over a whole slice, the pre-F-38 `split_seed` with
    /// F-40's newest-bucket rule: the oracle the streaming builder must match.
    fn reference_split(raw: &[Bar], timeframe: Timeframe, now_ns: i64) -> SeedSplit {
        let through_ns = raw.last().map(|b| b.ts_ns);
        let width = spec_engine::timeframe::bucket_width_ns(timeframe);
        let (open_from, newest_ended) = match (timeframe, raw.last()) {
            (Timeframe::M1, _) | (_, None) => (raw.len(), false),
            (_, Some(last)) => {
                let bucket = last.ts_ns.div_euclid(width) * width;
                let from = raw
                    .iter()
                    .position(|b| b.ts_ns.div_euclid(width) * width == bucket)
                    .unwrap_or(raw.len());
                (from, bucket + width <= now_ns)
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
            newest_ended,
            through_ns,
        }
    }

    proptest::proptest! {
        /// Streaming changes how much is held, never what is seeded: for any
        /// ascending run of minutes, any timeframe and any `now`, the builder's
        /// split is the slice algorithm's (principle 8: a warm engine holds
        /// what the backtest held).
        #[test]
        fn the_streamed_seed_is_the_sliced_seed(
            gaps in proptest::collection::vec(1i64..400, 0..2_500),
            closes in proptest::collection::vec(1i64..1_000, 2_500),
            tf in proptest::sample::select(vec![
                Timeframe::M1, Timeframe::M5, Timeframe::M15, Timeframe::H1, Timeframe::D1,
            ]),
            now_after in 0i64..3_000,
        ) {
            let mut minute = 0;
            let raw: Vec<Bar> = gaps
                .iter()
                .zip(&closes)
                .map(|(gap, close)| {
                    minute += gap;
                    m(minute, *close)
                })
                .collect();
            let now = (minute + now_after) * 60 * 1_000_000_000;
            proptest::prop_assert_eq!(split_seed(&raw, tf, now), reference_split(&raw, tf, now));
        }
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
