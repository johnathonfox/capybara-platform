//! The `strategies` + `strategy_promotions` Postgres subdomain (Slice M): a
//! versioned strategy-spec store plus an append-only promotion-report log.
//! Named `strategy_registry`/`StrategyRegistry` throughout — NOT `registry`/
//! `Registry`, which is reserved for `contracts::registry::Registry` (the
//! instrument registry); colliding names here would be a constant source of
//! import confusion.

use chrono::{DateTime, Utc};
use sqlx::{PgPool, Row};

/// `strategies.status` / the outcome a promotion transitions it to.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum StrategyStatus {
    Candidate,
    Approved,
    Rejected,
    Retired,
}

impl StrategyStatus {
    fn code(self) -> i16 {
        match self {
            StrategyStatus::Candidate => 0,
            StrategyStatus::Approved => 1,
            StrategyStatus::Rejected => 2,
            StrategyStatus::Retired => 3,
        }
    }

    fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(StrategyStatus::Candidate),
            1 => Some(StrategyStatus::Approved),
            2 => Some(StrategyStatus::Rejected),
            3 => Some(StrategyStatus::Retired),
            _ => None,
        }
    }
}

/// A promotion report's `verdict` field, as read off the incoming JSON body
/// (`"Pass"` / `"Fail"` — `promotion::check::Verdict`'s default `Serialize`
/// output). On the POST-time promotion path core-api treats the incoming
/// report as opaque `jsonb` and parses only this one field to drive the status
/// transition + `strategy_promotions.verdict` column — the body is
/// externally-supplied, so it is not decoded into the producer's structs at
/// ingestion. (The separate, internal `GET /leaderboard` read path DOES link
/// `crates/promotion` to decode the `backtest` block of an already-persisted,
/// already-validated report using the canonical `BacktestSummary` type.)
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
pub enum Verdict {
    Pass,
    Fail,
}

impl Verdict {
    fn code(self) -> i16 {
        match self {
            Verdict::Pass => 0,
            Verdict::Fail => 1,
        }
    }

    /// Decode `strategy_promotions.verdict` (SMALLINT, `CHECK (verdict IN (0,
    /// 1))`) back to `Verdict`. `None` is unreachable in practice — the CHECK
    /// constraint guarantees 0 or 1 — but the read path stays honest about
    /// the boundary rather than assuming the column is always trustworthy.
    fn from_code(code: i16) -> Option<Self> {
        match code {
            0 => Some(Verdict::Pass),
            1 => Some(Verdict::Fail),
            _ => None,
        }
    }

    /// Parse the `report["verdict"]` string field. `None` on anything other
    /// than the exact two strings `promotion::check::Verdict` serializes to
    /// — the caller (`http.rs`) treats that as a malformed report (422).
    pub fn from_report_json(report: &serde_json::Value) -> Option<Self> {
        match report.get("verdict").and_then(|v| v.as_str()) {
            Some("Pass") => Some(Verdict::Pass),
            Some("Fail") => Some(Verdict::Fail),
            _ => None,
        }
    }

    fn to_status(self) -> StrategyStatus {
        match self {
            Verdict::Pass => StrategyStatus::Approved,
            Verdict::Fail => StrategyStatus::Rejected,
        }
    }
}

#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct StrategyRow {
    pub id: String,
    pub version: i32,
    pub spec: serde_json::Value,
    pub status: StrategyStatus,
    pub created_at: DateTime<Utc>,
}

fn row_to_strategy(row: sqlx::postgres::PgRow) -> Result<StrategyRow, sqlx::Error> {
    let status_code: i16 = row.try_get("status")?;
    let status = StrategyStatus::from_code(status_code).unwrap_or(StrategyStatus::Candidate);
    Ok(StrategyRow {
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        spec: row.try_get("spec")?,
        status,
        created_at: row.try_get("created_at")?,
    })
}

