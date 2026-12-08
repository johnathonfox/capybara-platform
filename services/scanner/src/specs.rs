//! The scanner's side of `ScanSpec` (#229): what a [`ScanRow`] exposes to a
//! spec, and which rows get their window volume read.

use std::collections::HashSet;

use contracts::scan::{
    self, AnyField, Direction, NumericField, Predicate, ScanSpec, ScanValues, Sort, TextField,
};
use rust_decimal::Decimal;

use crate::rank::ScanRow;

/// Symbols per window-volume request: a comma-joined list in the URL, as the
/// default board's 300 always were.
pub const VOLUME_CHUNK: usize = 300;
/// The most symbols whose window volume one pass reads: five requests (each
/// paged by span) beside the seven snapshot calls. A spec whose volume
/// predicate reaches past them counts the rest unmeasured.
pub const VOLUME_MAX: usize = 1_500;
/// Each spec's volume candidates: this many times its limit.
const CANDIDATE_FACTOR: usize = 3;

impl ScanValues for ScanRow {
    fn symbol(&self) -> &str {
        &self.symbol
    }

    fn number(&self, field: NumericField) -> Option<Decimal> {
        match field {
            NumericField::MovePct => Some(self.move_pct),
            NumericField::AbsMovePct => Some(self.move_pct.abs()),
            NumericField::GapPct => Some(self.gap_pct),
            NumericField::Last => Some(self.last),
            NumericField::WindowVol => self.window_vol.map(Decimal::from),
            NumericField::DollarVol => self.dollar_vol,
            NumericField::VolXAdv20 => self.vol_x_adv20,
            NumericField::Adv20 => self.adv20,
            NumericField::SpreadPct => self.spread_pct,
            NumericField::MarketCapUsd => self.market_cap_usd,
            NumericField::HaltsToday => self.halt.as_ref().map(|h| Decimal::from(h.halts_today)),
        }
    }

    fn text(&self, field: TextField) -> Option<&str> {
        match field {
            TextField::CapTier => self.cap_tier.as_deref(),
            TextField::Sector => self.sector.as_deref(),
            TextField::HaltState => self.halt.as_ref().map(|h| h.state),
        }
    }
}

/// `spec` with its volume-dependent parts taken out: the predicates that
/// need the window volume dropped, a volume sort replaced by size of move,
/// and the limit widened to the candidate count.
fn without_volume(spec: &ScanSpec) -> ScanSpec {
    let mut s = spec.clone();
    s.conditions.retain(|p| match p {
        Predicate::Compare { field, .. } => !field.needs_volume(),
        Predicate::Exists {
            field: AnyField::Numeric(f),
            ..
        } => !f.needs_volume(),
        _ => true,
    });
    if s.sort.field.needs_volume() {
        s.sort = Sort {
            field: NumericField::AbsMovePct,
            direction: Direction::Desc,
        };
    }
    s.limit = spec.limit * CANDIDATE_FACTOR;
    s
}

/// The symbols to read window volume for, in priority order: the default
/// board's, then each volume-reading spec's leading candidates (its other
/// predicates applied, sorted as it sorts, or by size of move when it sorts
/// on volume). Deduplicated, at most [`VOLUME_MAX`].
pub fn volume_candidates(specs: &[ScanSpec], rows: &[ScanRow], default: &[String]) -> Vec<String> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<String> = Vec::new();
    let mut push = |s: &str, out: &mut Vec<String>| {
        if out.len() < VOLUME_MAX && seen.insert(s.to_string()) {
            out.push(s.to_string());
        }
    };
    for s in default {
        push(s, &mut out);
    }
    for spec in specs.iter().filter(|s| s.needs_volume()) {
        let lead = scan::evaluate(&without_volume(spec), rows);
        for r in &lead.rows {
            push(&r.symbol, &mut out);
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::rank::{apply_window_volume, row_from, SnapshotFacts};
    use crate::Window;
    use rust_decimal_macros::dec;

    fn row(sym: &str, last: Decimal, prev: Decimal) -> ScanRow {
        let f = SnapshotFacts {
            symbol: sym.into(),
            last: Some(last),
            prev_close: Some(prev),
            ..crate::rank::tests_support::rolled()
        };
        row_from(&f, Window::PreMarket, 4 * 60).unwrap()
    }

    #[test]
    fn a_row_answers_for_every_field() {
        let mut r = row("A", dec!(110), dec!(100));
        assert_eq!(r.number(NumericField::MovePct), Some(dec!(10)));
        assert_eq!(r.number(NumericField::AbsMovePct), Some(dec!(10)));
        assert_eq!(
            r.number(NumericField::DollarVol),
            None,
            "volume not read yet"
        );
        apply_window_volume(&mut r, 1_000);
        assert_eq!(r.number(NumericField::WindowVol), Some(dec!(1000)));
        assert_eq!(r.number(NumericField::DollarVol), Some(dec!(110000)));
        assert_eq!(r.text(TextField::HaltState), None);
        assert_eq!(r.number(NumericField::HaltsToday), None);
        let d = row("D", dec!(90), dec!(100));
        assert_eq!(d.number(NumericField::AbsMovePct), Some(dec!(10)));
        assert_eq!(d.number(NumericField::MovePct), Some(dec!(-10)));
    }

    #[test]
    fn volume_candidates_put_the_default_board_first_and_dedupe() {
        let rows: Vec<ScanRow> = (0..50)
            .map(|i| row(&format!("S{i:02}"), Decimal::from(100 + i), dec!(100)))
            .collect();
        let specs = vec![
            scan::preset("gappers-up").unwrap(),      // needs volume
            scan::preset("big-caps-moving").unwrap(), // does not
        ];
        let default = vec!["S01".to_string(), "S49".to_string()];
        let out = volume_candidates(&specs, &rows, &default);
        assert_eq!(&out[..2], &["S01".to_string(), "S49".to_string()]);
        // gappers-up: move >= 5 and last >= 1 leaves S05..S49, sorted by
        // move descending; S49 is not repeated.
        assert_eq!(out[2], "S48");
        assert_eq!(out.iter().filter(|s| *s == "S49").count(), 1);
        assert_eq!(out.len(), 2 + 44, "45 candidates, one already listed");
    }

    #[test]
    fn a_volume_sort_leads_by_size_of_move() {
        let spec = scan::preset("volume-surge").unwrap();
        let w = without_volume(&spec);
        assert_eq!(w.sort.field, NumericField::AbsMovePct);
        assert!(w.conditions.is_empty());
        assert_eq!(w.limit, spec.limit * CANDIDATE_FACTOR);
    }
}
