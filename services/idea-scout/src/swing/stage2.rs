//! Stage 2: each shortlisted symbol's daily bars and the corporate actions.
//!
//! Two pure rule sets, before any setup is looked for:
//!
//! - [`bar_rules`], on one symbol's daily bars (`IDEA_BARS_LOOKBACK` of
//!   them, oldest first, so its ATR(14) is the gate's): in order,
//!   `insufficient_history`, `avg_volume_below_floor`, `too_volatile`,
//!   `move_too_extended_atr`, `run_too_extended`, `volume_frenzy`,
//!   `pinned_after_gap`; the first failure is the drop reason.
//! - [`corporate_action_rule`], on the symbol's corporate actions from one
//!   query per scan ([`ca_query_window`], indexed by
//!   [`CorporateActionIndex`]): `corporate_action` for an action dated in
//!   the lookback up to the session, else `pending_corporate_action` for one
//!   dated in the lookahead after it. A fund reorganization (a merger whose
//!   acquirer is its own acquiree) never counts (operator, 2026-10-23).
//!
//! The rule definitions the design leaves loose are `swing_v1`'s (the
//! slice-2 plan, item 8); the constants below are part of that version, and
//! a change to them is `swing_v2`. The operating thresholds are
//! [`SwingConfig`]'s knobs.

use std::collections::BTreeMap;

use chrono::{Duration, NaiveDate};
use rust_decimal::Decimal;
use rust_decimal_macros::dec;

use context_sources::{CorporateAction, CorporateActionKind, DailyBar};
use contracts::idea_ops::drop_reason;

use crate::config::SwingConfig;
use crate::filters;
use crate::screener;
use crate::universe::change_pct;

/// `pinned_after_gap` (`swing_v1`): the gap must be among the last this
/// many bars.
pub const PIN_GAP_WITHIN_BARS: usize = 30;

/// `pinned_after_gap` (`swing_v1`): the pinned sessions' closes lie within
/// this many percent of their lowest.
pub const PIN_CLOSE_BAND_PCT: Decimal = dec!(2);

/// `run_too_extended` (`swing_v1`): the run is measured over this many
/// sessions.
pub const RUN_SESSIONS: usize = 20;

/// The corporate-actions query reaches this many days before the lookback
/// (`swing_v1`, the design's widening). The endpoint selects by processing
/// date, which slice 0 measured up to a day before an action's own date.
pub const CA_QUERY_LEAD_DAYS: i64 = 7;

/// The query reaches this many days past the lookahead (`swing_v1`, the
/// design's widening): slice 0 measured processing up to 22 days after an
/// action's own date (HPTO's cash merger).
pub const CA_QUERY_LAG_DAYS: i64 = 30;

/// What the bar rules measured on a symbol that passed them, for its
/// `rank_facts`. Percentages are in percent (`2.5` is 2.5%).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BarFacts {
    /// ATR(14), Wilder, over every bar given (`screener::atr_14`, the gate's
    /// ATR when given the same `IDEA_BARS_LOOKBACK` bars).
    pub atr14: Decimal,
    /// `atr14` as a percent of the last close (`screener::atr_14_pct`).
    pub atr_pct: Decimal,
    /// The last session's close-to-close move in ATRs, signed (negative on
    /// a down day), against the ATR(14) of the bars before it: the move does
    /// not inflate its own yardstick.
    pub move_atr: Decimal,
    /// The return over the last [`RUN_SESSIONS`] sessions, close to close,
    /// in percent, signed.
    pub run_20d_pct: Decimal,
    /// The last session's volume over the mean of the 20 before it
    /// (`screener::volume_ratio_20`); `None` when those had no volume.
    pub volume_ratio_20: Option<Decimal>,
}

/// The bar rules on one symbol's daily bars, oldest first. In order, the
/// first failure is the drop reason:
///
/// - `insufficient_history`: fewer than `screener::MIN_BARS_FOR_SIGNALS`
///   (55) bars;
/// - `avg_volume_below_floor`: the mean volume of the last 20 bars,
///   today's included, below `cfg.min_avg_volume_20d`
///   (`filters::volume_floor`, the movers funnel's rule);
/// - `too_volatile`: ATR(14) above `cfg.max_atr_pct` percent of the close;
/// - `move_too_extended_atr`: `|close_n - close_n-1| / ATR14(bars[..n-1])`
///   above `cfg.max_move_atr`;
/// - `run_too_extended`: `|close_n / close_n-20 - 1| x 100` above
///   `cfg.max_run_20d_pct` (a 20-session collapse is as extended as a run);
/// - `volume_frenzy`: the volume ratio above `cfg.max_volume_ratio_20` (no
///   ratio, no frenzy);
/// - `pinned_after_gap`: [`pinned_after_gap`].
///
/// Every threshold is exclusive: a value equal to its threshold passes.
pub fn bar_rules(bars: &[DailyBar], cfg: &SwingConfig) -> Result<BarFacts, &'static str> {
    let n = bars.len();
    if n < screener::MIN_BARS_FOR_SIGNALS {
        return Err(drop_reason::INSUFFICIENT_HISTORY);
    }
    filters::volume_floor(bars, cfg.min_avg_volume_20d)?;

    // With 55 bars, each always computes for a source's bars (positive
    // prices); a bar that defeats one cannot be read either.
    let unreadable = drop_reason::INSUFFICIENT_HISTORY;
    let atr14 = screener::atr_14(bars).ok_or(unreadable)?;
    let atr_pct = screener::atr_14_pct(bars).ok_or(unreadable)?;
    if atr_pct > cfg.max_atr_pct {
        return Err(drop_reason::TOO_VOLATILE);
    }

    let (last, before) = (&bars[n - 1], &bars[n - 2]);
    let prior_atr = screener::atr_14(&bars[..n - 1]).ok_or(unreadable)?;
    let step = last.close - before.close;
    let move_atr = match step.checked_div(prior_atr) {
        Some(m) => m,
        // A zero ATR (no range in 15 sessions): no move is 0 ATRs, and any
        // move is more than any number of them.
        None if step.is_zero() => Decimal::ZERO,
        None => return Err(drop_reason::MOVE_TOO_EXTENDED_ATR),
    };
    if move_atr.abs() > cfg.max_move_atr {
        return Err(drop_reason::MOVE_TOO_EXTENDED_ATR);
    }

    let run_20d_pct = change_pct(last.close, bars[n - 1 - RUN_SESSIONS].close).ok_or(unreadable)?;
    if run_20d_pct.abs() > cfg.max_run_20d_pct {
        return Err(drop_reason::RUN_TOO_EXTENDED);
    }

    let volume_ratio_20 = screener::volume_ratio_20(bars);
    if volume_ratio_20.is_some_and(|r| r > cfg.max_volume_ratio_20) {
        return Err(drop_reason::VOLUME_FRENZY);
    }

    if pinned_after_gap(bars, cfg) {
        return Err(drop_reason::PINNED_AFTER_GAP);
    }

    Ok(BarFacts {
        atr14,
        atr_pct,
        move_atr,
        run_20d_pct,
        volume_ratio_20,
    })
}

