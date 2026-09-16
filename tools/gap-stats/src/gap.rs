//! Overnight gap statistics as pure arithmetic over completed sessions.
//!
//! Nothing here reads a database or a clock, so the whole computation is
//! testable without either.

use rust_decimal::Decimal;

/// One completed regular-hours session's opening and closing print.
#[derive(Debug, Clone, PartialEq)]
pub struct SessionClose {
    /// Session date, as whatever integer day key the caller derives. Used only
    /// for grouping and provenance, never arithmetic.
    pub session_date: i64,
    pub open_px: Decimal,
    pub close_px: Decimal,
}

/// Signed overnight gap percentages: `(open - prev_close) / prev_close * 100`.
///
/// Negative is a downward gap, which is the direction that jumps a long's stop.
/// The first session contributes nothing — it has no predecessor — so N
/// sessions yield at most N-1 gaps.
///
/// A zero previous close is skipped rather than producing an infinity or a
/// panic. It means the vendor handed us a session we cannot reason about, and a
/// fabricated value here would flow all the way into a number that refuses
/// orders.
pub fn overnight_gaps(sessions: &[SessionClose]) -> Vec<Decimal> {
    let hundred = Decimal::from(100);
    sessions
        .windows(2)
        .filter_map(|w| {
            let prev_close = w[0].close_px;
            if prev_close.is_zero() {
                return None;
            }
            Some((w[1].open_px - prev_close) / prev_close * hundred)
        })
        .collect()
}

/// Nearest-rank percentiles over the gap distribution.
#[derive(Debug, Clone, PartialEq)]
pub struct Percentiles {
    /// The 1st percentile — the WORST tail, and the figure this feature gates
    /// on. Not the median, and not an average: the point is the fat tail that
    /// the stop distance fails to describe.
    pub p1: Decimal,
    pub p5: Decimal,
    pub p50: Decimal,
    /// The 99th percentile — the worst UPWARD gap, which is the tail that
    /// jumps a short's stop (#106). The mirror of `p1`: the same rank counted
    /// from the top, so over a small sample it is the largest gap exactly as
    /// `p1` is the smallest.
    pub p99: Decimal,
}

/// `None` for an empty sample.
///
/// A zero would be indistinguishable from "this instrument never gaps", which
/// is the exact opposite of "we have no idea", and the caller's whole job is to
/// keep those two apart.
pub fn percentiles(gaps: &[Decimal]) -> Option<Percentiles> {
    if gaps.is_empty() {
        return None;
    }
    let mut sorted = gaps.to_vec();
    sorted.sort();
    let pick = |pct: usize| -> Decimal {
        // Nearest-rank over the ASCENDING series, so p1 lands on the worst
        // losses rather than the best gains.
        let rank = (pct * sorted.len()).div_ceil(100).max(1);
        sorted[rank - 1]
    };
    let tail_rank = sorted.len().div_ceil(100).max(1);
    Some(Percentiles {
        p1: pick(1),
        p5: pick(5),
        p50: pick(50),
        p99: sorted[sorted.len() - tail_rank],
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(s: &str) -> Decimal {
        Decimal::from_str_exact(s).unwrap()
    }

    fn session(date: i64, open: &str, close: &str) -> SessionClose {
        SessionClose {
            session_date: date,
            open_px: d(open),
            close_px: d(close),
        }
    }

    #[test]
    fn a_gap_is_open_against_the_previous_close_not_the_same_session() {
        let s = vec![session(1, "100", "110"), session(2, "99", "105")];
        // (99 - 110) / 110 * 100 = -10
        assert_eq!(overnight_gaps(&s), vec![d("-10")]);
    }

    #[test]
    fn a_single_session_yields_no_gaps() {
        assert!(overnight_gaps(&[session(1, "100", "110")]).is_empty());
    }

    #[test]
    fn an_upward_gap_is_positive() {
        let s = vec![session(1, "100", "100"), session(2, "105", "105")];
        assert_eq!(overnight_gaps(&s), vec![d("5")]);
    }

    #[test]
    fn a_zero_previous_close_is_skipped_rather_than_dividing_by_zero() {
        let s = vec![session(1, "100", "0"), session(2, "50", "50")];
        assert!(overnight_gaps(&s).is_empty());
    }

    #[test]
    fn percentiles_pick_the_nearest_rank_and_p1_is_the_worst_tail() {
        let gaps: Vec<Decimal> = (1..=100).map(|i| Decimal::from(-i)).collect();
        let p = percentiles(&gaps).unwrap();
        assert_eq!(p.p1, d("-100"), "p1 must be the WORST tail, not the best");
        assert_eq!(p.p5, d("-96"));
        assert_eq!(p.p50, d("-51"));
    }

    #[test]
    fn p99_is_the_worst_upward_gap_mirroring_p1() {
        // -100..=-1 and +1..=+100: 200 gaps, so each tail is rank 2.
        let gaps: Vec<Decimal> = (1..=100)
            .flat_map(|i| [Decimal::from(-i), Decimal::from(i)])
            .collect();
        let p = percentiles(&gaps).unwrap();
        assert_eq!(p.p1, d("-99"));
        assert_eq!(p.p99, d("99"), "p99 must be the worst UPWARD tail");
    }

    #[test]
    fn an_instrument_that_gaps_up_harder_than_down_shows_it_in_p99() {
        // The review's inverse-ETF shape: downside tail -8, upside tail +20.
        let mut gaps: Vec<Decimal> = vec![d("-8"), d("20")];
        gaps.extend((0..98).map(|_| d("0.5")));
        let p = percentiles(&gaps).unwrap();
        assert_eq!(p.p1, d("-8"));
        assert_eq!(p.p99, d("20"));
    }

    #[test]
    fn percentiles_of_nothing_is_none_rather_than_zero() {
        assert!(
            percentiles(&[]).is_none(),
            "zero would read as 'this instrument never gaps'"
        );
    }
}
