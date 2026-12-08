//! The pure core: vendor facts in, ranked rows out. No network, no clock, no
//! Redis — so every rule below is unit-testable.
//!
//! That matters more than usual here. A scanner's entire output is derived
//! numbers, and this platform has already shipped derived numbers that
//! measured something other than what their label claimed (the 2026-08-18
//! measurement-chain fix). Every metric in this file is therefore either
//! computed from stated inputs or `None` — never defaulted to zero, because a
//! zero gap and an unknown gap look identical in a table and mean opposite
//! things.

use std::collections::HashMap;

use rust_decimal::prelude::ToPrimitive;
use rust_decimal::Decimal;
use serde::Serialize;

use crate::Window;

/// Which bar the reference close was taken from.
///
/// Alpaca's `dailyBar` is the *current* session once one has begun, and the
/// last completed session before that. Which one you are holding decides
/// whether `prevDailyBar` is yesterday or the day before, and getting it wrong
/// shifts every gap on the board by a whole session — silently, since both
/// readings produce a plausible number.
///
/// **Measured 2026-08-19 at 08:04 ET, mid-pre-market: `dailyBar.t` was still
/// `2026-08-18`.** Alpaca does not roll the daily bar at 04:00; it rolls at the
/// 09:30 open. So during the window this scanner runs in, [`Reference::Daily`]
/// is the branch that fires and `dailyBar` correctly holds yesterday's close.
/// [`Reference::PrevDaily`] is kept because it is the right answer if the bar
/// ever has rolled, and because a scanner that assumed the vendor's timing
/// would break silently the day it changed. From the 09:30 open on, through
/// the regular and after-hours windows, it is the branch that fires.
///
/// **After the close, `dailyBar.c` is the official closing print**, not the
/// latest trade (measured on 2026-10-16's bars, `snapshots_after_close`: AAPL
/// 343.46, the 16:00:00 closing cross, while its last after-hours trade was
/// 342.62). That is what makes `chg_vs_close_pct` readable from the snapshot.
/// **`dailyBar.v` is the whole 04:00–20:00 day**, not the regular session
/// (SOXL 115,276,660 by the daily bar and by the sum of every minute bar), so
/// it is never a window's volume.
///
/// Published with the scan so the reading is visible rather than inferred.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Reference {
    /// `dailyBar` is today's accumulating session, so `prevDailyBar` holds the
    /// previous close.
    PrevDaily,
    /// `dailyBar` has not rolled to today yet, so it *is* the last completed
    /// session and holds the previous close itself.
    Daily,
}

/// What one symbol's snapshot told us. Every field is optional because the
/// vendor omits blocks on thinly traded names — a legacy lesson
/// (`docs/legacy/LESSONS.md`: optional upstream data must fail open).
#[derive(Debug, Clone, PartialEq)]
pub struct SnapshotFacts {
    pub symbol: String,
    pub last: Option<Decimal>,
    /// When `last` traded, in minutes after midnight Eastern, if it traded
    /// TODAY; `None` for an earlier day or no stated time. Decided by the
    /// caller, which owns the clock.
    ///
    /// `latestTrade` is the most recent trade whenever it happened. A symbol
    /// with no print since 04:00 still answers with Friday's after-hours trade
    /// on Monday's pre-market board: FVN ranked +22.17% at 08:44 ET on
    /// 2026-10-19 on a last of 13.50 against an 11.05 close, with no pre-market
    /// volume and a 92% spread. That is Friday's move, not Monday's gap.
    pub last_minute_today: Option<u32>,
    pub daily_close: Option<Decimal>,
    pub daily_volume: Option<u64>,
    /// Whether the `dailyBar` this carries is stamped with today's Eastern
    /// date. Decided by the caller so this module needs no clock.
    pub daily_is_today: bool,
    /// Whether the `dailyBar` is too old to be a previous close at all.
    ///
    /// A delisted or halted symbol keeps answering snapshots forever: its
    /// `dailyBar` and `latestTrade` are frozen at unrelated past dates, and the
    /// ratio between them is a number with no meaning. `FIXX` topped a real
    /// board at **+1690%** this way on 2026-08-19 — no volume, no quote, no
    /// daily bar in the previous week. Decided by the caller, which owns the
    /// clock.
    pub daily_is_stale: bool,
    pub prev_close: Option<Decimal>,
    pub prev_volume: Option<u64>,
    pub bid: Option<Decimal>,
    pub ask: Option<Decimal>,
    /// The split taking effect today that the reference session was put on
    /// today's share basis for ([`adjust_for_split`]); `None` on every other
    /// symbol.
    pub split: Option<Split>,
}

/// A split whose ex-date is today: `old_rate` shares before it became
/// `new_rate` after (Alpaca's corporate actions; AMTD's 1-for-60 reverse
/// split on 2026-10-19 is old 60, new 1). Both positive, by construction in
/// the decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Split {
    pub old_rate: Decimal,
    pub new_rate: Decimal,
}

impl std::fmt::Display for Split {
    /// `new:old`, the way a split is quoted: `1:60` for a 1-for-60 reverse
    /// split, `2:1` for a 2-for-1 forward one.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}:{}",
            self.new_rate.normalize(),
            self.old_rate.normalize()
        )
    }
}

/// Put `f`'s reference session on today's share basis, for a split whose
/// ex-date is today (F-41).
///
/// The snapshot's daily bars are not split-adjusted, so on an ex-date the
/// previous close is in pre-split shares and today's prices in post-split
/// ones. On 2026-10-19 that put five reverse splits at the top of the board:
/// AMTD (1-for-60) ranked +5,164% on 26.21 against 0.4979, when 0.4979 × 60
/// = 29.874 makes it −12.3%.
///
/// The reference is the bar [`row_from`] reads: `prevDailyBar` once
/// `dailyBar` has rolled to today, else `dailyBar` itself. A price scales by
/// `old_rate / new_rate` and a share volume by its inverse. Today's own bar is
/// already post-split and is left alone, so after hours the change since
/// today's close needs nothing.
pub fn adjust_for_split(f: &mut SnapshotFacts, s: Split) {
    let price = |p: Decimal| p * s.old_rate / s.new_rate;
    let shares = |v: u64| {
        (Decimal::from(v) * s.new_rate / s.old_rate)
            .round()
            .to_u64()
    };
    if f.daily_is_today {
        f.prev_close = f.prev_close.map(price);
        f.prev_volume = f.prev_volume.and_then(shares);
    } else {
        f.daily_close = f.daily_close.map(price);
        f.daily_volume = f.daily_volume.and_then(shares);
    }
    f.split = Some(s);
}

