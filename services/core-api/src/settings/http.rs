//! `/settings/{key}` (DECISIONS 26). Two sub-routers, one guard each, merged
//! (the `followed::http` pattern):
//!
//! - **Admin**: a change, and the history of changes. `require_admin`, so
//!   the service principal (every service-token holder) can read a setting
//!   and never change one. CSRF is the session layer's, as on every POST.
//! - **Reads**: any authenticated caller, the service principal included:
//!   idea-scout reads the daily-scan switch on every tick.

use axum::{
    extract::{rejection::JsonRejection, Path, Query, State},
    http::StatusCode,
    response::{IntoResponse, Response},
    routing::{get, post},
    Extension, Json, Router,
};
use contracts::admin_settings::{
    known, refusal, source, Known, SetSetting, SettingChange, SettingHistory, SettingView,
};
use serde::Deserialize;
use serde_json::json;
use sqlx::PgPool;

use super::db::{self, Stored};
use crate::auth::session::AuthedUser;

pub fn router(pool: PgPool) -> Router {
    let admin = Router::new()
        .route("/settings/{key}", post(set))
        .route("/settings/{key}/history", get(history))
        .layer(axum::middleware::from_fn(
            crate::admin::guard::require_admin,
        ))
        .with_state(pool.clone());

    let reads = Router::new()
        .route("/settings/{key}", get(read))
        .with_state(pool);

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

/// The 404 for a key outside the allow-list.
fn unknown() -> Response {
    err(
        StatusCode::NOT_FOUND,
        refusal::UNKNOWN_KEY,
        "No such setting.",
    )
}

/// `setting` as stored (`None`: an admin has never set it, so it is its
/// default). `changed` only on the answer to a change.
pub fn view(setting: &Known, stored: Option<&Stored>, changed: Option<bool>) -> SettingView {
    SettingView {
        key: setting.key.into(),
        value: db::in_force(setting, stored).into(),
        default: setting.default.into(),
        source: if stored.is_some() {
            source::ADMIN
        } else {
            source::DEFAULT
        }
        .into(),
        set_by: stored.map(|s| s.updated_by.clone()),
        set_at: stored.map(|s| s.updated_at.to_rfc3339()),
        changed,
    }
}

// ---------- reads ----------

async fn read(State(pool): State<PgPool>, Path(key): Path<String>) -> Response {
    let Some(setting) = known(&key) else {
        return unknown();
    };
    match db::get(&pool, setting.key).await {
        Ok(stored) => Json(view(setting, stored.as_ref(), None)).into_response(),
        Err(e) => internal(e, "setting read"),
    }
}

// ---------- admin ----------

/// One transaction (`db::set`): setting the value already in force answers
/// `changed: false` and records nothing.
async fn set(
    State(pool): State<PgPool>,
    Extension(user): Extension<AuthedUser>,
    Path(key): Path<String>,
    body: Result<Json<SetSetting>, JsonRejection>,
) -> Response {
    let Some(setting) = known(&key) else {
        return unknown();
    };
    // Any malformed body is a 400, so a 422 always means `bad_value`.
    let req = match body {
        Ok(Json(req)) => req,
        Err(r) => return err(StatusCode::BAD_REQUEST, "bad_request", r.body_text()),
    };
    if !setting.accepts(&req.value) {
        return err(
            StatusCode::UNPROCESSABLE_ENTITY,
            refusal::BAD_VALUE,
            format!("{} takes {}.", setting.key, setting.values.join(" or ")),
        );
    }
    match db::set(&pool, setting, &req.value, &user.username).await {
        Ok(c) => {
            if c.changed {
                tracing::info!(
                    key = setting.key,
                    old = %c.old,
                    new = %req.value,
                    by = %user.username,
                    "admin setting changed"
                );
            }
            Json(view(setting, c.stored.as_ref(), Some(c.changed))).into_response()
        }
        Err(e) => internal(e, "setting change"),
    }
}

#[derive(Debug, Deserialize)]
struct HistoryQ {
    limit: Option<i64>,
}

/// Newest first; `limit` clamped as `/admin/actions` clamps it.
async fn history(
    State(pool): State<PgPool>,
    Path(key): Path<String>,
    Query(q): Query<HistoryQ>,
) -> Response {
    let Some(setting) = known(&key) else {
        return unknown();
    };
    let limit = crate::admin::history::history_limit(q.limit);
    match db::history(&pool, setting.key, limit).await {
        Ok(rows) => Json(SettingHistory {
            key: setting.key.into(),
            changes: rows
                .into_iter()
                .map(|r| SettingChange {
                    id: r.id,
                    key: r.key,
                    value_old: r.value_old,
                    value_new: r.value_new,
                    changed_by: r.changed_by,
                    changed_at: r.changed_at.to_rfc3339(),
                })
                .collect(),
        })
        .into_response(),
        Err(e) => internal(e, "setting history"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::auth::session::{ROLE_ADMIN, ROLE_SERVICE};
    use axum::{body::Body, http::header, http::Request};
    use chrono::{TimeZone, Utc};
    use contracts::admin_settings::{idea_daily_scan, IDEA_DAILY_SCAN};
    use sqlx::postgres::PgPoolOptions;
    use std::time::Duration;
    use tower::ServiceExt;

    fn daily_scan() -> &'static Known {
        known(IDEA_DAILY_SCAN).unwrap()
    }

    #[test]
    fn an_unset_setting_reads_as_its_default_and_a_set_one_names_who_and_when() {
        let v = view(daily_scan(), None, None);
        assert_eq!(
            v,
            SettingView {
                key: IDEA_DAILY_SCAN.into(),
                value: idea_daily_scan::ON.into(),
                default: idea_daily_scan::ON.into(),
                source: source::DEFAULT.into(),
                set_by: None,
                set_at: None,
                changed: None,
            }
        );
        let s = Stored {
            value: idea_daily_scan::PAUSED.into(),
            updated_by: "op".into(),
            updated_at: Utc.with_ymd_and_hms(2026, 10, 24, 13, 5, 0).unwrap(),
        };
        let v = view(daily_scan(), Some(&s), Some(true));
        assert_eq!(v.value, idea_daily_scan::PAUSED);
        assert_eq!(v.default, idea_daily_scan::ON);
        assert_eq!(v.source, source::ADMIN);
        assert_eq!(v.set_by.as_deref(), Some("op"));
        assert_eq!(v.set_at.as_deref(), Some("2026-10-24T13:05:00+00:00"));
        assert_eq!(v.changed, Some(true));
    }

    /// A pool that never connects: every case below is answered before the
    /// database is asked.
    fn app() -> Router {
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(Duration::from_millis(200))
            .connect_lazy("postgres://u:p@127.0.0.1:9/none")
            .unwrap();
        router(pool)
    }

    async fn call(
        method: &str,
        uri: &str,
        body: Option<&str>,
        role: Option<&str>,
    ) -> (StatusCode, serde_json::Value) {
        let mut b = Request::builder().method(method).uri(uri);
        if body.is_some() {
            b = b.header(header::CONTENT_TYPE, "application/json");
        }
        let mut req = b
            .body(body.map_or_else(Body::empty, |s| Body::from(s.to_string())))
            .unwrap();
        if let Some(role) = role {
            req.extensions_mut().insert(AuthedUser {
                username: "u".into(),
                role: role.into(),
                csrf_token: String::new(),
            });
        }
        let resp = app().oneshot(req).await.unwrap();
        let status = resp.status();
        let bytes = axum::body::to_bytes(resp.into_body(), 1 << 16)
            .await
            .unwrap();
        (status, serde_json::from_slice(&bytes).unwrap_or_default())
    }

    const PAUSE: Option<&str> = Some(r#"{"value":"paused"}"#);

    #[tokio::test]
    async fn only_an_admin_may_change_a_setting_or_read_its_history() {
        let uri = "/settings/idea_daily_scan";
        for role in [Some(ROLE_SERVICE), Some("trader"), Some(""), None] {
            assert_eq!(
                call("POST", uri, PAUSE, role).await.0,
                StatusCode::FORBIDDEN,
                "{role:?}"
            );
            assert_eq!(
                call("GET", &format!("{uri}/history"), None, role).await.0,
                StatusCode::FORBIDDEN,
                "{role:?}"
            );
        }
    }

    #[tokio::test]
    async fn an_unknown_key_is_404_on_every_route() {
        for (method, uri, body, role) in [
            ("GET", "/settings/nope", None, Some(ROLE_SERVICE)),
            ("POST", "/settings/nope", PAUSE, Some(ROLE_ADMIN)),
            ("GET", "/settings/nope/history", None, Some(ROLE_ADMIN)),
            ("GET", "/settings/IDEA_DAILY_SCAN", None, Some(ROLE_ADMIN)),
        ] {
            let (s, v) = call(method, uri, body, role).await;
            assert_eq!(s, StatusCode::NOT_FOUND, "{method} {uri}");
            assert_eq!(v["error"], refusal::UNKNOWN_KEY, "{method} {uri}");
        }
    }

    #[tokio::test]
    async fn a_value_the_key_does_not_take_is_422_and_a_malformed_body_400() {
        let uri = "/settings/idea_daily_scan";
        for bad in [
            r#"{"value":"off"}"#,
            r#"{"value":"Paused"}"#,
            r#"{"value":""}"#,
        ] {
            let (s, v) = call("POST", uri, Some(bad), Some(ROLE_ADMIN)).await;
            assert_eq!(s, StatusCode::UNPROCESSABLE_ENTITY, "{bad}");
            assert_eq!(v["error"], refusal::BAD_VALUE, "{bad}");
        }
        for malformed in [
            r#"{"value":"paused","by":"x"}"#,
            r#"{}"#,
            r#"{"value":1}"#,
            "paused",
        ] {
            let (s, v) = call("POST", uri, Some(malformed), Some(ROLE_ADMIN)).await;
            assert_eq!(s, StatusCode::BAD_REQUEST, "{malformed}");
            assert_eq!(v["error"], "bad_request", "{malformed}");
        }
        // No JSON content type at all.
        let (s, _) = call("POST", uri, None, Some(ROLE_ADMIN)).await;
        assert_eq!(s, StatusCode::BAD_REQUEST);
    }
}