/// Insert a new candidate row for `id`, bumping the version past whatever
/// versions already exist for it (starts at 1 for a brand-new id). Serialized
/// per-id via the same advisory-xact-lock pattern `oms::db::process` uses, so
/// two concurrent registrations for the same id can't race the version bump.
pub async fn insert_candidate(
    pool: &PgPool,
    id: &str,
    spec: &serde_json::Value,
) -> Result<StrategyRow, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let next_version: i32 = sqlx::query(
        "SELECT COALESCE(MAX(version), 0) + 1 AS next_version FROM strategies WHERE id = $1",
    )
    .bind(id)
    .fetch_one(&mut *tx)
    .await?
    .try_get("next_version")?;

    let row = sqlx::query(
        "INSERT INTO strategies (id, version, spec, status)
         VALUES ($1, $2, $3, $4)
         RETURNING id, version, spec, status, created_at",
    )
    .bind(id)
    .bind(next_version)
    .bind(spec)
    .bind(StrategyStatus::Candidate.code())
    .fetch_one(&mut *tx)
    .await?;

    let strategy = row_to_strategy(row)?;
    tx.commit().await?;
    Ok(strategy)
}

/// What `record_promotion` did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PromotionOutcome {
    /// The report was appended and the version now holds this status.
    Recorded(StrategyStatus),
    /// Refused, nothing written: the version is the one
    /// `strategy_active_versions` points at (#97). Re-gating what is running
    /// could flip it to rejected while bot-runtime and strategy-controller,
    /// which read the pointer as "approved", keep trading it -- and an admin
    /// could then not re-activate it. Deactivate first, then promote.
    VersionIsActive,
}

/// Append a promotion-report row and transition `strategies.status` in one
/// transaction (Pass -> approved, Fail -> rejected), unless the version is
/// active -- see [`PromotionOutcome::VersionIsActive`]. The active check is
/// made under the lock below, so an activation that lands while the
/// promotion's backtest runs is still seen.
///
/// Takes the same per-id advisory lock as `insert_candidate` and `activate`,
/// and it must: `activate` READS `strategies.status` and then writes the
/// pointer, so without a shared lock this function can flip that status in
/// between. The race is narrow but real — an admin activating v1 at the moment
/// a re-promotion of v1 fails would leave the pointer naming a REJECTED
/// version, and bot-runtime would boot it. That defeats the one rule standing
/// between activation and R-BL4's promotion gauntlet.
///
/// The alternative was to make `activate`'s write conditional on the status
/// still being `approved` (a `WHERE EXISTS` on the UPSERT). The lock is
/// preferred because it is the pattern already established in this file for
/// exactly this kind of read-then-write, and it keeps the refusal reason
/// available for the caller's error message.
pub async fn record_promotion(
    pool: &PgPool,
    id: &str,
    version: i32,
    report: &serde_json::Value,
    verdict: Verdict,
) -> Result<PromotionOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;
    let active: Option<i32> =
        sqlx::query_scalar("SELECT version FROM strategy_active_versions WHERE id = $1")
            .bind(id)
            .fetch_optional(&mut *tx)
            .await?;
    if active == Some(version) {
        return Ok(PromotionOutcome::VersionIsActive);
    }
    sqlx::query(
        "INSERT INTO strategy_promotions (id, version, report, verdict) VALUES ($1,$2,$3,$4)",
    )
    .bind(id)
    .bind(version)
    .bind(report)
    .bind(verdict.code())
    .execute(&mut *tx)
    .await?;

    let new_status = verdict.to_status();
    sqlx::query("UPDATE strategies SET status = $1 WHERE id = $2 AND version = $3")
        .bind(new_status.code())
        .bind(id)
        .bind(version)
        .execute(&mut *tx)
        .await?;
    tx.commit().await?;
    Ok(PromotionOutcome::Recorded(new_status))
}

/// All strategy rows at the given status, newest first.
pub async fn list_by_status(
    pool: &PgPool,
    status: StrategyStatus,
) -> Result<Vec<StrategyRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, version, spec, status, created_at FROM strategies
         WHERE status = $1 ORDER BY created_at DESC",
    )
    .bind(status.code())
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_strategy).collect()
}

/// Every version of `id`, newest version first.
pub async fn get_by_id(pool: &PgPool, id: &str) -> Result<Vec<StrategyRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, version, spec, status, created_at FROM strategies
         WHERE id = $1 ORDER BY version DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_strategy).collect()
}