/// Tag `f` with today's split without rescaling it, for a reference session
/// the vendor has already put on today's share basis.
///
/// Massive's snapshot does that to `prevDay` (measured on 2026-10-19's
/// ex-dates: AMTD's previous close is 29.874 there, Alpaca's unadjusted
/// 0.4979 × 60, and its volume 5,683 against 341,003 ÷ 60), so
/// [`adjust_for_split`] on it would scale it twice. The tag still says the
/// row's reference is on today's basis.
pub fn note_split(f: &mut SnapshotFacts, s: Split) {
    f.split = Some(s);
}

/// Put today's splits on a pass's facts (F-41), and return how many symbols
/// they touched: `unadjusted`'s reference sessions are scaled
/// ([`adjust_for_split`], Alpaca's bars), `vendor_adjusted`'s only tagged
/// ([`note_split`], Massive's, which that vendor has scaled already).
pub fn apply_splits(
    unadjusted: &mut [SnapshotFacts],
    vendor_adjusted: &mut [SnapshotFacts],
    splits: &HashMap<String, Split>,
) -> usize {
    let mut touched = 0;
    for f in unadjusted.iter_mut() {
        if let Some(s) = splits.get(&f.symbol) {
            adjust_for_split(f, *s);
            touched += 1;
        }
    }
    for f in vendor_adjusted.iter_mut() {
        if let Some(s) = splits.get(&f.symbol) {
            note_split(f, *s);
            touched += 1;
        }
    }
    touched
}

/// One ranked row. Money is emitted as decimal strings, never JSON numbers
/// (CLAUDE.md: money is never a float) — a `serde_json::Number` is an f64, so
/// serializing a `Decimal` as a number would put float drift on our own wire.
#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ScanRow {
    pub symbol: String,
    #[serde(with = "dec_str")]
    pub last: Decimal,
    #[serde(with = "dec_str")]
    pub prev_close: Decimal,
    #[serde(with = "dec_str")]
    pub gap_pct: Decimal,
    /// Today's official close, on the after-hours board only: `dailyBar.c`
    /// once the session has closed. `None` on the other boards, where no
    /// close exists yet.
    #[serde(with = "opt_dec_str")]
    pub session_close: Option<Decimal>,
    /// `(last − session_close) / session_close`, in percent: the after-hours
    /// move. A different number from `gap_pct`, which still measures against
    /// YESTERDAY's close; conflating them shifts every row by a session.
    ///
    /// `None` outside the after-hours window. During the regular session
    /// `dailyBar.c` is the running price, not a close, so the same formula
    /// would print a near-zero figure that measures nothing.
    #[serde(with = "opt_dec_str")]
    pub chg_vs_close_pct: Option<Decimal>,
    /// Volume traded in this board's window so far: since 04:00 pre-market,
    /// 09:30 regular, 16:01 after-hours.
    ///
    /// Never from the snapshot: `dailyBar` is yesterday's until 09:30, and
    /// once rolled its `v` is the whole day from 04:00. So this is left `None`
    /// by [`row_from`] and filled afterwards by [`apply_window_volume`] from
    /// separately-fetched intraday bars, for the ranked rows only — 300 symbols
    /// is one small request, where the whole universe would be many.
    ///
    /// Stays `None` if that fetch found nothing, because most symbols genuinely
    /// do not trade outside the session (620 of 2,000 in a measured pre-market
    /// batch). Absent, not zero: `0` would assert a quiet book we did not
    /// observe.
    pub window_vol: Option<u64>,
    /// Window volume so far as a fraction of the previous session's FULL
    /// volume (its whole 04:00–20:00 day, which is what `dailyBar.v` holds).
    ///
    /// **This is not relative volume** and must not be labelled RVOL. True
    /// rvol compares against an average of the same window on prior days, and
    /// that needs a per-symbol baseline this scan does not build. Naming it
    /// what it is, is the whole point.
    #[serde(with = "opt_dec_str")]
    pub vol_frac_prev_day: Option<Decimal>,
    /// The symbol's mean daily volume over the 20 sessions ending the
    /// facts' `as_of` (`universe_facts`, #226). Published so a row's ratio
    /// can be checked by hand against the table.
    #[serde(with = "opt_dec_str")]
    pub adv20: Option<Decimal>,
    /// `window_vol / adv20` (#231): this window's volume so far as a
    /// multiple of an average whole day.
    ///
    /// **Not relative volume, and never labelled RVOL.** A true RVOL compares
    /// against the same time of day on prior sessions (#231's stage 2); this
    /// compares a partial window against a full day, so 0.3 at 07:00 and 0.3
    /// at 15:30 mean different things. `None` when either side is unknown or
    /// the ADV20 is zero.
    #[serde(with = "opt_dec_str")]
    pub vol_x_adv20: Option<Decimal>,
    #[serde(with = "opt_dec_str")]
    pub spread_pct: Option<Decimal>,
    /// `window_vol × last`: dollars traded in this window so far, rounded
    /// to the dollar. An estimate (every share at the last price), labelled
    /// so on the page; `None` when the window's volume is unknown.
    #[serde(with = "opt_dec_str")]
    pub dollar_vol: Option<Decimal>,
    /// Market cap in dollars at the facts' close (#226), for the filter
    /// bar's cap buckets.
    #[serde(with = "opt_dec_str")]
    pub market_cap_usd: Option<Decimal>,
    /// `nano` / `micro` / `small` / `mid` / `large`, as universe-facts
    /// banded the cap. `None` when the cap is unknown.
    pub cap_tier: Option<String>,
    /// The sector its SIC code maps to ([`crate::sector::sector_of`]).
    pub sector: Option<String>,
    /// A halt today or one still open (#233); absent otherwise, and on every
    /// row when the document's `halts_read_at_ns` is null.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub halt: Option<crate::halts::HaltView>,
    pub reference: Reference,
    /// The split taking effect today that `prev_close` was put on today's
    /// share basis for, as `new:old` (`"1:60"`; F-41). Absent on every row
    /// without one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub split: Option<String>,
    /// The reference day's full volume, kept so [`apply_window_volume`] can
    /// compute the fraction later without re-reading the snapshot. Not
    /// published: it is an intermediate, and a column nobody asked for.
    #[serde(skip)]
    pub reference_volume: Option<u64>,
    /// The figure this board ranks by: `gap_pct` before and during the
    /// session, `chg_vs_close_pct` after it. Not published: the document's
    /// `window` says which column it is.
    #[serde(skip)]
    pub move_pct: Decimal,
}

