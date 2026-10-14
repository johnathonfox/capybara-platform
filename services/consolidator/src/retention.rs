//! Bounded retention for the raw market-data hypertables (BACKLOG `F-24`).
//!
//! The hypertables were compressed after 7 days and never deleted, on a host
//! whose disk is also the CI runner's and the image builder's. A full disk
//! stops Postgres, and with it the order path's ledger. The timescale-writer
//! design deferred retention "until disk pressure appears"
//! (`docs/superpowers/specs/2026-07-08-timescale-writer-design.md`); F-24 is
//! that pressure, foreseen.
//!
//! What may be dropped follows from who reads it:
//!
//! - `md_trades`: consolidator corrections and bar re-derivation, over each
//!   batch's own span (a Kafka replay reaches back at most the topic's
//!   retention, about 7 days), and `/marketdata/feeds` (minutes). No backtest
//!   reads ticks.
//! - `md_quotes`, `md_crypto_mid`: `/marketdata/feeds` only (minutes).
//! - `md_bars_1m` is **never** dropped here and has no knob: the promotion
//!   gate, the factory, gap-stats and the backfill's `--resume` check all read
//!   1095 days of bars, and a shorter retention would have the nightly backfill
//!   re-fetch three years every night only for retention to drop them again.
//!
//! The intervals are deploy config (`MD_RETENTION_*_DAYS`, set in the base
//! ConfigMap), applied on every start, not migration literals: a migration
//! cannot change its interval without a new migration.

use sqlx::PgPool;

/// The shortest retention accepted, in days. Technical, not a business knob:
/// a correction or a Kafka replay (Redpanda's default topic retention is 7
/// days) must still find the original prints to re-derive a bar, so a week or
/// less is refused.
pub const MIN_RETENTION_DAYS: i32 = 8;

/// Each droppable hypertable and the env var that bounds it. `md_bars_1m` is
/// deliberately absent (module doc).
pub const TABLES: [(&str, &str); 3] = [
    ("md_trades", "MD_RETENTION_TRADES_DAYS"),
    ("md_quotes", "MD_RETENTION_QUOTES_DAYS"),
    ("md_crypto_mid", "MD_RETENTION_CRYPTO_MID_DAYS"),
];

/// What one table's setting asks for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Retention {
    /// Unset, empty or `0`: keep everything (no retention policy).
    Keep,
    /// Drop chunks wholly older than this many days.
    Days(i32),
    /// Unparseable, negative, or under [`MIN_RETENTION_DAYS`]: refused, and
    /// the table's current policy is left as it is.
    Invalid(String),
}

/// Parse one `MD_RETENTION_*_DAYS` value.
pub fn parse(raw: Option<&str>) -> Retention {
    match raw.map(str::trim) {
        None | Some("") => Retention::Keep,
        Some(value) => match value.parse::<i32>() {
            Ok(0) => Retention::Keep,
            Ok(days) if days >= MIN_RETENTION_DAYS => Retention::Days(days),
            _ => Retention::Invalid(value.to_string()),
        },
    }
}

/// Every table's setting, read from the environment.
pub fn plan_from_env() -> Vec<(&'static str, Retention)> {
    TABLES
        .iter()
        .map(|(table, var)| (*table, parse(std::env::var(var).ok().as_deref())))
        .collect()
}

/// Make each table's retention policy match `plan`. Idempotent: a policy that
/// already drops after the configured interval is left alone, so a restart
/// does not churn the job.
pub async fn apply(pool: &PgPool, plan: &[(&'static str, Retention)]) -> Result<(), sqlx::Error> {
    for (table, retention) in plan {
        match retention {
            Retention::Keep => {
                sqlx::query("SELECT remove_retention_policy($1::regclass, if_exists => true)")
                    .bind(*table)
                    .execute(pool)
                    .await?;
                tracing::info!(table, days = "none", "market-data retention");
            }
            Retention::Days(days) => {
                let current: Option<bool> = sqlx::query_scalar(
                    "SELECT (config->>'drop_after')::interval = make_interval(days => $2) \
                     FROM timescaledb_information.jobs \
                     WHERE proc_name = 'policy_retention' AND hypertable_name = $1",
                )
                .bind(*table)
                .bind(*days)
                .fetch_optional(pool)
                .await?;
                if current != Some(true) {
                    sqlx::query("SELECT remove_retention_policy($1::regclass, if_exists => true)")
                        .bind(*table)
                        .execute(pool)
                        .await?;
                    sqlx::query(
                        "SELECT add_retention_policy($1::regclass, make_interval(days => $2))",
                    )
                    .bind(*table)
                    .bind(*days)
                    .execute(pool)
                    .await?;
                }
                tracing::info!(table, days, "market-data retention");
            }
            Retention::Invalid(value) => {
                tracing::error!(
                    table,
                    value = %value,
                    min_days = MIN_RETENTION_DAYS,
                    "market-data retention refused (not a whole number of days at or above the \
                     floor); the table's current policy is left as it is"
                );
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unset_empty_or_zero_keeps_everything() {
        assert_eq!(parse(None), Retention::Keep);
        assert_eq!(parse(Some("")), Retention::Keep);
        assert_eq!(parse(Some("  ")), Retention::Keep);
        assert_eq!(parse(Some("0")), Retention::Keep);
    }

    #[test]
    fn a_whole_number_of_days_at_or_above_the_floor_is_taken() {
        assert_eq!(parse(Some("30")), Retention::Days(30));
        assert_eq!(parse(Some(" 8 ")), Retention::Days(MIN_RETENTION_DAYS));
    }

    /// A week or less would drop prints a correction or a replay still needs.
    #[test]
    fn a_week_or_less_is_refused() {
        assert_eq!(parse(Some("7")), Retention::Invalid("7".into()));
        assert_eq!(parse(Some("1")), Retention::Invalid("1".into()));
        assert_eq!(parse(Some("-30")), Retention::Invalid("-30".into()));
        assert_eq!(parse(Some("30d")), Retention::Invalid("30d".into()));
        assert_eq!(parse(Some("1.5")), Retention::Invalid("1.5".into()));
    }

    /// Bars are read back 1095 days; they must never be droppable from here.
    #[test]
    fn bars_have_no_retention_knob() {
        assert!(TABLES.iter().all(|(table, _)| *table != "md_bars_1m"));
        assert_eq!(
            TABLES.map(|(table, _)| table),
            ["md_trades", "md_quotes", "md_crypto_mid"]
        );
    }
}
