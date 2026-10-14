//! The strategy id a brief's specs are filed under, decided by US and not by
//! the model. Shared by agent-runner's factory and core-api, which fixes a
//! strategy brief's lineage when the operator creates it (DECISIONS 22), so
//! both always compute the same id.
//!
//! # Why the architect no longer names its own strategy
//!
//! The registry keys on `id`, and versions accumulate only when successive
//! runs produce the SAME id. Letting the model choose meant they usually did
//! not. One BTC brief, run hourly with an unchanged objective, produced
//! `btc-1h-mean-reversion-tight-risk`, `btc-1h-zscore-mean-reversion`,
//! `btc-1h-zscore-mean-reversion-tight` and
//! `btc-usd-1h-mean-reversion-tight-risk` — four lineages, one version each,
//! all the same idea, sitting beside a `btc-trend-breakout-conservative` that
//! reached 17 versions purely because the model kept re-picking that phrasing.
//!
//! A registry drifting toward one-version-per-run cannot answer the question
//! it exists to answer: did this week's attempt beat last week's? So the id is
//! derived from the brief, which is stable, rather than from model output,
//! which is not. The model still writes `name` — the human-readable label —
//! where variation costs nothing.
//!
//! # Why the objective is folded in
//!
//! Deriving from `instrument_id` alone would merge two different briefs for
//! the same instrument into one lineage, interleaving unrelated strategies
//! under a single id and making the version history meaningless in a subtler
//! way than the sprawl it replaces. The objective digest keeps distinct briefs
//! distinct while keeping a repeated brief identical run to run.
//!
//! An operator can always set `strategy_id` in `factory_schedule.yaml` to get
//! a readable lineage name; the derivation is the fallback, not the intent.

/// Longest id the spec schema accepts (`^[a-z0-9][a-z0-9-]{2,63}$`).
const MAX_ID_LEN: usize = 64;
/// Longest id strategy-controller can deploy: a Deployment named
/// `bot-runtime-<id>` must fit a 63-character DNS label (12 for the prefix).
pub const MAX_DEPLOYABLE_LEN: usize = contracts::brief_ops::MAX_DEPLOYABLE_STRATEGY_ID_LEN;
/// Hex digits of objective digest appended to a derived id.
const DIGEST_HEX: usize = 4;

/// Lowercase, replacing every run of non-alphanumerics with a single `-`.
/// `BTC-USD.X` -> `btc-usd-x`, `SOXS.US` -> `soxs-us`.
fn slug(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut pending_dash = false;
    for ch in text.chars() {
        if ch.is_ascii_alphanumeric() {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(ch.to_ascii_lowercase());
        } else {
            pending_dash = true;
        }
    }
    out
}