/// Scale for derived percentages. Four places keeps sub-basis-point detail on
/// a spread without implying precision the inputs do not have.
const PCT_SCALE: u32 = 4;

/// Round a derived percentage and strip the trailing zeros it inherited.
///
/// Without the normalize, the SAME 10% gap serializes as `"10.00"` from a
/// price quoted `110.00` and `"10"` from one quoted `110.0` — the vendor's
/// quoting scale leaking into our wire format, so two identical boards could
/// differ byte-for-byte. Vendor PRICES keep their scale (that is
/// `money_string`'s documented convention); only these derived figures are
/// normalized, because their scale carries no information.
fn pct(d: Decimal) -> Decimal {
    d.round_dp(PCT_SCALE).normalize()
}

/// Whether `f`'s last trade happened today at or after `opens`, the minute
/// after midnight Eastern its window opened ([`crate::SessionHours::opens`]).
///
/// A window's board measures that window's move, so its price must be a
/// trade made in it. A print stamped on the opening minute counts; at 16:00
/// that admits the closing cross, whose change against the close it set is
/// nil, so it never ranks.
pub fn traded_since(f: &SnapshotFacts, opens: u32) -> bool {
    f.last_minute_today.is_some_and(|m| m >= opens)
}

/// Build a row for `window`'s board, which opened at minute `opens` (after
/// midnight Eastern), or `None` if the symbol cannot be honestly ranked there.
///
/// Unrankable is a real outcome, not an error: a listing with no previous
/// close has an *unknown* gap, a symbol with no close today has no
/// after-hours move, and one with no trade since the window opened has not
/// moved in it ([`traded_since`]). There is no defensible number to show for
/// any of them. The caller counts these and publishes the count, so "nothing
/// moved" and "we could not tell" stay distinguishable.
pub fn row_from(f: &SnapshotFacts, window: Window, opens: u32) -> Option<ScanRow> {
    let last = f.last?;
    if !traded_since(f, opens) {
        return None;
    }

    // A reference close from weeks ago is not a previous close. Ranking it
    // against a `latestTrade` frozen at some other past date produces a huge,
    // entirely fictional gap — and because it is huge, it sorts straight to the
    // top of the board.
    if f.daily_is_stale {
        return None;
    }

    let (prev_close, reference, reference_volume) = if f.daily_is_today {
        (f.prev_close?, Reference::PrevDaily, f.prev_volume)
    } else {
        // The daily bar IS the last completed session, so it carries the
        // reference close and that session's volume.
        (f.daily_close?, Reference::Daily, f.daily_volume)
    };

    // A zero previous close means the vendor gave us nothing usable, and
    // dividing by it would produce a meaningless number rather than fail.
    if prev_close.is_zero() {
        return None;
    }

    let hundred = Decimal::from(100);
    let gap_pct = pct((last - prev_close) / prev_close * hundred);

    // Today's close exists only once the session has closed, and only in a
    // daily bar stamped today. A zero close is the vendor giving us nothing.
    let session_close = match window {
        Window::AfterHours if f.daily_is_today => f.daily_close.filter(|c| !c.is_zero()),
        _ => None,
    };
    let chg_vs_close_pct = session_close.map(|c| pct((last - c) / c * hundred));
    let move_pct = match window {
        Window::PreMarket | Window::Regular => gap_pct,
        Window::AfterHours => chg_vs_close_pct?,
    };

    Some(ScanRow {
        symbol: f.symbol.clone(),
        last,
        prev_close,
        gap_pct,
        session_close,
        chg_vs_close_pct,
        window_vol: None,
        vol_frac_prev_day: None,
        adv20: None,
        vol_x_adv20: None,
        spread_pct: spread_pct(f.bid, f.ask),
        dollar_vol: None,
        market_cap_usd: None,
        cap_tier: None,
        sector: None,
        halt: None,
        reference,
        split: f.split.map(|s| s.to_string()),
        reference_volume,
        move_pct,
    })
}

/// Fill in the window's volume measured separately, and the fraction that
/// depends on it.
///
/// Separate from [`row_from`] because the two come from different vendor
/// endpoints at different costs: the move is in the snapshot every symbol
/// already needs, while a window's volume requires intraday bars and is
/// therefore fetched only for the rows that will be shown.
pub fn apply_window_volume(row: &mut ScanRow, volume: u64) {
    row.window_vol = Some(volume);
    refresh_volume_ratios(row);
}

/// Fill in the symbol's ADV20 from the universe facts, and the ratio that
/// depends on it. Either this or [`apply_window_volume`] may come first: each
/// recomputes both ratios from what the row holds.
pub fn apply_adv20(row: &mut ScanRow, adv20: Option<Decimal>) {
    row.adv20 = adv20;
    refresh_volume_ratios(row);
}

/// Fill in what the filter bar reads from the universe facts: market cap,
/// its band, and the sector from the SIC code. Absent facts leave all three
/// `None`: an unknown cap is not a small one.
pub fn apply_profile(row: &mut ScanRow, fact: Option<&crate::facts::UniverseFact>) {
    row.market_cap_usd = fact.and_then(|f| f.market_cap_usd);
    row.cap_tier = fact.and_then(|f| f.cap_tier.clone());
    row.sector = fact
        .and_then(|f| f.sic_code.as_deref())
        .and_then(crate::sector::sector_of)
        .map(str::to_string);
}

fn refresh_volume_ratios(row: &mut ScanRow) {
    let volume = row.window_vol.map(Decimal::from);
    row.dollar_vol = volume.map(|v| (v * row.last).round_dp(0));
    row.vol_frac_prev_day = match (volume, row.reference_volume) {
        (Some(v), Some(base)) if base > 0 => Some(pct(v / Decimal::from(base))),
        _ => None,
    };
    row.vol_x_adv20 = match (volume, row.adv20) {
        (Some(v), Some(adv)) if adv > Decimal::ZERO => Some(pct(v / adv)),
        _ => None,
    };
}

