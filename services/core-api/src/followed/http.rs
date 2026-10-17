//! `/followed-equities` and `/universe/search` (#256). Two sub-routers, one
//! guard each, merged (the `briefs::http` pattern):
//!
//! - **Admin**: follow and unfollow. Following widens what the platform
//!   streams and stores, and from #261 what a bot may open.
//! - **Reads**: any authenticated session.

use std::sync::Arc;

use axum::{
    extract::{Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{delete, get, post},
    Extension, Json, Router,
};
use contracts::followed::{
    check_follow, reason, refusal, status, FollowCreated, FollowRequest, FollowedEquity,
    FollowedList, UniverseHit, UniverseSearch,
};
use contracts::registry::Registry;
use rust_decimal::Decimal;
use serde::Deserialize;
use serde_json::json;
use sqlx::{PgPool, Row};

use super::config::FollowedConfig;
use super::db::{self, Follow, Unfollow};
use super::rules;
use crate::auth::session::AuthedUser;
use crate::risk::asset::AssetLookup;

#[derive(Clone)]
pub struct FollowedState {
    /// The trading database: `followed_equities` and what holds an equity.
    pub pool: PgPool,
    /// The market-data database: `universe_facts`, for search.
    pub marketdata: PgPool,
    pub registry: Arc<Registry>,
    /// The broker's listing, for a follow. Unchecked fails every follow
    /// closed.
    pub assets: AssetLookup,
    pub cfg: Arc<FollowedConfig>,
}

pub fn router(st: FollowedState) -> Router {
    let admin = Router::new()
        .route("/followed-equities", post(follow))
        .route("/followed-equities/{id}", delete(unfollow))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(st.clone());

    let reads = Router::new()
        .route("/followed-equities", get(list))
        .route("/universe/search", get(search))
        .with_state(st);

    admin.merge(reads)
}

fn err(code: StatusCode, error: &str, message: impl Into<String>) -> Response {
    (
        code,
        Json(json!({ "error": error, "message": message.into() })),
    )
        .into_response()
}

fn internal(e: impl std::fmt::Display, what: &str) -> Response {
    tracing::error!(error = %e, "{what} failed");
    err(
        StatusCode::INTERNAL_SERVER_ERROR,
        "internal",
        "internal error",
    )
}

fn refused(r: rules::Refused) -> Response {
    err(r.status, r.code, r.message)
}

// ---------- admin ----------

async fn follow(
    State(st): State<FollowedState>,
    Extension(user): Extension<AuthedUser>,
    Json(req): Json<FollowRequest>,
) -> Response {
    let id = match check_follow(&st.registry, &req.instrument) {
        Ok(id) => id,
        Err(r) => return err(StatusCode::UNPROCESSABLE_ENTITY, r.code, r.message),
    };
    // Already followed: answered from the table, without asking the broker.
    match db::get(&st.pool, &id).await {
        Ok(Some(_)) => return created(StatusCode::OK, id, true),
        Ok(None) => {}
        Err(e) => return internal(e, "followed lookup"),
    }
    let symbol = contracts::registry::equity_symbol_of_id(&id).unwrap_or(&id);
    if let Err(r) = rules::listing_allows(symbol, st.assets.facts(symbol).await) {
        tracing::info!(instrument = %id, code = r.code, by = %user.username, "follow refused");
        return refused(r);
    }
    match db::follow(&st.pool, &id, &user.username, reason::OPERATOR, st.cfg.cap).await {
        Ok(Follow::New) => {
            tracing::info!(instrument = %id, by = %user.username, "equity followed");
            created(StatusCode::CREATED, id, false)
        }
        Ok(Follow::Existing) => created(StatusCode::OK, id, true),
        Ok(Follow::CapReached(n)) => err(
            StatusCode::CONFLICT,
            refusal::CAP_REACHED,
            format!(
                "{n} equities are followed and the cap is {}; unfollow one first.",
                st.cfg.cap
            ),
        ),
        Err(e) => internal(e, "follow"),
    }
}

fn created(code: StatusCode, instrument_id: String, existing: bool) -> Response {
    (
        code,
        Json(FollowCreated {
            instrument_id,
            existing,
        }),
    )
        .into_response()
}

async fn unfollow(
    State(st): State<FollowedState>,
    Extension(user): Extension<AuthedUser>,
    Path(id): Path<String>,
) -> Response {
    let id = id.trim().to_ascii_uppercase();
    match db::unfollow(&st.pool, &id).await {
        Ok(Unfollow::Done) => {
            tracing::info!(instrument = %id, by = %user.username, "equity unfollowed");
            Json(json!({ "instrument_id": id, "unfollowed": true })).into_response()
        }
        Ok(Unfollow::NotFollowed) => err(
            StatusCode::NOT_FOUND,
            refusal::NOT_FOLLOWED,
            format!("{id} is not followed."),
        ),
        Ok(Unfollow::Held(by)) => (
            StatusCode::CONFLICT,
            Json(json!({
                "error": refusal::HELD,
                "held_by": by,
                "message": format!("{id} cannot be unfollowed while it is held: {}.", by.join(", ")),
            })),
        )
            .into_response(),
        Err(e) => internal(e, "unfollow"),
    }
}

// ---------- reads ----------

async fn list(State(st): State<FollowedState>) -> Response {
    match db::list(&st.pool).await {
        Ok(rows) => Json(FollowedList {
            equities: rows
                .into_iter()
                .map(|r| FollowedEquity {
                    instrument_id: r.instrument_id,
                    followed_by: r.followed_by,
                    reason: r.reason,
                    followed_at: r.followed_at.to_rfc3339(),
                    history_state: r.history_state,
                })
                .collect(),
            cap: st.cfg.cap,
        })
        .into_response(),
        Err(e) => internal(e, "followed list"),
    }
}

#[derive(Debug, Deserialize)]
struct SearchParams {
    q: String,
    limit: Option<u32>,
}

/// Stocks from `universe_facts` whose symbol starts with the query (an
/// exact match first, then the most traded), and the registry's crypto
/// pairs that match. Each hit says whether it is in the registry, followed
/// or neither. Reads only: no vendor call.
async fn search(State(st): State<FollowedState>, Query(p): Query<SearchParams>) -> Response {
    let q = match rules::search_query(&p.q) {
        Ok(q) => q,
        Err(r) => return refused(r),
    };
    let limit = rules::search_limit(p.limit);
    // An unreachable market-data database is an outage, never "no stocks
    // match": an empty list would read as a symbol that does not exist.
    let rows = match sqlx::query(
        "SELECT symbol, exchange, asset_class, cap_tier, adv20
         FROM universe_facts
         WHERE symbol LIKE $1 || '%'
         ORDER BY (symbol = $1) DESC, adv20 DESC NULLS LAST, symbol
         LIMIT $2",
    )
    .bind(&q)
    .bind(i64::from(limit))
    .fetch_all(&st.marketdata)
    .await
    {
        Ok(rows) => rows,
        Err(e) => {
            tracing::warn!(error = %e, "universe search: market-data database unavailable");
            return err(
                StatusCode::SERVICE_UNAVAILABLE,
                "marketdata_unavailable",
                "The stock list could not be read; this is an outage, not an empty search.",
            );
        }
    };
    let followed = match db::states(&st.pool).await {
        Ok(m) => m,
        Err(e) => return internal(e, "followed states"),
    };
    let mut equities = Vec::with_capacity(rows.len());
    for r in &rows {
        let symbol: String = match r.try_get("symbol") {
            Ok(s) => s,
            Err(e) => return internal(e, "universe row"),
        };
        // A vendor symbol the order path cannot name (or one a crypto pair
        // owns) is not a stock anything here can use.
        let Some(id) = contracts::registry::synthetic_equity_id(&symbol) else {
            continue;
        };
        if st.registry.instrument(&id).is_none() {
            continue;
        }
        let (hit_status, history_state) = if st.registry.get(&id).is_some() {
            (status::REGISTRY, None)
        } else if let Some(h) = followed.get(&id) {
            (status::FOLLOWED, Some(h.clone()))
        } else {
            (status::NONE, None)
        };
        equities.push(UniverseHit {
            instrument_id: id,
            symbol,
            asset_class: "us_equity".into(),
            exchange: r.try_get("exchange").ok(),
            security_type: r.try_get::<Option<String>, _>("asset_class").ok().flatten(),
            cap_tier: r.try_get::<Option<String>, _>("cap_tier").ok().flatten(),
            adv20: r
                .try_get::<Option<Decimal>, _>("adv20")
                .ok()
                .flatten()
                .map(|d| d.normalize().to_string()),
            status: hit_status.into(),
            history_state,
        });
    }
    Json(UniverseSearch {
        hits: rules::page(rules::crypto_hits(&st.registry, &q), equities, limit),
        query: q,
    })
    .into_response()
}