/// A single row from `strategy_promotions`: one promotion attempt's full
/// report (opaque jsonb — core-api never parses beyond `verdict`) plus the
/// decoded verdict and timestamp. Read-only counterpart to `record_promotion`.
#[derive(Debug, Clone, PartialEq, serde::Serialize)]
pub struct PromotionRow {
    pub promotion_id: i64,
    pub id: String,
    pub version: i32,
    pub report: serde_json::Value,
    pub verdict: Verdict,
    pub created_at: DateTime<Utc>,
}

fn row_to_promotion(row: sqlx::postgres::PgRow) -> Result<PromotionRow, sqlx::Error> {
    let verdict_code: i16 = row.try_get("verdict")?;
    let verdict = Verdict::from_code(verdict_code).unwrap_or(Verdict::Fail);
    Ok(PromotionRow {
        promotion_id: row.try_get("promotion_id")?,
        id: row.try_get("id")?,
        version: row.try_get("version")?,
        report: row.try_get("report")?,
        verdict,
        created_at: row.try_get("created_at")?,
    })
}

/// Every promotion attempt recorded against `id` (any version), newest
/// first. `Vec::new()` for an id with none — a strategy may have zero
/// promotion attempts, so an empty result is never an error condition.
pub async fn list_promotions(pool: &PgPool, id: &str) -> Result<Vec<PromotionRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT promotion_id, id, version, report, verdict, created_at
         FROM strategy_promotions WHERE id = $1 ORDER BY created_at DESC, promotion_id DESC",
    )
    .bind(id)
    .fetch_all(pool)
    .await?;
    rows.into_iter().map(row_to_promotion).collect()
}

/// Whether an ACTIVE strategy whose spec declares extended sessions covers
/// this instrument.
///
/// This is the authorization behind a bot's extended-hours close: activation
/// is admin-gated, so an active extended-sessions spec IS the operator's
/// request to act outside regular hours. Nothing else grants it — a bot cannot
/// set the flag on the wire, and a spec that was never activated grants
/// nothing however it was written.
///
/// The universe match is textual against the spec's own `symbols`, which is
/// where instrument ids live in both spec versions. A spec that cannot be
/// parsed grants nothing.
pub async fn active_extended_sessions_covering(
    pool: &PgPool,
    instrument_id: &str,
) -> Result<bool, sqlx::Error> {
    let rows: Vec<(serde_json::Value,)> = sqlx::query_as(
        "SELECT s.spec FROM strategy_active_versions a
           JOIN strategies s ON s.id = a.id AND s.version = a.version",
    )
    .fetch_all(pool)
    .await?;
    Ok(rows.into_iter().any(|(spec,)| {
        let Ok(parsed) = contracts::spec::parse_any(&spec.to_string()) else {
            return false;
        };
        if parsed.equity_sessions() != Some(contracts::spec::Sessions::Extended) {
            return false;
        }
        spec.pointer("/universe/symbols")
            .or_else(|| spec.pointer("/kind/signal_based/universe/symbols"))
            .and_then(|v| v.as_array())
            .is_some_and(|syms| syms.iter().any(|s| s.as_str() == Some(instrument_id)))
    }))
}

/// Whether a version at this status may be pointed at by the active-version
/// pointer. Pure and separately tested: this predicate is the whole
/// "activation is not a promotion bypass" decision, and a change to it should
/// have to break a test that states the policy in words.
pub fn is_activatable(status: StrategyStatus) -> bool {
    matches!(status, StrategyStatus::Approved)
}

/// Why an activation did or did not take.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ActivationOutcome {
    Activated,
    /// No such `(id, version)` in `strategies`.
    UnknownVersion,
    /// The version exists but is not `approved`. Carries what it actually is,
    /// so the caller can log which — a refusal an operator cannot explain is a
    /// refusal they will work around.
    NotApproved(StrategyStatus),
}