/// Quoted spread as a percentage of the mid, or `None` when the quote is
/// unusable. A crossed or locked book (`ask <= bid`) is not a negative spread,
/// it is a quote we should not report — and pre-market books cross often.
fn spread_pct(bid: Option<Decimal>, ask: Option<Decimal>) -> Option<Decimal> {
    let (bid, ask) = (bid?, ask?);
    if bid <= Decimal::ZERO || ask <= bid {
        return None;
    }
    let mid = (bid + ask) / Decimal::from(2);
    Some(pct((ask - bid) / mid * Decimal::from(100)))
}

/// Rank by the size of the board's move regardless of direction, then
/// truncate: the gap before and during the session, the change since the
/// close after it ([`ScanRow::move_pct`]).
///
/// Absolute, because a scanner that showed only gainers would hide half the
/// movers — and the operator filters direction in the UI. Ties break on
/// symbol so the same input always produces the same board (CLAUDE.md
/// determinism); an unstable order would make two identical scans look like a
/// change.
pub fn rank(mut rows: Vec<ScanRow>, top_n: usize) -> Vec<ScanRow> {
    rows.sort_by(|a, b| {
        b.move_pct
            .abs()
            .cmp(&a.move_pct.abs())
            .then_with(|| a.symbol.cmp(&b.symbol))
    });
    rows.truncate(top_n);
    rows
}

mod dec_str {
    use rust_decimal::Decimal;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(d: &Decimal, s: S) -> Result<S::Ok, S::Error> {
        s.serialize_str(&d.to_string())
    }
}

mod opt_dec_str {
    use rust_decimal::Decimal;
    use serde::Serializer;

    pub fn serialize<S: Serializer>(d: &Option<Decimal>, s: S) -> Result<S::Ok, S::Error> {
        match d {
            Some(v) => s.serialize_str(&v.to_string()),
            None => s.serialize_none(),
        }
    }
}

/// Test fixtures other modules' tests share.
#[cfg(test)]
pub(crate) mod tests_support {
    pub(crate) use super::tests::rolled;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// 2026-10-16's hours (`calendar_2026-10-16.json`).
    fn hours() -> crate::SessionHours {
        crate::SessionHours::new(4 * 60, 9 * 60 + 30, 16 * 60, 20 * 60).unwrap()
    }

    /// `window`'s row on a full day.
    fn row_at(f: &SnapshotFacts, window: Window) -> Option<ScanRow> {
        row_from(f, window, hours().opens(window))
    }

    /// The pre-market board's row, which every rule below the window tests
    /// is stated for.
    fn pre(f: &SnapshotFacts) -> Option<ScanRow> {
        row_at(f, Window::PreMarket)
    }

    /// A trade in the day's last minute is inside every window, so a test
    /// that sets it is about the move alone.
    const TRADED: Option<u32> = Some(19 * 60 + 59);

    /// A symbol whose daily bar HAS rolled to today: 100.00 yesterday,
    /// trading 110.00 pre-market, 1M of a normal 50M day done.
    pub(crate) fn rolled() -> SnapshotFacts {
        SnapshotFacts {
            symbol: "ABCD".to_string(),
            last: Some(dec("110.00")),
            last_minute_today: TRADED,
            daily_close: Some(dec("110.00")),
            daily_volume: Some(1_000_000),
            daily_is_today: true,
            daily_is_stale: false,
            prev_close: Some(dec("100.00")),
            prev_volume: Some(50_000_000),
            bid: Some(dec("109.90")),
            ask: Some(dec("110.10")),
            split: None,
        }
    }

    #[test]
    fn gap_uses_prev_daily_when_the_daily_bar_is_todays() {
        let row = pre(&rolled()).unwrap();

        assert_eq!(row.reference, Reference::PrevDaily);
        assert_eq!(row.prev_close, dec("100.00"));
        assert_eq!(row.gap_pct, dec("10"));
    }

    /// `dailyBar.v` is the whole day from 04:00 (measured: SOXL 115,276,660
    /// by the daily bar and by its minute bars), so on a regular board it
    /// would count the pre-market and after-hours it would count the whole
    /// session. A window's volume comes only from the bars since it opened.
    #[test]
    fn the_daily_bars_volume_is_never_taken_as_a_windows_volume() {
        for window in Window::ALL {
            let facts = SnapshotFacts {
                daily_close: Some(dec("105.00")),
                ..rolled()
            };
            let row = row_at(&facts, window).unwrap();

            assert_eq!(row.window_vol, None, "{window:?}");
            assert_eq!(row.vol_frac_prev_day, None, "{window:?}");
        }
    }

    /// The trap [`Reference`] exists for. Before the vendor rolls the daily
    /// bar, `prevDailyBar` is the day BEFORE yesterday — using it would
    /// measure the gap across two sessions and still look entirely plausible.
    #[test]
    fn gap_uses_daily_when_the_bar_has_not_rolled_to_today() {
        let facts = SnapshotFacts {
            daily_is_today: false,
            // Yesterday's completed session closed at 100.
            daily_close: Some(dec("100.00")),
            daily_volume: Some(50_000_000),
            // The day before that closed at 80. Using this would report
            // +37.5% instead of +10%.
            prev_close: Some(dec("80.00")),
            ..rolled()
        };

        let row = pre(&facts).unwrap();

        assert_eq!(row.reference, Reference::Daily);
        assert_eq!(row.prev_close, dec("100.00"));
        assert_eq!(row.gap_pct, dec("10"));
    }

    /// With no session bar yet, today's volume is genuinely unknown. Zero
    /// would assert that nothing has traded, which is a different claim.
    #[test]
    fn volume_is_unknown_not_zero_before_the_daily_bar_rolls() {
        let facts = SnapshotFacts {
            daily_is_today: false,
            ..rolled()
        };

        let row = pre(&facts).unwrap();

        assert_eq!(row.window_vol, None);
        assert_eq!(row.vol_frac_prev_day, None);
    }

    /// A window's volume arrives from a different endpoint than the gap, so
    /// it is applied after ranking — and the fraction has to follow it.
    #[test]
    fn applying_window_volume_also_recomputes_the_fraction() {
        let mut row = pre(&SnapshotFacts {
            daily_is_today: false,
            daily_close: Some(dec("100.00")),
            daily_volume: Some(50_000_000),
            ..rolled()
        })
        .unwrap();
        assert_eq!(row.window_vol, None, "unknown before the second fetch");

        apply_window_volume(&mut row, 5_000_000);

        assert_eq!(row.window_vol, Some(5_000_000));
        assert_eq!(row.vol_frac_prev_day, Some(dec("0.1")));
    }