/// The lineage id for a brief.
///
/// `explicit` wins when the operator named the lineage in the schedule.
/// Otherwise it is `<instrument-slug>-<objective-digest>`, which is stable for
/// an unchanged brief and distinct for a changed one.
///
/// The result always satisfies the spec schema's `^[a-z0-9][a-z0-9-]{2,63}$`:
/// an explicit value is slugged too rather than trusted, because a schema
/// rejection here would fail the whole brief for a typo in a config file.
pub fn lineage_id(instrument_id: &str, objective: &str, explicit: Option<&str>) -> String {
    let mut id = match explicit {
        Some(name) if !slug(name).is_empty() => slug(name),
        _ => format!(
            "{}-{:0width$x}",
            slug(instrument_id),
            common::digest::fnv1a(objective) & 0xffff,
            width = DIGEST_HEX
        ),
    };
    id.truncate(MAX_ID_LEN);
    // A LEADING dash is a hard rejection — the pattern demands `[a-z0-9]`
    // first — and it is reachable whenever the instrument id slugs to nothing,
    // leaving just `-<digest>`. A trailing dash is legal mid-pattern but ugly,
    // and a too-short id is another rejection. All three are only reachable
    // from a degenerate instrument id, so repair rather than fail the brief:
    // losing a whole cycle's work to a malformed config string would be a
    // worse outcome than an ugly id.
    while id.starts_with('-') {
        id.remove(0);
    }
    while id.ends_with('-') {
        id.pop();
    }
    while id.len() < 3 {
        id.push('0');
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_same_brief_always_derives_the_same_id() {
        let a = lineage_id("BTC-USD.X", "mean-reversion on the 1h timeframe", None);
        let b = lineage_id("BTC-USD.X", "mean-reversion on the 1h timeframe", None);
        assert_eq!(a, b, "a repeated brief must land in the same lineage");
        assert!(a.starts_with("btc-usd-x-"), "got {a}");
    }

    /// The whole point: two briefs on ONE instrument must not merge. Deriving
    /// from the instrument alone would interleave unrelated strategies under a
    /// single id, which is a quieter version of the sprawl this replaces.
    #[test]
    fn two_objectives_on_one_instrument_get_different_lineages() {
        let reversion = lineage_id("BTC-USD.X", "mean-reversion, tight risk", None);
        let breakout = lineage_id("BTC-USD.X", "trend-following breakout", None);
        assert_ne!(reversion, breakout);
    }

    #[test]
    fn an_explicit_lineage_name_wins() {
        let id = lineage_id(
            "SOXS.US",
            "anything at all",
            Some("soxs-intraday-reversion"),
        );
        assert_eq!(id, "soxs-intraday-reversion");
    }

    /// An explicit value is slugged, not trusted — `SOXS Intraday` in a config
    /// file must not reach the schema with spaces and fail the brief.
    #[test]
    fn an_explicit_name_is_slugged_not_trusted() {
        let id = lineage_id("SOXS.US", "x", Some("SOXS Intraday Reversion"));
        assert_eq!(id, "soxs-intraday-reversion");
    }

    /// strategy-controller names a bot `bot-runtime-<id>` and refuses an id
    /// that would overflow a 63-character DNS label, so a derived id must
    /// stay deployable for every instrument a bot may trade.
    #[test]
    fn derived_ids_for_every_registry_instrument_are_deployable() {
        let registry = contracts::registry::Registry::load_default().unwrap();
        for i in registry.iter() {
            let id = lineage_id(&i.id, "any objective at all", None);
            assert!(id.len() <= MAX_DEPLOYABLE_LEN, "{id} ({})", id.len());
        }
    }

    /// Every derived id must satisfy `^[a-z0-9][a-z0-9-]{2,63}$` — the spec
    /// schema rejects anything else, and a rejection here loses the brief.
    #[test]
    fn derived_ids_satisfy_the_spec_schema_pattern() {
        let cases = [
            lineage_id("BTC-USD.X", "objective", None),
            lineage_id("SOXS.US", "objective", None),
            lineage_id("...", "objective", None),
            lineage_id("A", "objective", None),
            lineage_id("X", "o", Some("!!!")),
            lineage_id(&"z".repeat(200), "objective", None),
        ];
        for id in cases {
            assert!((3..=64).contains(&id.len()), "length out of range: {id:?}");
            let first = id.chars().next().unwrap();
            assert!(
                first.is_ascii_lowercase() || first.is_ascii_digit(),
                "{id:?}"
            );
            assert!(
                id.chars()
                    .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-'),
                "{id:?}"
            );
            assert!(!id.ends_with('-'), "{id:?}");
        }
    }

    /// A lineage name core-api accepts is the lineage the pipeline names: a
    /// brief's version can never land outside its brief (DECISIONS 22).
    #[test]
    fn every_name_a_brief_may_give_is_used_as_given() {
        use contracts::brief_ops::strategy_id_shape;
        let names = [
            "abc",
            "msft-earnings-fade",
            "a1-b2-c3",
            "0x0",
            "a--b",
            "x-y",
            "btc-usd-x-1a2b",
            &"z".repeat(51),
        ];
        for n in names {
            if strategy_id_shape(n).is_ok() {
                assert_eq!(lineage_id("AAPL.US", "anything", Some(n)), n, "{n}");
            }
        }
        assert!(strategy_id_shape("a--b").is_err());
    }
}
