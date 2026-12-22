//! The desk on the watch (DECISIONS 45): score history, recommendations and
//! their grades (migration 0032). core-api computes every grade's return and
//! hit itself from the posted price and the price at issue; a grader posts
//! only prices.

use chrono::{DateTime, Duration, Utc};
use contracts::watch::{
    self as w, clip, DeskScores, Grade, NewGrade, NewRecommendation, Recommendation, RecordAgent,
    RecordRow, RecordVersion,
};
use rust_decimal::Decimal;
use sqlx::{PgPool, Row};

use super::db::ns_to_ts;

fn ts_ns(t: DateTime<Utc>) -> i64 {
    t.timestamp_nanos_opt().unwrap_or(i64::MAX)
}

/// The longest list item and list kept in a recommendation's evidence.
const ITEM_CHARS: usize = 240;
const MAX_ITEMS: usize = 8;
/// The longest "why".
const WHY_CHARS: usize = 600;

fn clip_list(v: &[String]) -> serde_json::Value {
    serde_json::Value::Array(
        v.iter()
            .filter(|s| !s.trim().is_empty())
            .take(MAX_ITEMS)
            .map(|s| serde_json::Value::String(clip(s, ITEM_CHARS)))
            .collect(),
    )
}

pub fn check_recommendation(r: &NewRecommendation) -> Result<(), String> {
    if r.dedupe_key.trim().is_empty() || r.dedupe_key.len() > 200 {
        return Err("dedupe_key must be 1..=200 bytes".into());
    }
    if !w::source::is_known(&r.source) {
        return Err(format!("unknown source {:?}", r.source));
    }
    if !w::action::is_known(&r.action) {
        return Err(format!("unknown action {:?}", r.action));
    }
    if r.soxl_price <= Decimal::ZERO {
        return Err("soxl_price must be positive".into());
    }
    if r.why.trim().is_empty() {
        return Err("why is empty".into());
    }
    Ok(())
}

pub async fn insert_scores(pool: &PgPool, s: &DeskScores) -> Result<(), sqlx::Error> {
    let payload = serde_json::to_value(s).unwrap_or(serde_json::Value::Null);
    sqlx::query(
        "INSERT INTO watch_scores (as_of, direction, risk_level, mood, stance, payload) \
         VALUES ($1, $2, $3, $4, $5, $6)",
    )
    .bind(ns_to_ts(s.as_of_ns))
    .bind(s.direction.as_ref().map(|d| d.value))
    .bind(&s.risk.level)
    .bind(s.mood.value)
    .bind(&s.stance)
    .bind(payload)
    .execute(pool)
    .await?;
    Ok(())
}

pub async fn latest_scores(pool: &PgPool) -> Result<Option<serde_json::Value>, sqlx::Error> {
    let r = sqlx::query("SELECT payload FROM watch_scores ORDER BY as_of DESC, id DESC LIMIT 1")
        .fetch_optional(pool)
        .await?;
    r.map(|r| r.try_get("payload")).transpose()
}

/// One point per score row inside the window, oldest first: thin enough to
/// chart (a tick a minute is 1,440 rows a day).
#[derive(Debug, Clone, serde::Serialize)]
pub struct ScorePoint {
    pub at_ns: i64,
    pub direction: Option<Decimal>,
    pub risk_level: String,
    pub mood: Option<Decimal>,
    pub stance: String,
}

pub async fn score_history(pool: &PgPool, hours: i64) -> Result<Vec<ScorePoint>, sqlx::Error> {
    let since = Utc::now() - Duration::hours(hours.clamp(1, 24 * 14));
    let rows = sqlx::query(
        "SELECT as_of, direction, risk_level, mood, stance FROM watch_scores \
          WHERE as_of >= $1 ORDER BY as_of ASC LIMIT 12000",
    )
    .bind(since)
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(ScorePoint {
                at_ns: ts_ns(r.try_get("as_of")?),
                direction: r.try_get("direction")?,
                risk_level: r.try_get("risk_level")?,
                mood: r.try_get("mood")?,
                stance: r.try_get("stance")?,
            })
        })
        .collect()
}