    /// A symbol whose reference day recorded no volume cannot produce a
    /// fraction. Reporting one would be division by a number we do not have.
    #[test]
    fn a_zero_reference_volume_yields_no_fraction_not_an_error() {
        let mut row = pre(&SnapshotFacts {
            daily_is_today: false,
            daily_close: Some(dec("100.00")),
            daily_volume: Some(0),
            ..rolled()
        })
        .unwrap();

        apply_window_volume(&mut row, 1_000);

        assert_eq!(row.window_vol, Some(1_000));
        assert_eq!(row.vol_frac_prev_day, None);
    }

    #[test]
    fn losers_are_ranked_by_the_size_of_the_move_not_its_sign() {
        let down = pre(&SnapshotFacts {
            symbol: "DOWN".to_string(),
            last: Some(dec("50.00")),
            ..rolled()
        })
        .unwrap();
        let up = pre(&rolled()).unwrap();

        // -50% is a bigger move than +10% and must outrank it.
        let ranked = rank(vec![up, down], 10);

        assert_eq!(ranked[0].symbol, "DOWN");
        assert_eq!(ranked[0].gap_pct, dec("-50"));
    }

    /// Two scans of identical data must produce an identical board, or the UI
    /// shows churn that is not in the market.
    #[test]
    fn equal_gaps_break_ties_on_symbol_deterministically() {
        let mk = |sym: &str| {
            pre(&SnapshotFacts {
                symbol: sym.to_string(),
                ..rolled()
            })
            .unwrap()
        };

        let ranked = rank(vec![mk("ZZZZ"), mk("AAAA"), mk("MMMM")], 10);

        let order: Vec<_> = ranked.iter().map(|r| r.symbol.as_str()).collect();
        assert_eq!(order, vec!["AAAA", "MMMM", "ZZZZ"]);
    }

    #[test]
    fn top_n_truncates_after_sorting_not_before() {
        let mk = |sym: &str, last: &str| {
            pre(&SnapshotFacts {
                symbol: sym.to_string(),
                last: Some(dec(last)),
                ..rolled()
            })
            .unwrap()
        };

        // The biggest mover is last in input order.
        let ranked = rank(vec![mk("SMALL", "101"), mk("BIG", "200")], 1);

        assert_eq!(ranked.len(), 1);
        assert_eq!(ranked[0].symbol, "BIG");
    }

    /// The `FIXX` case, 2026-08-19: a symbol that stopped trading keeps
    /// answering snapshots, and the ratio of two frozen prices from unrelated
    /// dates sorted it to rank 1 at +1690%.
    #[test]
    fn a_stale_reference_bar_is_unrankable_however_large_the_apparent_gap() {
        let facts = SnapshotFacts {
            symbol: "FIXX".to_string(),
            last: Some(dec("16.74")),
            daily_close: Some(dec("0.9347")),
            daily_is_today: false,
            daily_is_stale: true,
            ..rolled()
        };

        assert_eq!(pre(&facts), None);
    }

    /// FVN on 2026-10-19 at 08:44 ET: no print since 04:00, so its latest
    /// trade was Friday's, 13.50 against Friday's 11.05 close. Ranked, that
    /// is a +22.17% "pre-market gap" made on Friday.
    #[test]
    fn a_last_trade_from_before_today_is_unrankable() {
        let facts = SnapshotFacts {
            symbol: "FVN".to_string(),
            last: Some(dec("13.50")),
            last_minute_today: None,
            daily_close: Some(dec("11.05")),
            daily_is_today: false,
            ..rolled()
        };
        assert_eq!(pre(&facts), None);

        // The same prices on a trade made this morning are a real gap.
        let traded = SnapshotFacts {
            last_minute_today: Some(4 * 60 + 40),
            ..facts
        };
        assert_eq!(pre(&traded).unwrap().gap_pct, dec("22.1719"));
    }

    /// Each board ranks on a trade made in its own window, from its opening
    /// minute on: a 09:00 print is a pre-market move, not a regular-session
    /// one, until the symbol trades again after 09:30.
    #[test]
    fn a_board_ranks_only_on_a_trade_made_in_its_window() {
        let at = |minute: u32| SnapshotFacts {
            last_minute_today: Some(minute),
            ..after_close()
        };
        let ranks = |minute: u32, window| row_at(&at(minute), window).is_some();

        assert!(ranks(9 * 60, Window::PreMarket));
        assert!(!ranks(9 * 60, Window::Regular));
        assert!(!ranks(9 * 60, Window::AfterHours));

        assert!(
            !ranks(4 * 60 - 1, Window::PreMarket),
            "03:59 is before 04:00"
        );
        assert!(
            ranks(4 * 60, Window::PreMarket),
            "the opening minute counts"
        );
        assert!(ranks(9 * 60 + 30, Window::Regular));
        assert!(!ranks(16 * 60 - 1, Window::AfterHours));
        assert!(ranks(16 * 60, Window::AfterHours));
    }

    #[test]
    fn no_stated_trade_time_has_not_traded_since_any_minute() {
        let none = SnapshotFacts {
            last_minute_today: None,
            ..rolled()
        };
        assert!(!traded_since(&none, 0));
        assert!(traded_since(&rolled(), 0));
    }

    /// AMTD on 2026-10-19's regular board, from its snapshot that day:
    /// 26.21 against a pre-split 0.4979, a 1-for-60 reverse split (F-41).
    fn amtd() -> SnapshotFacts {
        SnapshotFacts {
            symbol: "AMTD".to_string(),
            last: Some(dec("26.21")),
            daily_close: Some(dec("26.21")),
            daily_volume: Some(565),
            prev_close: Some(dec("0.4979")),
            prev_volume: Some(341_003),
            ..rolled()
        }
    }

    const ONE_FOR_SIXTY: Split = Split {
        old_rate: Decimal::from_parts(60, 0, 0, false, 0),
        new_rate: Decimal::ONE,
    };

