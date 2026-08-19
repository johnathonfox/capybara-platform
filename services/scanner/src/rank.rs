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

use rust_decimal::Decimal;
use serde::Serialize;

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
/// would break silently the day it changed.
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
    /// Volume accumulated in today's session so far.
    ///
    /// Not available from the snapshot during pre-market: `dailyBar` is still
    /// yesterday's until 09:30, so its `v` is yesterday's FULL volume and using
    /// it would be wildly wrong. This is therefore left `None` by
    /// [`row_from`] and filled afterwards by [`apply_session_volume`] from
    /// separately-fetched intraday bars, for the ranked rows only — 300 symbols
    /// is one small request, where the whole universe would be many.
    ///
    /// Stays `None` if that fetch found nothing, because most symbols genuinely
    /// do not trade pre-market (620 of 2,000 in a measured batch). Absent, not
    /// zero: `0` would assert a quiet book we did not observe.
    pub premkt_vol: Option<u64>,
    /// Session volume so far as a fraction of the reference day's FULL volume.
    ///
    /// **This is not relative volume** and must not be labelled RVOL. True
    /// rvol compares against an average of the same window on prior days, and
    /// that needs a per-symbol baseline this scan does not build. Naming it
    /// what it is, is the whole point.
    #[serde(with = "opt_dec_str")]
    pub vol_frac_prev_day: Option<Decimal>,
    #[serde(with = "opt_dec_str")]
    pub spread_pct: Option<Decimal>,
    pub reference: Reference,
    /// The reference day's full volume, kept so [`apply_session_volume`] can
    /// compute the fraction later without re-reading the snapshot. Not
    /// published: it is an intermediate, and a column nobody asked for.
    #[serde(skip)]
    pub reference_volume: Option<u64>,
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

/// Build a row, or `None` if the symbol cannot be honestly ranked.
///
/// Unrankable is a real outcome, not an error: a listing with no previous
/// close has an *unknown* gap, and there is no defensible number to show. The
/// caller counts these and publishes the count, so "nothing gapped" and "we
/// could not tell" stay distinguishable.
pub fn row_from(f: &SnapshotFacts) -> Option<ScanRow> {
    let last = f.last?;

    // A reference close from weeks ago is not a previous close. Ranking it
    // against a `latestTrade` frozen at some other past date produces a huge,
    // entirely fictional gap — and because it is huge, it sorts straight to the
    // top of the board.
    if f.daily_is_stale {
        return None;
    }

    let (prev_close, reference, premkt_vol, reference_volume) = if f.daily_is_today {
        (
            f.prev_close?,
            Reference::PrevDaily,
            f.daily_volume,
            f.prev_volume,
        )
    } else {
        // The daily bar IS the last completed session, so it carries the
        // reference close. Today's volume is unknown rather than zero.
        (f.daily_close?, Reference::Daily, None, f.daily_volume)
    };

    // A zero previous close means the vendor gave us nothing usable, and
    // dividing by it would produce a meaningless number rather than fail.
    if prev_close.is_zero() {
        return None;
    }

    let hundred = Decimal::from(100);
    let gap_pct = pct((last - prev_close) / prev_close * hundred);

    let vol_frac_prev_day = match (premkt_vol, reference_volume) {
        (Some(v), Some(base)) if base > 0 => Some(pct(Decimal::from(v) / Decimal::from(base))),
        _ => None,
    };

    Some(ScanRow {
        symbol: f.symbol.clone(),
        last,
        prev_close,
        gap_pct,
        premkt_vol,
        vol_frac_prev_day,
        spread_pct: spread_pct(f.bid, f.ask),
        reference,
        reference_volume,
    })
}