/// Store a recommendation; a dedupe key already stored is skipped. Returns
/// the new row's id, if it was new.
pub async fn insert_recommendation(
    pool: &PgPool,
    r: &NewRecommendation,
) -> Result<Option<i64>, sqlx::Error> {
    sqlx::query_scalar(
        "INSERT INTO watch_recommendations \
           (dedupe_key, source, action, horizon, why, evidence_for, evidence_against, \
            invalidation, issued_at, expires_at, soxl_price, scores, model, \
            constituent_prices, constituent_weights, version) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11, $12, $13, $14, $15, $16) \
         ON CONFLICT (dedupe_key) DO NOTHING RETURNING id",
    )
    .bind(&r.dedupe_key)
    .bind(&r.source)
    .bind(&r.action)
    .bind(clip(&r.horizon, 16))
    .bind(clip(&r.why, WHY_CHARS))
    .bind(clip_list(&r.evidence_for))
    .bind(clip_list(&r.evidence_against))
    .bind(clip_list(&r.invalidation))
    .bind(ns_to_ts(r.issued_at_ns))
    .bind(r.expires_at_ns.map(ns_to_ts))
    .bind(r.soxl_price)
    .bind(&r.scores)
    .bind(r.model.as_deref().map(|m| clip(m, 80)))
    .bind(serde_json::to_value(&r.constituent_prices).unwrap_or_default())
    .bind(serde_json::to_value(&r.constituent_weights).unwrap_or_default())
    .bind(r.version)
    .fetch_optional(pool)
    .await
}

fn strings(v: serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

pub async fn list_recommendations(
    pool: &PgPool,
    source: Option<&str>,
    limit: i64,
) -> Result<Vec<Recommendation>, sqlx::Error> {
    list_recommendations_after(pool, source, None, limit).await
}

/// Newest first; with `after_id`, only those after it, OLDEST first (a
/// reader's cursor, like `/watch/events?after_id=`).
pub async fn list_recommendations_after(
    pool: &PgPool,
    source: Option<&str>,
    after_id: Option<i64>,
    limit: i64,
) -> Result<Vec<Recommendation>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT id, source, action, horizon, why, evidence_for, evidence_against, invalidation, \
                issued_at, expires_at, soxl_price, model \
           FROM watch_recommendations WHERE ($1::TEXT IS NULL OR source = $1) \
            AND ($3::BIGINT IS NULL OR id > $3) \
          ORDER BY CASE WHEN $3::BIGINT IS NULL THEN -id ELSE id END LIMIT $2",
    )
    .bind(source)
    .bind(limit.clamp(1, 200))
    .bind(after_id)
    .fetch_all(pool)
    .await?;
    let ids: Vec<i64> = rows
        .iter()
        .map(|r| r.try_get("id"))
        .collect::<Result<_, _>>()?;
    let grades = sqlx::query(
        "SELECT rec_id, horizon, at, price, return_pct, hit, composite_return_pct, \
                constituents_used FROM watch_grades \
          WHERE rec_id = ANY($1)",
    )
    .bind(&ids)
    .fetch_all(pool)
    .await?;
    let mut out = Vec::with_capacity(rows.len());
    for r in &rows {
        let id: i64 = r.try_get("id")?;
        let mut gs: Vec<Grade> = Vec::new();
        for g in grades.iter() {
            if g.try_get::<i64, _>("rec_id")? == id {
                gs.push(Grade {
                    horizon: g.try_get("horizon")?,
                    at_ns: ts_ns(g.try_get("at")?),
                    price: g.try_get("price")?,
                    return_pct: g.try_get("return_pct")?,
                    hit: g.try_get("hit")?,
                    composite_return_pct: g.try_get("composite_return_pct")?,
                    constituents_used: g
                        .try_get::<Option<i32>, _>("constituents_used")?
                        .map(i64::from),
                });
            }
        }
        gs.sort_by_key(|g| {
            w::grade_horizon::ALL
                .iter()
                .position(|h| *h == g.horizon)
                .unwrap_or(9)
        });
        out.push(Recommendation {
            id,
            source: r.try_get("source")?,
            action: r.try_get("action")?,
            horizon: r.try_get("horizon")?,
            why: r.try_get("why")?,
            evidence_for: strings(r.try_get("evidence_for")?),
            evidence_against: strings(r.try_get("evidence_against")?),
            invalidation: strings(r.try_get("invalidation")?),
            issued_at_ns: ts_ns(r.try_get("issued_at")?),
            expires_at_ns: r
                .try_get::<Option<DateTime<Utc>>, _>("expires_at")?
                .map(ts_ns),
            soxl_price: r.try_get("soxl_price")?,
            model: r.try_get("model")?,
            grades: gs,
        });
    }
    Ok(out)
}