    /// Unadjusted, AMTD tops the board at +5,164%. On today's share basis its
    /// previous close is 0.4979 × 60 = 29.874 and the move is −12.26%.
    #[test]
    fn a_reverse_split_is_measured_on_todays_share_basis() {
        assert_eq!(
            row_at(&amtd(), Window::Regular).unwrap().gap_pct,
            dec("5164.1093")
        );

        let mut f = amtd();
        adjust_for_split(&mut f, ONE_FOR_SIXTY);
        let row = row_at(&f, Window::Regular).unwrap();

        assert_eq!(row.prev_close, dec("29.874"));
        assert_eq!(row.gap_pct, dec("-12.2648"));
        assert_eq!(row.split.as_deref(), Some("1:60"));
        // The reference day's volume in today's shares: 341,003 / 60.
        assert_eq!(row.reference_volume, Some(5_683));
        // Today's bar is already post-split.
        assert_eq!(f.daily_close, Some(dec("26.21")));
    }

    /// The same AMTD from Massive, whose previous close is already on
    /// today's basis (29.874, measured 2026-10-19): only tagged, it ranks on
    /// exactly the move Alpaca's adjusted bar gives; scaled again, it would
    /// sit at 1,792.44 and show a 98.5% crash.
    #[test]
    fn a_vendor_adjusted_reference_is_tagged_not_scaled_again() {
        let mut alpaca = vec![amtd()];
        let mut massive = vec![SnapshotFacts {
            prev_close: Some(dec("29.874")),
            prev_volume: Some(5_683),
            ..amtd()
        }];
        let splits: HashMap<String, Split> = [("AMTD".to_string(), ONE_FOR_SIXTY)].into();

        assert_eq!(apply_splits(&mut alpaca, &mut massive, &splits), 2);

        let (a, m) = (
            row_at(&alpaca[0], Window::Regular).unwrap(),
            row_at(&massive[0], Window::Regular).unwrap(),
        );
        assert_eq!(m.prev_close, dec("29.874"));
        assert_eq!(m.reference_volume, Some(5_683));
        assert_eq!((m.prev_close, m.gap_pct), (a.prev_close, a.gap_pct));
        assert_eq!(m.split.as_deref(), Some("1:60"));
        assert_eq!(a.split.as_deref(), Some("1:60"));

        // A symbol with no split today is left alone on both sides.
        let mut other = vec![rolled()];
        assert_eq!(apply_splits(&mut other, &mut [], &splits), 0);
        assert_eq!(other[0], rolled());
    }

    /// Before the open `dailyBar` has not rolled, so IT is the reference
    /// session and the one adjusted; `prevDailyBar` is two sessions back and
    /// unused.
    #[test]
    fn before_the_open_the_daily_bar_is_the_one_adjusted() {
        let mut f = SnapshotFacts {
            daily_is_today: false,
            daily_close: Some(dec("0.4979")),
            daily_volume: Some(341_003),
            prev_close: Some(dec("0.51")),
            ..amtd()
        };
        adjust_for_split(&mut f, ONE_FOR_SIXTY);

        assert_eq!(f.daily_close, Some(dec("29.874")));
        assert_eq!(f.daily_volume, Some(5_683));
        assert_eq!(f.prev_close, Some(dec("0.51")), "not the reference");
        let row = pre(&f).unwrap();
        assert_eq!(row.prev_close, dec("29.874"));
        assert_eq!(row.reference, Reference::Daily);
    }

    /// A forward split the other way: a 2-for-1 halves the reference close
    /// and doubles its volume, so it does not rank as a −50% crash.
    #[test]
    fn a_forward_split_halves_the_reference_and_doubles_its_volume() {
        let mut f = SnapshotFacts {
            last: Some(dec("55.00")),
            ..rolled()
        };
        adjust_for_split(
            &mut f,
            Split {
                old_rate: Decimal::ONE,
                new_rate: Decimal::TWO,
            },
        );
        let row = pre(&f).unwrap();

        assert_eq!(row.prev_close, dec("50"));
        assert_eq!(row.gap_pct, dec("10"));
        assert_eq!(row.reference_volume, Some(100_000_000));
        assert_eq!(row.split.as_deref(), Some("2:1"));
    }