/// A session whose range, high less low, is at most `cfg.pin_range_pct`
/// percent of its close.
fn narrow(b: &DailyBar, cfg: &SwingConfig) -> bool {
    b.close > Decimal::ZERO && (b.high - b.low) / b.close * dec!(100) <= cfg.pin_range_pct
}

/// The shape of an announced, not-yet-effective cash takeover, which the
/// corporate-actions feed lists only once processed (`swing_v1`):
///
/// - among the last [`PIN_GAP_WITHIN_BARS`] bars there is a bar `g` whose
///   close moved at least `cfg.pin_gap_pct` percent from the close before
///   it, either way;
/// - after `g`, the trailing run of consecutive sessions ending at the last
///   bar, each [`narrow`] (range at most `cfg.pin_range_pct` percent of its
///   close), is at least `cfg.pin_min_sessions` long;
/// - and that run's closes lie within [`PIN_CLOSE_BAND_PCT`] percent of
///   their lowest (`(max - min) / min x 100`).
///
/// The run need not start the session after the gap. Every bound is
/// inclusive.
pub fn pinned_after_gap(bars: &[DailyBar], cfg: &SwingConfig) -> bool {
    let n = bars.len();
    if n < 2 {
        return false;
    }
    let run_start = n - bars.iter().rev().take_while(|b| narrow(b, cfg)).count();
    let first_candidate = n.saturating_sub(PIN_GAP_WITHIN_BARS).max(1);
    (first_candidate..n).any(|g| {
        let gapped = change_pct(bars[g].close, bars[g - 1].close)
            .is_some_and(|pct| pct.abs() >= cfg.pin_gap_pct);
        if !gapped {
            return false;
        }
        let run = &bars[run_start.max(g + 1)..];
        if run.len() < cfg.pin_min_sessions {
            return false;
        }
        let closes = run.iter().map(|b| b.close);
        let (Some(low), Some(high)) = (closes.clone().min(), closes.max()) else {
            return false;
        };
        low > Decimal::ZERO && (high - low) / low * dec!(100) <= PIN_CLOSE_BAND_PCT
    })
}

/// The processing-date window to ask the corporate-actions endpoint for, on
/// `session` (both ends inclusive): the action-date window
/// `[session - lookback, session + lookahead]`, widened by
/// [`CA_QUERY_LEAD_DAYS`] before and [`CA_QUERY_LAG_DAYS`] after, since the
/// endpoint selects by processing date and processing can trail or lead an
/// action's own date. With the defaults that is `[S - 37, S + 50]`.
pub fn ca_query_window(session: NaiveDate, cfg: &SwingConfig) -> (NaiveDate, NaiveDate) {
    (
        shift(
            session,
            cfg.ca_lookback_days
                .saturating_add(CA_QUERY_LEAD_DAYS)
                .saturating_neg(),
        ),
        shift(
            session,
            cfg.ca_lookahead_days.saturating_add(CA_QUERY_LAG_DAYS),
        ),
    )
}

/// `day` moved by `days`, saturating at the calendar's ends.
pub(crate) fn shift(day: NaiveDate, days: i64) -> NaiveDate {
    let moved = Duration::try_days(days).and_then(|d| day.checked_add_signed(d));
    moved.unwrap_or(if days < 0 {
        NaiveDate::MIN
    } else {
        NaiveDate::MAX
    })
}

/// A merger whose acquirer is one of the symbols it names (its acquiree): a
/// fund reorganization (DCOR into DCOR, DFAC into DFAC, ... in slice 0's
/// capture), which is skipped so a reorganized fund is not excluded for 30
/// days (operator, 2026-10-23; the design's open decision 4). A merger with
/// another acquirer, or none, is a takeover and counts.
pub fn is_reorganization(a: &CorporateAction) -> bool {
    use CorporateActionKind as K;
    matches!(
        a.kind,
        K::CashMerger | K::StockMerger | K::StockAndCashMerger
    ) && a
        .acquirer
        .as_deref()
        .is_some_and(|acquirer| a.symbols.iter().any(|s| s == acquirer))
}

/// The scan's one corporate-actions answer, by symbol. Built once per scan:
/// every action is filed under each symbol it names, a fund reorganization
/// ([`is_reorganization`]) under none.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CorporateActionIndex {
    by_symbol: BTreeMap<String, Vec<CorporateAction>>,
}