/// A recommendation still owed a grade: issued inside the last 14 days, with
/// the horizons it already has.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize, PartialEq)]
pub struct OpenGrades {
    pub id: i64,
    pub action: String,
    pub issued_at_ns: i64,
    pub soxl_price: Decimal,
    pub graded: Vec<String>,
}

pub async fn open_grades(pool: &PgPool) -> Result<Vec<OpenGrades>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT r.id, r.action, r.issued_at, r.soxl_price, \
                COALESCE(array_agg(g.horizon) FILTER (WHERE g.horizon IS NOT NULL), '{}') AS graded \
           FROM watch_recommendations r LEFT JOIN watch_grades g ON g.rec_id = r.id \
          WHERE r.issued_at >= now() - interval '14 days' \
          GROUP BY r.id HAVING COUNT(g.horizon) < 4 ORDER BY r.id",
    )
    .fetch_all(pool)
    .await?;
    rows.iter()
        .map(|r| {
            Ok(OpenGrades {
                id: r.try_get("id")?,
                action: r.try_get("action")?,
                issued_at_ns: ts_ns(r.try_get("issued_at")?),
                soxl_price: r.try_get("soxl_price")?,
                graded: r.try_get("graded")?,
            })
        })
        .collect()
}

#[derive(Debug, thiserror::Error)]
pub enum GradeError {
    #[error("no such recommendation")]
    NotFound,
    #[error("{0}")]
    Bad(String),
    #[error(transparent)]
    Sql(#[from] sqlx::Error),
}

/// Store one grade, computing its return and hit from the price at issue.
/// A horizon already graded is left as it was (`Ok(None)`).
pub async fn insert_grade(
    pool: &PgPool,
    rec_id: i64,
    g: &NewGrade,
) -> Result<Option<Grade>, GradeError> {
    if !w::grade_horizon::is_known(&g.horizon) {
        return Err(GradeError::Bad(format!("unknown horizon {:?}", g.horizon)));
    }
    if g.price <= Decimal::ZERO {
        return Err(GradeError::Bad("price must be positive".into()));
    }
    let row = sqlx::query(
        "SELECT action, soxl_price, issued_at, constituent_prices, constituent_weights \
           FROM watch_recommendations WHERE id = $1",
    )
    .bind(rec_id)
    .fetch_optional(pool)
    .await?
    .ok_or(GradeError::NotFound)?;
    let action: String = row.try_get("action")?;
    let from: Decimal = row.try_get("soxl_price")?;
    let issued: DateTime<Utc> = row.try_get("issued_at")?;
    let at = ns_to_ts(g.at_ns);
    if at < issued {
        return Err(GradeError::Bad("a grade cannot be before its issue".into()));
    }
    let map = |v: serde_json::Value| -> std::collections::BTreeMap<String, Decimal> {
        serde_json::from_value(v).unwrap_or_default()
    };
    let issue_prices = map(row.try_get("constituent_prices")?);
    let weights = map(row.try_get("constituent_weights")?);
    let ret = w::return_pct(from, g.price);
    // The call is judged on the constituents alone; SOXL's move is kept as
    // a reference. A recommendation from before the composite has none.
    let composite = w::composite_return(&weights, &issue_prices, &g.constituent_prices);
    if composite.is_none() && !issue_prices.is_empty() {
        return Err(GradeError::Bad(format!(
            "the grade prices under {}% of the index weight priced at issue",
            w::MIN_COMPOSITE_COVERAGE_PCT
        )));
    }
    let hit = composite.and_then(|(c, _)| w::grade_hit(&action, c));
    let n = sqlx::query(
        "INSERT INTO watch_grades (rec_id, horizon, at, price, return_pct, hit, \
                                   composite_return_pct, constituents_used) \
         VALUES ($1, $2, $3, $4, $5, $6, $7, $8) ON CONFLICT (rec_id, horizon) DO NOTHING",
    )
    .bind(rec_id)
    .bind(&g.horizon)
    .bind(at)
    .bind(g.price)
    .bind(ret)
    .bind(hit)
    .bind(composite.map(|(c, _)| c))
    .bind(composite.map(|(_, n)| n as i32))
    .execute(pool)
    .await?
    .rows_affected();
    Ok((n == 1).then(|| Grade {
        horizon: g.horizon.clone(),
        at_ns: g.at_ns,
        price: g.price,
        return_pct: ret,
        hit,
        composite_return_pct: composite.map(|(c, _)| c),
        constituents_used: composite.map(|(_, n)| n),
    }))
}

/// The track record: per source, version, action and horizon, how many were graded,
/// how many were right, and SOXL's mean move after them.
pub async fn record(pool: &PgPool) -> Result<Vec<RecordRow>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT r.source, r.version, r.action, g.horizon, COUNT(*) AS graded, \
                COUNT(*) FILTER (WHERE g.hit) AS hits, \
                COUNT(g.hit) AS calls, AVG(g.return_pct) AS mean_ret, \
                AVG(g.composite_return_pct) AS mean_comp \
           FROM watch_grades g JOIN watch_recommendations r ON r.id = g.rec_id \
          GROUP BY r.source, r.version, r.action, g.horizon",
    )
    .fetch_all(pool)
    .await?;
    let mut out: Vec<RecordRow> = rows
        .iter()
        .map(|r| {
            let graded: i64 = r.try_get("graded")?;
            let hits: i64 = r.try_get("hits")?;
            let calls: i64 = r.try_get("calls")?;
            let mean: Option<Decimal> = r.try_get("mean_ret")?;
            let mean_comp: Option<Decimal> = r.try_get("mean_comp")?;
            Ok(RecordRow {
                source: r.try_get("source")?,
                version: r.try_get("version")?,
                action: r.try_get("action")?,
                horizon: r.try_get("horizon")?,
                graded,
                hits,
                hit_rate_pct: (calls > 0).then(|| {
                    (Decimal::from(hits) * Decimal::ONE_HUNDRED / Decimal::from(calls)).round_dp(1)
                }),
                mean_return_pct: mean.map(|m| m.round_dp(2)),
                mean_composite_return_pct: mean_comp.map(|m| m.round_dp(2)),
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    out.sort_by_key(|r| {
        (
            r.source.clone(),
            // Newest first, unversioned last.
            std::cmp::Reverse(r.version),
            r.action.clone(),
            w::grade_horizon::ALL
                .iter()
                .position(|h| *h == r.horizon)
                .unwrap_or(9),
        )
    });
    Ok(out)
}

/// Every version that has recommended, newest first per source, and the
/// sweep's own even before it has: a fresh version must read as "nothing
/// graded yet", not let the last one pass for it.
pub async fn record_versions(pool: &PgPool) -> Result<Vec<RecordVersion>, sqlx::Error> {
    let rows = sqlx::query(
        "SELECT source, version, COUNT(*) AS n FROM watch_recommendations GROUP BY source, version",
    )
    .fetch_all(pool)
    .await?;
    let mut out: Vec<RecordVersion> = rows
        .iter()
        .map(|r| {
            Ok(RecordVersion {
                source: r.try_get("source")?,
                version: r.try_get("version")?,
                current: false,
                recommendations: r.try_get("n")?,
            })
        })
        .collect::<Result<_, sqlx::Error>>()?;
    let sweep = Some(super::sweep::VERSION);
    if !out
        .iter()
        .any(|v| v.source == w::source::SWEEP && v.version == sweep)
    {
        out.push(RecordVersion {
            source: w::source::SWEEP.into(),
            version: sweep,
            current: false,
            recommendations: 0,
        });
    }
    out.sort_by(|a, b| {
        (&a.source, std::cmp::Reverse(a.version)).cmp(&(&b.source, std::cmp::Reverse(b.version)))
    });
    let mut last: Option<String> = None;
    for v in &mut out {
        v.current = last.as_deref() != Some(v.source.as_str());
        last = Some(v.source.clone());
    }
    Ok(out)
}

/// The agents that ran each sweep version, newest version first, from the
/// stored fingerprints (none before 2026-12-22).
pub async fn record_agents(pool: &PgPool) -> Result<Vec<RecordAgent>, sqlx::Error> {
    sqlx::query(
        "SELECT s.version, a->>'tier' AS tier, a->>'id' AS id, a->>'model' AS model, \
                COUNT(*) AS runs, COUNT(g.hit) AS calls, COUNT(*) FILTER (WHERE g.hit) AS hits \
           FROM watch_sweeps s \
          CROSS JOIN LATERAL jsonb_array_elements(s.fingerprint -> 'roles') a \
           LEFT JOIN watch_grades g ON g.rec_id = s.recommendation_id AND g.horizon = '1d' \
          GROUP BY 1, 2, 3, 4 ORDER BY 1 DESC, 2, MAX(s.id) DESC",
    )
    .fetch_all(pool)
    .await?
    .iter()
    .map(|r| {
        Ok(RecordAgent {
            version: r.try_get("version")?,
            tier: r.try_get("tier")?,
            id: r.try_get("id")?,
            model: r.try_get("model")?,
            runs: r.try_get("runs")?,
            calls_1d: r.try_get("calls")?,
            hits_1d: r.try_get("hits")?,
        })
    })
    .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;

    fn rec() -> NewRecommendation {
        NewRecommendation {
            dedupe_key: "rules:1".into(),
            source: "rules".into(),
            action: "consider_entry".into(),
            horizon: "1-5d".into(),
            why: "w".into(),
            evidence_for: vec![],
            evidence_against: vec![],
            invalidation: vec![],
            issued_at_ns: 1,
            expires_at_ns: None,
            soxl_price: dec!(40),
            scores: None,
            model: None,
            constituent_prices: Default::default(),
            constituent_weights: Default::default(),
            version: None,
        }
    }

    #[test]
    fn a_recommendation_is_long_only_with_a_price() {
        assert!(check_recommendation(&rec()).is_ok());
        let mut r = rec();
        r.action = "buy_soxs".into();
        assert!(check_recommendation(&r).is_err());
        let mut r = rec();
        r.soxl_price = dec!(0);
        assert!(check_recommendation(&r).is_err());
        let mut r = rec();
        r.source = "model".into();
        assert!(check_recommendation(&r).is_err());
    }

    #[test]
    fn evidence_lists_are_cut_and_blanks_dropped() {
        let long: Vec<String> = (0..12).map(|i| format!("{i}{}", "x".repeat(300))).collect();
        let v = clip_list(&long);
        assert_eq!(v.as_array().unwrap().len(), MAX_ITEMS);
        assert_eq!(v[0].as_str().unwrap().chars().count(), ITEM_CHARS);
        assert_eq!(clip_list(&[" ".into()]), serde_json::json!([]));
    }
}