    #[test]
    fn a_row_without_a_split_publishes_no_split_field() {
        let row = pre(&rolled()).unwrap();
        assert_eq!(row.split, None);
        let json = serde_json::to_string(&row).unwrap();
        assert!(!json.contains("split"), "{json}");

        let mut f = amtd();
        adjust_for_split(&mut f, ONE_FOR_SIXTY);
        let json = serde_json::to_string(&row_at(&f, Window::Regular).unwrap()).unwrap();
        assert!(json.contains(r#""split":"1:60""#), "{json}");
    }

    #[test]
    fn a_split_is_quoted_new_to_old() {
        let split = |old: &str, new: &str| Split {
            old_rate: dec(old),
            new_rate: dec(new),
        };
        assert_eq!(split("60", "1").to_string(), "1:60");
        assert_eq!(split("1", "2").to_string(), "2:1");
        assert_eq!(split("2", "3").to_string(), "3:2");
        assert_eq!(split("10.0", "1.00").to_string(), "1:10");
    }

    #[test]
    fn a_symbol_with_no_last_trade_is_unrankable() {
        let facts = SnapshotFacts {
            last: None,
            ..rolled()
        };

        assert_eq!(pre(&facts), None);
    }

    /// A new listing has no previous close, so its gap is unknown. There is no
    /// honest number to print, so it is not ranked at all.
    #[test]
    fn a_missing_reference_close_is_unrankable_rather_than_zero() {
        let facts = SnapshotFacts {
            prev_close: None,
            ..rolled()
        };

        assert_eq!(pre(&facts), None);
    }

    #[test]
    fn a_zero_reference_close_is_refused_rather_than_divided_by() {
        let facts = SnapshotFacts {
            prev_close: Some(Decimal::ZERO),
            ..rolled()
        };

        assert_eq!(pre(&facts), None);
    }

    #[test]
    fn spread_is_a_percentage_of_the_mid() {
        let row = pre(&rolled()).unwrap();

        // (110.10 - 109.90) / 110.00 * 100
        assert_eq!(row.spread_pct, Some(dec("0.1818")));
    }

    /// Pre-market books cross. A negative spread is not information, it is a
    /// quote to withhold.
    #[test]
    fn a_crossed_book_reports_no_spread_rather_than_a_negative_one() {
        let facts = SnapshotFacts {
            bid: Some(dec("110.20")),
            ask: Some(dec("110.10")),
            ..rolled()
        };

        assert_eq!(pre(&facts).unwrap().spread_pct, None);
    }

    #[test]
    fn a_missing_quote_reports_no_spread_and_still_ranks() {
        let facts = SnapshotFacts {
            bid: None,
            ask: None,
            ..rolled()
        };

        let row = pre(&facts).unwrap();

        assert_eq!(row.spread_pct, None);
        assert_eq!(row.gap_pct, dec("10"));
    }

    /// CLAUDE.md principle 4. A `serde_json::Number` is an f64, so a `Decimal`
    /// serialized as a number would put float drift on our own wire — the
    /// values must be quoted strings.
    #[test]
    fn money_serializes_as_decimal_strings_never_json_numbers() {
        let mut row = row_at(&rolled(), Window::AfterHours).unwrap();
        apply_window_volume(&mut row, 1_000_000);

        let json = serde_json::to_string(&row).unwrap();

        assert!(json.contains(r#""last":"110.00""#), "{json}");
        assert!(json.contains(r#""prev_close":"100.00""#), "{json}");
        assert!(json.contains(r#""gap_pct":"10""#), "{json}");
        assert!(json.contains(r#""reference":"prev_daily""#), "{json}");
        assert!(json.contains(r#""session_close":"110.00""#), "{json}");
        assert!(json.contains(r#""chg_vs_close_pct":"0""#), "{json}");
        // Volume is a share count, not money — an integer is correct there.
        assert!(json.contains(r#""window_vol":1000000"#), "{json}");
        assert!(!json.contains("move_pct"), "an intermediate: {json}");
    }

    /// The same move must serialize identically however the vendor happened to
    /// quote the price, or two identical boards differ byte-for-byte.
    #[test]
    fn a_derived_percentage_does_not_inherit_the_quoting_scale() {
        let coarse = pre(&SnapshotFacts {
            last: Some(dec("110.0")),
            prev_close: Some(dec("100.0")),
            ..rolled()
        })
        .unwrap();
        let fine = pre(&SnapshotFacts {
            last: Some(dec("110.0000")),
            prev_close: Some(dec("100.0000")),
            ..rolled()
        })
        .unwrap();

        assert_eq!(coarse.gap_pct.to_string(), "10");
        assert_eq!(fine.gap_pct.to_string(), "10");
    }

    #[test]
    fn an_absent_derived_metric_serializes_as_null_not_zero() {
        let facts = SnapshotFacts {
            bid: None,
            ask: None,
            ..rolled()
        };

        let json = serde_json::to_string(&pre(&facts).unwrap()).unwrap();

        assert!(json.contains(r#""spread_pct":null"#), "{json}");
        assert!(json.contains(r#""chg_vs_close_pct":null"#), "{json}");
        assert!(json.contains(r#""session_close":null"#), "{json}");
    }

    // ---- #231: volume against the 20-session average ----------------------

    /// The hand-check the issue asks for: the ratio is the published window
    /// volume over the published ADV20.
    /// The filter bar's fields: dollar volume from the window's shares at
    /// the last price, and the cap, band and sector from the facts.
    #[test]
    fn the_profile_and_dollar_volume_fill_from_facts_and_volume() {
        let mut row = pre(&rolled()).unwrap();
        assert_eq!(row.dollar_vol, None, "no volume yet: unknown, not zero");
        apply_window_volume(&mut row, 1_500);
        assert_eq!(
            row.dollar_vol,
            Some((Decimal::from(1_500) * row.last).round_dp(0))
        );

        let fact = crate::facts::parse_fact(
            r#"{"as_of":"2026-12-04","market_cap_usd":"4500000000","cap_tier":"mid","sic_code":"3674","adv20":"1000"}"#,
        )
        .unwrap();
        apply_profile(&mut row, Some(&fact));
        assert_eq!(row.market_cap_usd, Some(dec("4500000000")));
        assert_eq!(row.cap_tier.as_deref(), Some("mid"));
        assert_eq!(row.sector.as_deref(), Some("Technology"));
        let json = serde_json::to_string(&row).unwrap();
        assert!(json.contains(r#""market_cap_usd":"4500000000""#), "{json}");
        assert!(json.contains(r#""sector":"Technology""#), "{json}");

        apply_profile(&mut row, None);
        assert_eq!(
            (row.market_cap_usd, row.cap_tier.clone(), row.sector.clone()),
            (None, None, None)
        );
    }

    #[test]
    fn vol_x_adv20_is_the_window_volume_over_the_adv20() {
        let mut row = pre(&rolled()).unwrap();
        apply_window_volume(&mut row, 1_500_000);
        apply_adv20(&mut row, Some(dec("6000000")));

        assert_eq!(row.vol_x_adv20, Some(dec("0.25")));
        assert_eq!(row.adv20, Some(dec("6000000")));
    }

    /// The facts and the volume come from different reads; whichever lands
    /// first, the ratio is the same.
    #[test]
    fn the_ratio_does_not_depend_on_which_input_arrives_first() {
        let mut a = pre(&rolled()).unwrap();
        apply_window_volume(&mut a, 2_000);
        apply_adv20(&mut a, Some(dec("3000")));
        let mut b = pre(&rolled()).unwrap();
        apply_adv20(&mut b, Some(dec("3000")));
        apply_window_volume(&mut b, 2_000);

        assert_eq!(a.vol_x_adv20, b.vol_x_adv20);
        assert_eq!(a.vol_x_adv20, Some(dec("0.6667")));
        assert_eq!(a.vol_frac_prev_day, b.vol_frac_prev_day);
    }

    /// Unknown on either side is unknown, never zero: a symbol without 20
    /// sessions of prints has no average to compare against, and a window
    /// with no volume read has nothing to compare.
    #[test]
    fn an_unknown_side_leaves_the_ratio_unknown() {
        let mut no_adv = pre(&rolled()).unwrap();
        apply_window_volume(&mut no_adv, 2_000);
        apply_adv20(&mut no_adv, None);
        assert_eq!(no_adv.vol_x_adv20, None);

        let mut no_vol = pre(&rolled()).unwrap();
        apply_adv20(&mut no_vol, Some(dec("3000")));
        assert_eq!(no_vol.vol_x_adv20, None);

        let mut zero_adv = pre(&rolled()).unwrap();
        apply_window_volume(&mut zero_adv, 2_000);
        apply_adv20(&mut zero_adv, Some(Decimal::ZERO));
        assert_eq!(zero_adv.vol_x_adv20, None, "refused, not divided by");
    }

    #[test]
    fn the_ratio_and_its_base_are_published_as_decimal_strings() {
        let mut row = pre(&rolled()).unwrap();
        apply_window_volume(&mut row, 1_500_000);
        apply_adv20(&mut row, Some(dec("6000000")));

        let json = serde_json::to_string(&row).unwrap();
        assert!(json.contains(r#""adv20":"6000000""#), "{json}");
        assert!(json.contains(r#""vol_x_adv20":"0.25""#), "{json}");
        assert!(!json.contains("rvol"), "not RVOL: {json}");
    }

    // ---- #227: the regular and after-hours boards -------------------------

    /// After the close: closed at 110 today, 100 yesterday, trading 112.20.
    fn after_close() -> SnapshotFacts {
        SnapshotFacts {
            last: Some(dec("112.20")),
            daily_close: Some(dec("110.00")),
            ..rolled()
        }
    }

    /// The after-hours move and the gap are different numbers from the same
    /// snapshot: +2% since today's close, +12.2% since yesterday's.
    #[test]
    fn after_hours_measures_against_todays_close_and_keeps_the_gap_on_yesterdays() {
        let row = row_at(&after_close(), Window::AfterHours).unwrap();

        assert_eq!(row.session_close, Some(dec("110.00")));
        assert_eq!(row.chg_vs_close_pct, Some(dec("2")));
        assert_eq!(row.prev_close, dec("100.00"));
        assert_eq!(row.gap_pct, dec("12.2"));
        assert_eq!(row.move_pct, dec("2"), "after hours ranks by the change");
    }

    /// During the session `dailyBar.c` is the running price, so the formula
    /// would print about zero for every row. The column stays empty instead.
    #[test]
    fn no_board_but_after_hours_publishes_a_change_vs_close() {
        for window in [Window::PreMarket, Window::Regular] {
            let row = row_at(&after_close(), window).unwrap();

            assert_eq!(row.session_close, None, "{window:?}");
            assert_eq!(row.chg_vs_close_pct, None, "{window:?}");
            assert_eq!(row.move_pct, row.gap_pct, "{window:?} ranks by the gap");
        }
    }

    /// A symbol whose daily bar is not today's did not trade in today's
    /// session: there is no close to measure from, so it has no after-hours
    /// move. Its stale bar's close would be yesterday's — the session shift
    /// this column exists to avoid.
    #[test]
    fn after_hours_without_todays_bar_is_unrankable() {
        let facts = SnapshotFacts {
            daily_is_today: false,
            ..after_close()
        };

        assert_eq!(row_at(&facts, Window::AfterHours), None);
        assert!(row_at(&facts, Window::Regular).is_some());
    }

    #[test]
    fn a_zero_close_is_refused_rather_than_divided_by() {
        let facts = SnapshotFacts {
            daily_close: Some(Decimal::ZERO),
            ..after_close()
        };

        assert_eq!(row_at(&facts, Window::AfterHours), None);
    }

    /// The after-hours board ranks the move since the close: a name up 50%
    /// on the day but flat since 16:00 is not an after-hours mover.
    #[test]
    fn after_hours_ranks_by_the_move_since_the_close_not_the_gap() {
        let day_mover = row_at(
            &SnapshotFacts {
                symbol: "DAY".to_string(),
                last: Some(dec("150.10")),
                daily_close: Some(dec("150.00")),
                ..rolled()
            },
            Window::AfterHours,
        )
        .unwrap();
        let late_mover = row_at(
            &SnapshotFacts {
                symbol: "LATE".to_string(),
                last: Some(dec("95.00")),
                daily_close: Some(dec("100.00")),
                ..rolled()
            },
            Window::AfterHours,
        )
        .unwrap();

        let ranked = rank(vec![day_mover.clone(), late_mover.clone()], 1);
        assert_eq!(ranked[0].symbol, "LATE");

        let regular = rank(
            vec![
                row_at(
                    &SnapshotFacts {
                        symbol: "DAY".into(),
                        last: Some(dec("150.10")),
                        daily_close: Some(dec("150.00")),
                        ..rolled()
                    },
                    Window::Regular,
                )
                .unwrap(),
                row_at(
                    &SnapshotFacts {
                        symbol: "LATE".into(),
                        last: Some(dec("95.00")),
                        daily_close: Some(dec("100.00")),
                        ..rolled()
                    },
                    Window::Regular,
                )
                .unwrap(),
            ],
            1,
        );
        assert_eq!(regular[0].symbol, "DAY", "the regular board ranks the gap");
    }

    /// The captured end-of-day snapshot (`snapshots_after_close_2026-10-16`),
    /// read as the last after-hours pass would read it. Hand-checked: AAPL
    /// closed at 343.46 (the 16:00:00 closing cross) and last traded 342.62,
    /// so (342.62 − 343.46) / 343.46 = −0.2446%; against Thursday's 342 the
    /// gap is +0.1813%.
    #[test]
    fn a_captured_after_close_snapshot_reads_as_the_vendor_printed_it() {
        let body = include_str!("../tests/fixtures/alpaca/snapshots_after_close_2026-10-16.json");
        let friday = chrono::NaiveDate::from_ymd_opt(2026, 10, 16).unwrap();
        let facts = crate::vendor::parse_snapshots(body, friday).unwrap();
        let row = |sym: &str| {
            let f = facts.iter().find(|f| f.symbol == sym).unwrap();
            row_at(f, Window::AfterHours).unwrap()
        };

        let aapl = row("AAPL");
        assert_eq!(aapl.last, dec("342.62"));
        assert_eq!(aapl.session_close, Some(dec("343.46")));
        assert_eq!(aapl.chg_vs_close_pct, Some(dec("-0.2446")));
        assert_eq!(aapl.prev_close, dec("342"));
        assert_eq!(aapl.gap_pct, dec("0.1813"));

        let tsla = row("TSLA");
        assert_eq!(tsla.chg_vs_close_pct, Some(dec("-0.6371")));
        assert_eq!(tsla.gap_pct, dec("-2.7536"));

        // SOXL's latest "trade" is the official-close message (condition M)
        // the Arca tape sends at 20:00:00, at the close's own price. It reads
        // as no move; the window has ended by then in any case.
        assert_eq!(row("SOXL").chg_vs_close_pct, Some(Decimal::ZERO));
    }
}