/// The order the mapping sorts actions in (`map_corporate_actions`).
fn action_key(a: &CorporateAction) -> (NaiveDate, CorporateActionKind, &[String], &str) {
    (a.date, a.kind, &a.symbols, &a.id)
}

impl CorporateActionIndex {
    /// Files `actions` (the feed's answer for [`ca_query_window`]) by symbol,
    /// skipping reorganizations. Each symbol's list is sorted by date, kind,
    /// symbols and id, with an action the feed repeated kept once, so the
    /// index does not depend on the feed's order.
    pub fn new(actions: &[CorporateAction]) -> Self {
        let mut by_symbol: BTreeMap<String, Vec<CorporateAction>> = BTreeMap::new();
        for a in actions.iter().filter(|a| !is_reorganization(a)) {
            for symbol in &a.symbols {
                by_symbol.entry(symbol.clone()).or_default().push(a.clone());
            }
        }
        for list in by_symbol.values_mut() {
            list.sort_by(|a, b| action_key(a).cmp(&action_key(b)));
            list.dedup();
        }
        Self { by_symbol }
    }

    /// The actions naming `symbol`, sorted; empty when none does.
    pub fn for_symbol(&self, symbol: &str) -> &[CorporateAction] {
        self.by_symbol.get(symbol).map_or(&[], Vec::as_slice)
    }
}