/// Fill in session volume measured separately, and the fraction that depends
/// on it.
///
/// Separate from [`row_from`] because the two come from different vendor
/// endpoints at different costs: the gap is in the snapshot every symbol
/// already needs, while volume during pre-market requires intraday bars and is
/// therefore fetched only for the rows that will be shown.
pub fn apply_session_volume(row: &mut ScanRow, volume: u64) {
    row.premkt_vol = Some(volume);
    row.vol_frac_prev_day = match row.reference_volume {
        Some(base) if base > 0 => Some(pct(Decimal::from(volume) / Decimal::from(base))),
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

/// Rank by the size of the move regardless of direction, then truncate.
///
/// Absolute gap, because a scanner that showed only gainers would hide half
/// the movers — and the operator filters direction in the UI. Ties break on
/// symbol so the same input always produces the same board (CLAUDE.md
/// determinism); an unstable order would make two identical scans look like a
/// change.
pub fn rank(mut rows: Vec<ScanRow>, top_n: usize) -> Vec<ScanRow> {
    rows.sort_by(|a, b| {
        b.gap_pct
            .abs()
            .cmp(&a.gap_pct.abs())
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn dec(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// A symbol whose daily bar HAS rolled to today: 100.00 yesterday,
    /// trading 110.00 pre-market, 1M of a normal 50M day done.
    fn rolled() -> SnapshotFacts {
        SnapshotFacts {
            symbol: "ABCD".to_string(),
            last: Some(dec("110.00")),
            daily_close: Some(dec("110.00")),
            daily_volume: Some(1_000_000),
            daily_is_today: true,
            daily_is_stale: false,
            prev_close: Some(dec("100.00")),
            prev_volume: Some(50_000_000),
            bid: Some(dec("109.90")),
            ask: Some(dec("110.10")),
        }
    }

    #[test]
    fn gap_uses_prev_daily_when_the_daily_bar_is_todays() {
        let row = row_from(&rolled()).unwrap();

        assert_eq!(row.reference, Reference::PrevDaily);
        assert_eq!(row.prev_close, dec("100.00"));
        assert_eq!(row.gap_pct, dec("10"));
        assert_eq!(row.premkt_vol, Some(1_000_000));
        assert_eq!(row.vol_frac_prev_day, Some(dec("0.02")));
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

        let row = row_from(&facts).unwrap();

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

        let row = row_from(&facts).unwrap();

        assert_eq!(row.premkt_vol, None);
        assert_eq!(row.vol_frac_prev_day, None);
    }

    /// Pre-market volume arrives from a different endpoint than the gap, so it
    /// is applied after ranking — and the fraction has to follow it.
    #[test]
    fn applying_session_volume_also_recomputes_the_fraction() {
        let mut row = row_from(&SnapshotFacts {
            daily_is_today: false,
            daily_close: Some(dec("100.00")),
            daily_volume: Some(50_000_000),
            ..rolled()
        })
        .unwrap();
        assert_eq!(row.premkt_vol, None, "unknown before the second fetch");

        apply_session_volume(&mut row, 5_000_000);

        assert_eq!(row.premkt_vol, Some(5_000_000));
        assert_eq!(row.vol_frac_prev_day, Some(dec("0.1")));
    }

    /// A symbol whose reference day recorded no volume cannot produce a
    /// fraction. Reporting one would be division by a number we do not have.
    #[test]
    fn a_zero_reference_volume_yields_no_fraction_not_an_error() {
        let mut row = row_from(&SnapshotFacts {
            daily_is_today: false,
            daily_close: Some(dec("100.00")),
            daily_volume: Some(0),
            ..rolled()
        })
        .unwrap();

        apply_session_volume(&mut row, 1_000);

        assert_eq!(row.premkt_vol, Some(1_000));
        assert_eq!(row.vol_frac_prev_day, None);
    }

    #[test]
    fn losers_are_ranked_by_the_size_of_the_move_not_its_sign() {
        let down = row_from(&SnapshotFacts {
            symbol: "DOWN".to_string(),
            last: Some(dec("50.00")),
            ..rolled()
        })
        .unwrap();
        let up = row_from(&rolled()).unwrap();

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
            row_from(&SnapshotFacts {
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
            row_from(&SnapshotFacts {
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

        assert_eq!(row_from(&facts), None);
    }

    #[test]
    fn a_symbol_with_no_last_trade_is_unrankable() {
        let facts = SnapshotFacts {
            last: None,
            ..rolled()
        };

        assert_eq!(row_from(&facts), None);
    }

    /// A new listing has no previous close, so its gap is unknown. There is no
    /// honest number to print, so it is not ranked at all.
    #[test]
    fn a_missing_reference_close_is_unrankable_rather_than_zero() {
        let facts = SnapshotFacts {
            prev_close: None,
            ..rolled()
        };

        assert_eq!(row_from(&facts), None);
    }

    #[test]
    fn a_zero_reference_close_is_refused_rather_than_divided_by() {
        let facts = SnapshotFacts {
            prev_close: Some(Decimal::ZERO),
            ..rolled()
        };

        assert_eq!(row_from(&facts), None);
    }

    #[test]
    fn spread_is_a_percentage_of_the_mid() {
        let row = row_from(&rolled()).unwrap();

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

        assert_eq!(row_from(&facts).unwrap().spread_pct, None);
    }

    #[test]
    fn a_missing_quote_reports_no_spread_and_still_ranks() {
        let facts = SnapshotFacts {
            bid: None,
            ask: None,
            ..rolled()
        };

        let row = row_from(&facts).unwrap();

        assert_eq!(row.spread_pct, None);
        assert_eq!(row.gap_pct, dec("10"));
    }

    /// CLAUDE.md principle 4. A `serde_json::Number` is an f64, so a `Decimal`
    /// serialized as a number would put float drift on our own wire — the
    /// values must be quoted strings.
    #[test]
    fn money_serializes_as_decimal_strings_never_json_numbers() {
        let row = row_from(&rolled()).unwrap();

        let json = serde_json::to_string(&row).unwrap();

        assert!(json.contains(r#""last":"110.00""#), "{json}");
        assert!(json.contains(r#""prev_close":"100.00""#), "{json}");
        assert!(json.contains(r#""gap_pct":"10""#), "{json}");
        assert!(json.contains(r#""reference":"prev_daily""#), "{json}");
        // Volume is a share count, not money — an integer is correct there.
        assert!(json.contains(r#""premkt_vol":1000000"#), "{json}");
    }

    /// The same move must serialize identically however the vendor happened to
    /// quote the price, or two identical boards differ byte-for-byte.
    #[test]
    fn a_derived_percentage_does_not_inherit_the_quoting_scale() {
        let coarse = row_from(&SnapshotFacts {
            last: Some(dec("110.0")),
            prev_close: Some(dec("100.0")),
            ..rolled()
        })
        .unwrap();
        let fine = row_from(&SnapshotFacts {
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

        let json = serde_json::to_string(&row_from(&facts).unwrap()).unwrap();

        assert!(json.contains(r#""spread_pct":null"#), "{json}");
    }
}