/// Point `id` at `version`.
///
/// Serialized per-id via the same advisory-xact-lock pattern
/// `insert_candidate` uses, so a concurrent activate/deactivate cannot
/// interleave between the status read and the pointer write. The audit event is
/// written in the SAME transaction: a pointer that moved with no event, or an
/// event with no move, would each be a lie about what is running.
pub async fn activate(
    pool: &PgPool,
    id: &str,
    version: i32,
    actor: &str,
) -> Result<ActivationOutcome, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let existing: Option<i16> =
        sqlx::query_scalar("SELECT status FROM strategies WHERE id = $1 AND version = $2")
            .bind(id)
            .bind(version)
            .fetch_optional(&mut *tx)
            .await?;
    let Some(code) = existing else {
        return Ok(ActivationOutcome::UnknownVersion);
    };
    // An unrecognized code falls back to Candidate, which is NOT activatable —
    // fail closed. A corrupt status column must not become a way in.
    let status = StrategyStatus::from_code(code).unwrap_or(StrategyStatus::Candidate);
    if !is_activatable(status) {
        return Ok(ActivationOutcome::NotApproved(status));
    }

    sqlx::query(
        "INSERT INTO strategy_active_versions (id, version, activated_by)
         VALUES ($1, $2, $3)
         ON CONFLICT (id) DO UPDATE
           SET version = EXCLUDED.version,
               activated_by = EXCLUDED.activated_by,
               activated_at = now()",
    )
    .bind(id)
    .bind(version)
    .bind(actor)
    .execute(&mut *tx)
    .await?;

    sqlx::query("INSERT INTO strategy_activation_events (id, version, actor) VALUES ($1,$2,$3)")
        .bind(id)
        .bind(version)
        .bind(actor)
        .execute(&mut *tx)
        .await?;

    tx.commit().await?;
    Ok(ActivationOutcome::Activated)
}

/// Remove `id`'s pointer. Returns whether one was there.
///
/// Deliberately does NOT check whether the strategy holds an open position:
/// deactivate means "stop deciding", not "stop holding" (operator decision,
/// 2026-08-04). The position stays open under its broker-held bracket/OCO,
/// which is what protects it — principle #6 is precisely why leaving it is
/// safe. Flattening on deactivate would make this a money-moving operation.
pub async fn deactivate(pool: &PgPool, id: &str, actor: &str) -> Result<bool, sqlx::Error> {
    let mut tx = pool.begin().await?;
    sqlx::query("SELECT pg_advisory_xact_lock(hashtext($1))")
        .bind(id)
        .execute(&mut *tx)
        .await?;

    let removed = sqlx::query("DELETE FROM strategy_active_versions WHERE id = $1")
        .bind(id)
        .execute(&mut *tx)
        .await?
        .rows_affected()
        == 1;

    // Only audit a real removal: an event for a no-op deactivate would put
    // entries in the log for things that never happened.
    if removed {
        sqlx::query(
            "INSERT INTO strategy_activation_events (id, version, actor) VALUES ($1, NULL, $2)",
        )
        .bind(id)
        .bind(actor)
        .execute(&mut *tx)
        .await?;
    }

    tx.commit().await?;
    Ok(removed)
}