/// The corporate-action rule on one symbol's actions
/// ([`CorporateActionIndex::for_symbol`]) for `session`, by each action's
/// own date ([`CorporateAction::date`]):
///
/// - `corporate_action` when one is dated in
///   `[session - cfg.ca_lookback_days, session]`;
/// - else `pending_corporate_action` when one is dated in
///   `(session, session + cfg.ca_lookahead_days]` (empty at a lookahead of
///   0).
///
/// A fund reorganization never counts, whether or not the index already
/// left it out.
pub fn corporate_action_rule(
    actions: &[CorporateAction],
    session: NaiveDate,
    cfg: &SwingConfig,
) -> Result<(), &'static str> {
    let back = shift(session, cfg.ca_lookback_days.saturating_neg());
    let ahead = shift(session, cfg.ca_lookahead_days);
    let counted = || actions.iter().filter(|a| !is_reorganization(a));
    if counted().any(|a| back <= a.date && a.date <= session) {
        return Err(drop_reason::CORPORATE_ACTION);
    }
    if counted().any(|a| session < a.date && a.date <= ahead) {
        return Err(drop_reason::PENDING_CORPORATE_ACTION);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use context_sources::fixtures as fx;
    use rust_decimal::MathematicalOps;

    const VOL: Decimal = dec!(2000000);

    fn cfg() -> SwingConfig {
        SwingConfig::defaults()
    }

    fn d(y: i32, m: u32, day: u32) -> NaiveDate {
        NaiveDate::from_ymd_opt(y, m, day).unwrap()
    }

    /// Synthetic session `i` (built in code, not a wire frame): opens and
    /// closes at `close`, `range` wide around it.
    fn b(i: usize, close: Decimal, range: Decimal, volume: Decimal) -> DailyBar {
        DailyBar {
            symbol: "X".into(),
            session: d(2026, 6, 1) + chrono::Days::new(i as u64),
            open: close,
            high: close + range / dec!(2),
            low: close - range / dec!(2),
            close,
            volume,
            vwap: None,
            trades: None,
        }
    }

    /// `n` flat sessions at $50, each $1 wide (ATR 1, 2% of price; not
    /// narrow), 2M shares a day: passes every bar rule.
    fn flat(n: usize) -> Vec<DailyBar> {
        (0..n).map(|i| b(i, dec!(50), dec!(1), VOL)).collect()
    }

    /// Bars `from..80` appended after `base`, at `close(i)`, `range` wide.
    fn then(
        mut base: Vec<DailyBar>,
        close: impl Fn(usize) -> Decimal,
        range: Decimal,
    ) -> Vec<DailyBar> {
        let from = base.len();
        base.extend((from..80).map(|i| b(i, close(i), range, VOL)));
        base
    }

    /// An announced cash takeover: 60 flat sessions at $50, a +20% close on
    /// a narrow gap day, then 19 sessions pinned at $59.90 to $60.10, each
    /// $0.40 wide.
    fn takeover_pin() -> Vec<DailyBar> {
        let mut bars = flat(60);
        bars.push(b(60, dec!(60), dec!(0.6), VOL));
        let pin = [dec!(59.9), dec!(60), dec!(60.1)];
        then(bars, |i| pin[i % 3], dec!(0.4))
    }

    #[test]
    fn a_quiet_series_passes_with_its_facts() {
        let bars = flat(80);
        let facts = bar_rules(&bars, &cfg()).unwrap();
        assert_eq!(
            facts,
            BarFacts {
                atr14: dec!(1),
                atr_pct: dec!(2),
                move_atr: dec!(0),
                run_20d_pct: dec!(0),
                volume_ratio_20: Some(dec!(1)),
            }
        );
        assert_eq!(Some(facts.atr14), screener::atr_14(&bars));
    }

    #[test]
    fn insufficient_history_below_55_bars() {
        assert_eq!(
            bar_rules(&flat(54), &cfg()),
            Err(drop_reason::INSUFFICIENT_HISTORY)
        );
        assert!(bar_rules(&flat(55), &cfg()).is_ok());
        assert_eq!(
            bar_rules(&[], &cfg()),
            Err(drop_reason::INSUFFICIENT_HISTORY)
        );
        // It comes before everything: a pin cut to 54 bars is short first.
        let pin = takeover_pin();
        assert_eq!(
            bar_rules(&pin[pin.len() - 54..], &cfg()),
            Err(drop_reason::INSUFFICIENT_HISTORY)
        );
    }

    /// The mean of the last 20 sessions, today's included.
    #[test]
    fn avg_volume_floor_at_inside_and_outside() {
        let mut c = cfg();
        c.min_avg_volume_20d = dec!(2000000);
        let mut bars = flat(80);
        assert!(bar_rules(&bars, &c).is_ok(), "at the floor");
        c.min_avg_volume_20d = dec!(2000000.01);
        assert_eq!(
            bar_rules(&bars, &c),
            Err(drop_reason::AVG_VOLUME_BELOW_FLOOR)
        );
        c.min_avg_volume_20d = dec!(1999999.99);
        assert!(bar_rules(&bars, &c).is_ok());

        // Only the last 20 count, and today is one of them.
        c.min_avg_volume_20d = dec!(2000000);
        for bar in &mut bars[..60] {
            bar.volume = Decimal::ZERO;
        }
        // The quiet history now has no volume, so no ratio: no frenzy.
        assert!(bar_rules(&bars, &c).is_ok());
        bars[79].volume = dec!(1000000);
        assert_eq!(
            bar_rules(&bars, &c),
            Err(drop_reason::AVG_VOLUME_BELOW_FLOOR)
        );
        // At the default floor (1M), the default series is far above it.
        assert!(bar_rules(&flat(80), &cfg()).is_ok());
    }

    #[test]
    fn too_volatile_at_inside_and_outside() {
        // $6 wide at $50: 12% of price.
        let wild: Vec<DailyBar> = (0..80).map(|i| b(i, dec!(50), dec!(6), VOL)).collect();
        assert_eq!(bar_rules(&wild, &cfg()), Err(drop_reason::TOO_VOLATILE));

        let mut c = cfg();
        c.max_atr_pct = dec!(12);
        assert!(bar_rules(&wild, &c).is_ok(), "at the threshold");
        c.max_atr_pct = dec!(11.9999);
        assert_eq!(bar_rules(&wild, &c), Err(drop_reason::TOO_VOLATILE));
        c.max_atr_pct = dec!(12.0001);
        assert_eq!(bar_rules(&wild, &c).unwrap().atr_pct, dec!(12));
    }

    /// A last close `jump` above a flat $50 (ATR 1), its own bar $1 wide.
    fn jumped(jump: Decimal) -> Vec<DailyBar> {
        then(flat(79), |_| dec!(50) + jump, dec!(1))
    }

    #[test]
    fn move_too_extended_atr_at_inside_and_outside() {
        let facts = bar_rules(&jumped(dec!(3)), &cfg()).unwrap();
        assert_eq!(facts.move_atr, dec!(3), "at the threshold");
        assert!(bar_rules(&jumped(dec!(2.99)), &cfg()).is_ok());
        assert_eq!(
            bar_rules(&jumped(dec!(3.01)), &cfg()),
            Err(drop_reason::MOVE_TOO_EXTENDED_ATR)
        );
        // Down as well as up; signed in the facts.
        let facts = bar_rules(&jumped(dec!(-3)), &cfg()).unwrap();
        assert_eq!(facts.move_atr, dec!(-3));
        assert_eq!(
            bar_rules(&jumped(dec!(-3.01)), &cfg()),
            Err(drop_reason::MOVE_TOO_EXTENDED_ATR)
        );
    }

    /// The move is measured against the ATR before it: the jump's own true
    /// range would inflate the yardstick and let a 3.2-ATR move read as
    /// about 2.7.
    #[test]
    fn the_move_does_not_inflate_its_own_atr() {
        let bars = jumped(dec!(3.2));
        let own = screener::atr_14(&bars).unwrap();
        assert!(dec!(3.2) / own < dec!(3), "with its own ATR it would pass");
        assert_eq!(
            bar_rules(&bars, &cfg()),
            Err(drop_reason::MOVE_TOO_EXTENDED_ATR)
        );
    }

    /// 20 sessions rising (or falling) by `step` from a flat $50.
    fn ramp(step: Decimal) -> Vec<DailyBar> {
        then(
            flat(60),
            |i| dec!(50) + step * Decimal::from(i - 59),
            dec!(1),
        )
    }

    #[test]
    fn run_too_extended_at_inside_and_outside() {
        // +$1.25 a session for 20: exactly +50%.
        let facts = bar_rules(&ramp(dec!(1.25)), &cfg()).unwrap();
        assert_eq!(facts.run_20d_pct, dec!(50), "at the threshold");
        assert!(bar_rules(&ramp(dec!(1.2499)), &cfg()).is_ok());
        assert_eq!(
            bar_rules(&ramp(dec!(1.2501)), &cfg()),
            Err(drop_reason::RUN_TOO_EXTENDED)
        );
    }

    /// A 20-session collapse is as extended as a run; the facts keep the
    /// sign.
    #[test]
    fn a_collapse_is_extended_too() {
        let mut c = cfg();
        c.max_run_20d_pct = dec!(40);
        // -$1 a session for 20: -40%.
        let facts = bar_rules(&ramp(dec!(-1)), &c).unwrap();
        assert_eq!(facts.run_20d_pct, dec!(-40));
        assert_eq!(
            bar_rules(&ramp(dec!(-1.0001)), &c),
            Err(drop_reason::RUN_TOO_EXTENDED)
        );
    }

    #[test]
    fn volume_frenzy_at_inside_and_outside() {
        let frenzied = |volume: Decimal| {
            let mut bars = flat(80);
            bars[79].volume = volume;
            bars
        };
        // 5x the 20 sessions before it (today excluded from the mean).
        let facts = bar_rules(&frenzied(dec!(10000000)), &cfg()).unwrap();
        assert_eq!(facts.volume_ratio_20, Some(dec!(5)), "at the threshold");
        assert!(bar_rules(&frenzied(dec!(9999999)), &cfg()).is_ok());
        assert_eq!(
            bar_rules(&frenzied(dec!(10000001)), &cfg()),
            Err(drop_reason::VOLUME_FRENZY)
        );
    }

    #[test]
    fn a_takeover_pin_is_pinned_after_gap() {
        let pin = takeover_pin();
        assert!(pinned_after_gap(&pin, &cfg()));
        assert_eq!(bar_rules(&pin, &cfg()), Err(drop_reason::PINNED_AFTER_GAP));
        // Down as well as up: a -20% gap, then pinned.
        let mut down = flat(60);
        down.push(b(60, dec!(40), dec!(0.4), VOL));
        let down = then(down, |i| [dec!(39.9), dec!(40)][i % 2], dec!(0.4));
        assert_eq!(bar_rules(&down, &cfg()), Err(drop_reason::PINNED_AFTER_GAP));
    }

    /// One step away from the pin, each breaks it.
    #[test]
    fn a_pin_broken_by_one_step_is_not_pinned() {
        // A wide session two before the last: a narrow run of 2 < 3.
        let mut wide = takeover_pin();
        wide[77] = b(77, dec!(60), dec!(1.2), VOL);
        assert!(!pinned_after_gap(&wide, &cfg()));
        assert!(bar_rules(&wide, &cfg()).is_ok());
        // The last session wide: no run at all.
        let mut last_wide = takeover_pin();
        last_wide[79] = b(79, dec!(60), dec!(1.2), VOL);
        assert!(bar_rules(&last_wide, &cfg()).is_ok());

        // Closes drifting $0.10 a session after an 18% gap: a 3% band.
        let mut drift = flat(60);
        drift.push(b(60, dec!(59), dec!(0.4), VOL));
        let drift = then(
            drift,
            |i| dec!(59) + dec!(0.1) * Decimal::from(i - 60),
            dec!(0.4),
        );
        let band = (drift[79].close - drift[61].close) / drift[61].close * dec!(100);
        assert!(band > dec!(3) && band < dec!(3.1), "{band}");
        assert!(bar_rules(&drift, &cfg()).is_ok());

        // The gap 31 bars back: outside the window. 30 back: inside.
        let gap_at = |g: usize| {
            let mut bars = flat(g);
            bars.push(b(g, dec!(60), dec!(0.6), VOL));
            then(
                bars,
                |i| [dec!(59.9), dec!(60), dec!(60.1)][i % 3],
                dec!(0.4),
            )
        };
        let back31 = gap_at(80 - 31);
        assert_eq!(back31.len(), 80);
        assert!(bar_rules(&back31, &cfg()).is_ok());
        assert_eq!(
            bar_rules(&gap_at(80 - 30), &cfg()),
            Err(drop_reason::PINNED_AFTER_GAP)
        );
    }

    /// Each pin bound is inclusive.
    #[test]
    fn the_pin_bounds_are_inclusive() {
        // A gap of exactly 15% (50 to 57.50) pins; just under does not.
        let gap = |close: Decimal| {
            let mut bars = flat(60);
            bars.push(b(60, close, dec!(0.4), VOL));
            then(bars, |_| close, dec!(0.4))
        };
        assert!(pinned_after_gap(&gap(dec!(57.5)), &cfg()));
        assert!(!pinned_after_gap(&gap(dec!(57.49)), &cfg()));

        // A session exactly 1.5% wide (0.90 at $60) is narrow; 0.91 is not.
        let mut edge = takeover_pin();
        edge[78] = b(78, dec!(60), dec!(0.9), VOL);
        assert!(pinned_after_gap(&edge, &cfg()));
        edge[78] = b(78, dec!(60), dec!(0.91), VOL);
        assert!(!pinned_after_gap(&edge, &cfg()), "a run of 1");

        // Closes exactly 2% apart (60 to 61.20) are in the band.
        let band = |last: Decimal| {
            let mut bars = flat(60);
            bars.push(b(60, dec!(60), dec!(0.4), VOL));
            let mut bars = then(bars, |_| dec!(60), dec!(0.4));
            bars[79] = b(79, last, dec!(0.4), VOL);
            bars
        };
        assert!(pinned_after_gap(&band(dec!(61.2)), &cfg()));
        assert!(!pinned_after_gap(&band(dec!(61.21)), &cfg()));

        // Exactly `pin_min_sessions` narrow sessions pin; one fewer not.
        let mut c = cfg();
        c.pin_min_sessions = 19;
        assert!(pinned_after_gap(&takeover_pin(), &c));
        c.pin_min_sessions = 20;
        assert!(!pinned_after_gap(&takeover_pin(), &c));
    }

    /// The pin's gap and range knobs are read: each set away from its
    /// default, on a series that pins on one side of it and not the other.
    #[test]
    fn the_pin_gap_and_range_are_the_configs() {
        // The +20% takeover gap pins at the default 15% and at 20%, not at
        // 25%.
        let pin = takeover_pin();
        assert!(pinned_after_gap(&pin, &cfg()));
        let mut c = cfg();
        c.pin_gap_pct = dec!(25);
        assert!(!pinned_after_gap(&pin, &c));
        c.pin_gap_pct = dec!(20);
        assert!(pinned_after_gap(&pin, &c));
        // A +10% gap, then pinned at $55: not at the default, but at 8%.
        let mut ten = flat(60);
        ten.push(b(60, dec!(55), dec!(0.4), VOL));
        let ten = then(ten, |_| dec!(55), dec!(0.4));
        assert!(!pinned_after_gap(&ten, &cfg()));
        let mut c = cfg();
        c.pin_gap_pct = dec!(8);
        assert!(pinned_after_gap(&ten, &c));

        // The takeover's $0.40-wide sessions near $60 are about 0.67%
        // wide: narrow at the default 1.5% and at 0.7%, not at 0.6%.
        let mut c = cfg();
        c.pin_range_pct = dec!(0.6);
        assert!(!pinned_after_gap(&pin, &c));
        c.pin_range_pct = dec!(0.7);
        assert!(pinned_after_gap(&pin, &c));
        // The same pin $1.08 wide (about 1.8%): not narrow at the default,
        // narrow at 1.9% (where the $1-wide sessions at $50, 2%, are not).
        let mut wide = flat(60);
        wide.push(b(60, dec!(60), dec!(1.08), VOL));
        let pin_closes = [dec!(59.9), dec!(60), dec!(60.1)];
        let wide = then(wide, |i| pin_closes[i % 3], dec!(1.08));
        assert!(!pinned_after_gap(&wide, &cfg()));
        let mut c = cfg();
        c.pin_range_pct = dec!(1.9);
        assert!(pinned_after_gap(&wide, &c));
    }

    /// A series failing rules 2 to 6 at once drops for each in turn as the
    /// one before is relaxed: the first failure is the reason.
    #[test]
    fn the_first_failing_bar_rule_is_the_reason() {
        // $8 wide at $50 (16%), 100k shares; then +60% on 6x the volume.
        let mut bars: Vec<DailyBar> = (0..79)
            .map(|i| b(i, dec!(50), dec!(8), dec!(100000)))
            .collect();
        bars.push(b(79, dec!(80), dec!(8), dec!(600000)));

        let mut c = cfg();
        let mut order = Vec::new();
        loop {
            match bar_rules(&bars, &c) {
                Ok(_) => break,
                Err(reason) => {
                    order.push(reason);
                    match reason {
                        drop_reason::AVG_VOLUME_BELOW_FLOOR => c.min_avg_volume_20d = dec!(1),
                        drop_reason::TOO_VOLATILE => c.max_atr_pct = dec!(100),
                        drop_reason::MOVE_TOO_EXTENDED_ATR => c.max_move_atr = dec!(100),
                        drop_reason::RUN_TOO_EXTENDED => c.max_run_20d_pct = dec!(100),
                        drop_reason::VOLUME_FRENZY => c.max_volume_ratio_20 = dec!(100),
                        other => panic!("unexpected {other}"),
                    }
                }
            }
        }
        assert_eq!(
            order,
            [
                drop_reason::AVG_VOLUME_BELOW_FLOOR,
                drop_reason::TOO_VOLATILE,
                drop_reason::MOVE_TOO_EXTENDED_ATR,
                drop_reason::RUN_TOO_EXTENDED,
                drop_reason::VOLUME_FRENZY,
            ]
        );

        // A pin on a frenzied last session is a frenzy first.
        let mut pin = takeover_pin();
        pin[79].volume = dec!(20000000);
        assert_eq!(bar_rules(&pin, &cfg()), Err(drop_reason::VOLUME_FRENZY));
        let mut c = cfg();
        c.max_volume_ratio_20 = dec!(100);
        assert_eq!(bar_rules(&pin, &c), Err(drop_reason::PINNED_AFTER_GAP));
    }

    /// On the captured multi-symbol bars (split-adjusted, which a spin-off
    /// is not): CTVA's spin-off day reads as a one-day fall from $77.65 to
    /// $12.57, and that one true range alone keeps ATR(14) above 10% of the
    /// price on every captured session after it (Wilder keeps (13/14)^k of
    /// it k sessions on), so the bar rules drop CTVA as too volatile before
    /// the corporate-action rule is reached.
    #[test]
    fn ctva_after_its_spin_off_is_too_volatile_on_the_captured_bars() {
        let spin_day = d(2026, 10, 1);
        let last = fx::multi_daily_bars(80, d(2026, 10, 22));
        let sessions: Vec<NaiveDate> = last["CTVA"]
            .iter()
            .map(|b| b.session)
            .filter(|s| *s >= spin_day)
            .collect();
        assert_eq!(sessions.len(), 16, "10-01 to 10-22");
        for s in sessions {
            let bars = &fx::multi_daily_bars(80, s)["CTVA"];
            let spin = bars.iter().position(|b| b.session == spin_day).unwrap();
            let true_range = bars[spin - 1].close - bars[spin].low;
            let k = bars.len() - 1 - spin;
            let floor = true_range / dec!(14) * (dec!(13) / dec!(14)).powu(k as u64);
            let close = bars.last().unwrap().close;
            assert!(floor / close * dec!(100) > dec!(10), "{s}: the bound holds");
            assert_eq!(
                bar_rules(bars, &cfg()),
                Err(drop_reason::TOO_VOLATILE),
                "{s}"
            );
        }
    }

    // ---- corporate actions, on slice 0's captured frames ----

    fn days(from: NaiveDate, to: NaiveDate) -> impl Iterator<Item = NaiveDate> {
        from.iter_days().take_while(move |s| *s <= to)
    }

    /// The rule written out a second time, for one action dated `date`.
    fn expected(date: NaiveDate, s: NaiveDate, c: &SwingConfig) -> Result<(), &'static str> {
        let (back, ahead) = (c.ca_lookback_days, c.ca_lookahead_days);
        if s - Duration::days(back) <= date && date <= s {
            Err(drop_reason::CORPORATE_ACTION)
        } else if s < date && date <= s + Duration::days(ahead) {
            Err(drop_reason::PENDING_CORPORATE_ACTION)
        } else {
            Ok(())
        }
    }

    /// CTVA's spin-off (Vylor) went ex on 2026-10-01: CTVA drops as a
    /// corporate action on every session from then to 10-31 (30 days back),
    /// as pending from 09-11 (20 days ahead), and is clear on and before
    /// 09-10 and from 11-01.
    #[test]
    fn ctva_drops_for_its_spin_off_through_october() {
        let index = CorporateActionIndex::new(&fx::corporate_actions("named"));
        let ctva = index.for_symbol("CTVA");
        assert_eq!(ctva.len(), 1);
        assert_eq!(ctva[0].kind, CorporateActionKind::SpinOff);
        let ex = ctva[0].date;
        assert_eq!(ex, d(2026, 10, 1), "read off the capture");
        // The spun-off ticker is filed under the same action.
        assert_eq!(index.for_symbol("VYLR"), ctva);

        let c = cfg();
        let rule = |s| corporate_action_rule(ctva, s, &c);
        for s in days(ex - Duration::days(90), ex + Duration::days(90)) {
            assert_eq!(rule(s), expected(ex, s, &c), "{s}");
        }
        for s in days(d(2026, 10, 1), d(2026, 10, 31)) {
            assert_eq!(rule(s), Err(drop_reason::CORPORATE_ACTION), "{s}");
        }
        for s in days(d(2026, 9, 11), d(2026, 9, 30)) {
            assert_eq!(rule(s), Err(drop_reason::PENDING_CORPORATE_ACTION), "{s}");
        }
        assert_eq!(rule(d(2026, 9, 10)), Ok(()));
        assert_eq!(rule(d(2026, 9, 1)), Ok(()));
        assert_eq!(rule(d(2026, 11, 1)), Ok(()));

        // Without a lookahead, only the 30 days from the ex-date count.
        let mut no_ahead = cfg();
        no_ahead.ca_lookahead_days = 0;
        assert_eq!(
            corporate_action_rule(ctva, d(2026, 9, 30), &no_ahead),
            Ok(())
        );
        assert_eq!(
            corporate_action_rule(ctva, ex, &no_ahead),
            Err(drop_reason::CORPORATE_ACTION)
        );
    }

    /// The six reverse splits that went ex on 2026-10-19.
    #[test]
    fn the_october_19_reverse_splits_drop() {
        let index = CorporateActionIndex::new(&fx::corporate_actions("named"));
        let c = cfg();
        for symbol in ["AMTD", "CAPS", "FRGT", "GP", "INNI", "OBAI"] {
            let actions = index.for_symbol(symbol);
            assert_eq!(actions.len(), 1, "{symbol}");
            assert_eq!(actions[0].kind, CorporateActionKind::ReverseSplit);
            let ex = actions[0].date;
            assert_eq!(ex, d(2026, 10, 19), "{symbol}: read off the capture");
            let rule = |s| corporate_action_rule(actions, s, &c);
            for s in days(ex - Duration::days(60), ex + Duration::days(60)) {
                assert_eq!(rule(s), expected(ex, s, &c), "{symbol} {s}");
            }
            assert_eq!(rule(ex), Err(drop_reason::CORPORATE_ACTION));
            // The capture's own day, four days after.
            assert_eq!(rule(d(2026, 10, 23)), Err(drop_reason::CORPORATE_ACTION));
            assert_eq!(rule(d(2026, 11, 18)), Err(drop_reason::CORPORATE_ACTION));
            assert_eq!(rule(d(2026, 11, 19)), Ok(()));
            assert_eq!(
                rule(d(2026, 10, 18)),
                Err(drop_reason::PENDING_CORPORATE_ACTION)
            );
            assert_eq!(
                rule(d(2026, 9, 29)),
                Err(drop_reason::PENDING_CORPORATE_ACTION)
            );
            assert_eq!(rule(d(2026, 9, 28)), Ok(()));
        }
    }

    /// MSGS's spin-off was listed ahead: processed 10-26, ex 10-27. It is
    /// pending until the ex-date (from 10-07, 20 days ahead), then counts.
    #[test]
    fn msgs_is_pending_before_its_spin_off() {
        let index = CorporateActionIndex::new(&fx::corporate_actions("ahead"));
        let msgs = index.for_symbol("MSGS");
        assert_eq!(msgs.len(), 1);
        let ex = msgs[0].date;
        assert_eq!(
            (ex, msgs[0].process_date),
            (d(2026, 10, 27), d(2026, 10, 26)),
            "read off the capture"
        );
        assert_eq!(index.for_symbol("MSGR.WI"), msgs);
        let c = cfg();
        let rule = |s| corporate_action_rule(msgs, s, &c);
        for s in days(ex - Duration::days(60), ex + Duration::days(60)) {
            assert_eq!(rule(s), expected(ex, s, &c), "{s}");
        }
        assert_eq!(rule(d(2026, 10, 6)), Ok(()));
        assert_eq!(
            rule(d(2026, 10, 7)),
            Err(drop_reason::PENDING_CORPORATE_ACTION)
        );
        // The capture's day, and the day it was processed.
        assert_eq!(
            rule(d(2026, 10, 23)),
            Err(drop_reason::PENDING_CORPORATE_ACTION)
        );
        assert_eq!(
            rule(d(2026, 10, 26)),
            Err(drop_reason::PENDING_CORPORATE_ACTION)
        );
        assert_eq!(rule(ex), Err(drop_reason::CORPORATE_ACTION));
        // Without a lookahead it is clear until it goes ex.
        let mut no_ahead = cfg();
        no_ahead.ca_lookahead_days = 0;
        assert_eq!(
            corporate_action_rule(msgs, d(2026, 10, 26), &no_ahead),
            Ok(())
        );
    }

    /// The nine same-symbol mergers in the six weeks of the market (DCOR
    /// into DCOR, DFAC into DFAC, ...) are fund reorganizations: filed under
    /// no symbol, and never counted by the rule. A takeover is not one,
    /// with an acquirer (PRYMF buying ATKR) or without (WBD).
    #[test]
    fn a_fund_reorganization_is_skipped() {
        let market = fx::corporate_actions("market");
        let mut reorganized: Vec<&str> = market
            .iter()
            .filter(|a| is_reorganization(a))
            .map(|a| a.symbols[0].as_str())
            .collect();
        reorganized.sort();
        assert_eq!(
            reorganized,
            ["DCOR", "DFAC", "DFAR", "DFAS", "DFAT", "DFSV", "DUHP", "DXUV", "PLMNF"]
        );
        let index = CorporateActionIndex::new(&market);
        for symbol in &reorganized {
            assert!(index.for_symbol(symbol).is_empty(), "{symbol}");
        }

        let dfac: Vec<CorporateAction> = market
            .iter()
            .filter(|a| a.symbols.iter().any(|s| s == "DFAC"))
            .cloned()
            .collect();
        assert_eq!(dfac.len(), 1);
        assert_eq!(dfac[0].kind, CorporateActionKind::StockMerger);
        assert_eq!(dfac[0].acquirer.as_deref(), Some("DFAC"));
        let effective = dfac[0].date;
        assert_eq!(effective, d(2026, 10, 5), "read off the capture");
        // Passed straight to the rule, it still does not count.
        let c = cfg();
        for s in days(
            effective - Duration::days(30),
            effective + Duration::days(40),
        ) {
            assert_eq!(corporate_action_rule(&dfac, s, &c), Ok(()), "{s}");
        }

        for (symbol, acquirer) in [("ATKR", Some("PRYMF")), ("WBD", None)] {
            let actions = index.for_symbol(symbol);
            assert_eq!(actions.len(), 1, "{symbol}");
            assert_eq!(actions[0].acquirer.as_deref(), acquirer, "{symbol}");
            assert!(!is_reorganization(&actions[0]));
            assert_eq!(
                corporate_action_rule(actions, actions[0].date, &c),
                Err(drop_reason::CORPORATE_ACTION),
                "{symbol}"
            );
        }
        // The acquirer is not filed under the takeover.
        assert!(index
            .for_symbol("PRYMF")
            .iter()
            .all(|a| !a.symbols.iter().any(|s| s == "ATKR")));
    }

    /// Every action is filed under each symbol it names, reorganizations
    /// under none, each list sorted; the feed's order does not matter, nor
    /// does a repeated action.
    #[test]
    fn the_index_files_each_action_under_its_symbols_in_any_order() {
        let market = fx::corporate_actions("market");
        let index = CorporateActionIndex::new(&market);
        let filed: usize = index.by_symbol.values().map(Vec::len).sum();
        let want: usize = market
            .iter()
            .filter(|a| !is_reorganization(a))
            .map(|a| a.symbols.len())
            .sum();
        assert_eq!(filed, want);
        for (symbol, list) in &index.by_symbol {
            assert!(list.iter().all(|a| a.symbols.contains(symbol)), "{symbol}");
            assert!(
                list.windows(2)
                    .all(|w| action_key(&w[0]) < action_key(&w[1])),
                "{symbol} sorted, once each"
            );
        }
        // A unit split is filed under the unit, the share and the warrant.
        for symbol in ["VACI", "VACI.U", "VACI.WS"] {
            assert_eq!(index.for_symbol(symbol).len(), 1, "{symbol}");
        }
        assert!(index.for_symbol("NOPE").is_empty());

        let mut shuffled: Vec<CorporateAction> = market.iter().rev().cloned().collect();
        shuffled.extend(market.iter().step_by(7).cloned());
        assert_eq!(CorporateActionIndex::new(&shuffled), index);
        assert_eq!(
            CorporateActionIndex::new(&[]),
            CorporateActionIndex::default()
        );
    }

    #[test]
    fn the_query_window_widens_the_action_window() {
        let s = d(2026, 10, 23);
        assert_eq!(
            ca_query_window(s, &cfg()),
            (d(2026, 9, 16), d(2026, 12, 12)),
            "[S - 30 - 7, S + 20 + 30]"
        );
        let mut c = cfg();
        c.ca_lookahead_days = 0;
        assert_eq!(ca_query_window(s, &c), (d(2026, 9, 16), d(2026, 11, 22)));
        c.ca_lookback_days = 45;
        c.ca_lookahead_days = 10;
        assert_eq!(ca_query_window(s, &c), (d(2026, 9, 1), d(2026, 12, 2)));
    }

    /// For every captured action, on every session at which the rule would
    /// count it, its processing date falls inside that session's query
    /// window: the widening covers the lags slice 0 measured.
    #[test]
    fn the_query_window_holds_every_captured_action_it_must() {
        let mut no_ahead = cfg();
        no_ahead.ca_lookahead_days = 0;
        let mut checked = 0;
        for c in [cfg(), no_ahead] {
            for which in ["named", "market", "ahead"] {
                for a in fx::corporate_actions(which) {
                    let first = a.date - Duration::days(c.ca_lookahead_days);
                    let last = a.date + Duration::days(c.ca_lookback_days);
                    for s in days(first, last) {
                        let counted = corporate_action_rule(std::slice::from_ref(&a), s, &c);
                        assert!(counted.is_err() || is_reorganization(&a), "{s}");
                        let (from, to) = ca_query_window(s, &c);
                        assert!(
                            from <= a.process_date && a.process_date <= to,
                            "{which} {} on {s}: processed {} outside [{from}, {to}]",
                            a.id,
                            a.process_date
                        );
                        checked += 1;
                    }
                }
            }
        }
        assert!(checked > 10_000, "{checked}");
    }
}