/// The active version of `id`, or `None` when nothing is pointed at. This is
/// the value `bot-runtime` polls. Deliberately a plain `Option<i32>` rather
/// than an error for "not found": "no such strategy" and "not active" must not
/// collapse into one signal the poller has to disambiguate.
pub async fn get_active(pool: &PgPool, id: &str) -> Result<Option<i32>, sqlx::Error> {
    // `version` is NOT NULL, so the row type is `i32` and `fetch_optional`'s
    // `None` means "no pointer row" — not "a row holding NULL".
    sqlx::query_scalar("SELECT version FROM strategy_active_versions WHERE id = $1")
        .bind(id)
        .fetch_optional(pool)
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_code_round_trips() {
        for s in [
            StrategyStatus::Candidate,
            StrategyStatus::Approved,
            StrategyStatus::Rejected,
            StrategyStatus::Retired,
        ] {
            assert_eq!(StrategyStatus::from_code(s.code()), Some(s));
        }
    }

    #[test]
    fn verdict_parses_pass_and_fail_from_report_json() {
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "Pass"})),
            Some(Verdict::Pass)
        );
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "Fail"})),
            Some(Verdict::Fail)
        );
        assert_eq!(
            Verdict::from_report_json(&serde_json::json!({"verdict": "garbage"})),
            None
        );
        assert_eq!(Verdict::from_report_json(&serde_json::json!({})), None);
    }

    /// The one rule activation adds beyond the foreign key: only an APPROVED
    /// version may be pointed at. Without it, activation is a way around the
    /// promotion gauntlet R-BL4 exists to enforce — a candidate, or something
    /// already rejected, could be pointed at and traded. Stated as a predicate
    /// so changing the policy has to break a test that says what the policy is.
    #[test]
    fn only_approved_status_is_activatable() {
        assert!(is_activatable(StrategyStatus::Approved));
        assert!(
            !is_activatable(StrategyStatus::Candidate),
            "a candidate has not been through the gauntlet"
        );
        assert!(
            !is_activatable(StrategyStatus::Rejected),
            "a rejected version must never be reachable by activation"
        );
        assert!(
            !is_activatable(StrategyStatus::Retired),
            "retirement means no longer eligible; activating it would undo that"
        );
    }

    #[test]
    fn verdict_maps_to_the_matching_status() {
        assert_eq!(Verdict::Pass.to_status(), StrategyStatus::Approved);
        assert_eq!(Verdict::Fail.to_status(), StrategyStatus::Rejected);
    }

    /// `PromotionRow::verdict`'s wire format for `GET .../promotions`: a bare
    /// `"Pass"`/`"Fail"` string (unit-variant default), matching
    /// `promotion::check::Verdict`'s own serialization exactly — the web
    /// client's `PromotionRow.verdict: "Pass" | "Fail"` type depends on this.
    #[test]
    fn verdict_serializes_to_bare_pass_fail_strings() {
        assert_eq!(
            serde_json::to_value(Verdict::Pass).unwrap(),
            serde_json::json!("Pass")
        );
        assert_eq!(
            serde_json::to_value(Verdict::Fail).unwrap(),
            serde_json::json!("Fail")
        );
    }

    #[test]
    fn verdict_code_round_trips() {
        assert_eq!(
            Verdict::from_code(Verdict::Pass.code()),
            Some(Verdict::Pass)
        );
        assert_eq!(
            Verdict::from_code(Verdict::Fail.code()),
            Some(Verdict::Fail)
        );
        assert_eq!(Verdict::from_code(9), None);
    }

    /// Pins the wire contract between `crates/promotion` and this parser: a
    /// REAL `promotion::check::GateReport` (not a hand-written `{"verdict":
    /// "Pass"}` literal) is built via `promotion::check::check`, serialized
    /// exactly as `tools/promote`'s `PromotionReport` would (the `#[serde
    /// (flatten)]` on `PromotionReport::gate` puts `GateReport`'s fields,
    /// including `verdict`, at the JSON top level — see
    /// `tools/promote/src/report.rs`), and fed straight into
    /// `from_report_json`. If `promotion::check::Verdict` is ever renamed,
    /// THIS test breaks loudly instead of every call site quietly 422ing.
    #[test]
    fn from_report_json_accepts_a_real_promotion_gate_report_serialization() {
        use promotion::check::{check, GateConfig};
        use promotion::geometry::RecomputedMetrics;
        use rust_decimal::Decimal;

        let healthy = RecomputedMetrics {
            risk_reward: Some(Decimal::from(2)), // clears the default 1.5 floor
            max_loss_per_position_pct: Some(Decimal::ONE),
            gross_exposure_fraction: Some(Decimal::new(125, 2)),
            max_gross_exposure_cap: Decimal::new(15, 1),
            daily_loss_kill_pct: Decimal::from(5),
            max_drawdown_kill_pct: Decimal::from(25),
            dca_exposure_usd: None,
        };

        let pass_report = check(healthy, None, &GateConfig::default());
        assert_eq!(pass_report.verdict, promotion::check::Verdict::Pass);
        let pass_json = serde_json::to_value(&pass_report).unwrap();
        assert_eq!(Verdict::from_report_json(&pass_json), Some(Verdict::Pass));

        let mut failing = healthy;
        failing.risk_reward = Some(Decimal::ONE); // below the default 1.5 floor
        let fail_report = check(failing, None, &GateConfig::default());
        assert_eq!(fail_report.verdict, promotion::check::Verdict::Fail);
        let fail_json = serde_json::to_value(&fail_report).unwrap();
        assert_eq!(Verdict::from_report_json(&fail_json), Some(Verdict::Fail));
    }
}
