//! `GET /market/session`: the US equity session, as the order path sees it
//! (gap #23).
//!
//! The answer comes from the same cached `/v3/clock` read that routes orders
//! ([`TradingClient::session_clock`]), so the shell's chip cannot say "open"
//! while routing treats the market as closed. That includes half days and
//! holidays, which the fixed windows do not know.
//!
//! When the broker cannot say, this answers from the fixed windows, exactly
//! as routing falls back (`us_session_phase_or_fixed`), and says so:
//! - `source` is `schedule`;
//! - `fallback_reason` gives why;
//! - `is_market_day` is `null`, because the windows cannot know a holiday.
//!
//! The display read never counts as a routing fallback
//! (`session_phase_fallback_total`).
//!
//! Always mounted: with no broker client (submission and reconcile both off)
//! it is the schedule answer with reason `no_broker_client`.

use std::sync::Arc;

use axum::{extract::State, routing::get, Json, Router};
use common::session::UsSessionPhase;
use serde::Serialize;

use crate::submit::alpaca::{BrokerSessionClock, TradingClient};

#[derive(Clone)]
pub struct MarketSessionState {
    pub client: Option<Arc<TradingClient>>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct MarketSessionView {
    /// `broker` (the `/v3/clock` answer) or `schedule` (the fixed windows).
    pub source: &'static str,
    /// `pre_market`, `regular`, `after_hours` or `closed`.
    pub phase: &'static str,
    /// The broker's own phase token, when the broker answered.
    pub broker_phase: Option<String>,
    /// When this phase ends.
    pub phase_until_ns: Option<i64>,
    pub next_open_ns: Option<i64>,
    pub next_close_ns: Option<i64>,
    /// The broker's answer; `null` on the schedule, which cannot know.
    pub is_market_day: Option<bool>,
    /// The broker's own time when it answered (the cached read), if it did.
    pub broker_ts_ns: Option<i64>,
    /// When core-api built this answer.
    pub checked_at_ns: i64,
    /// Why the schedule answered: `no_broker_client`, `broker_unreachable` or
    /// `broker_phase_unmodelled`. `null` for a broker answer.
    pub fallback_reason: Option<&'static str>,
}

pub fn phase_token(p: UsSessionPhase) -> &'static str {
    match p {
        UsSessionPhase::PreMarket => "pre_market",
        UsSessionPhase::Regular => "regular",
        UsSessionPhase::AfterHours => "after_hours",
        UsSessionPhase::Closed => "closed",
    }
}

/// The broker's answer, for a clock whose phase this code models.
pub fn from_broker(
    c: &BrokerSessionClock,
    phase: UsSessionPhase,
    now_ns: i64,
) -> MarketSessionView {
    MarketSessionView {
        source: "broker",
        phase: phase_token(phase),
        broker_phase: Some(c.broker_phase.clone()),
        phase_until_ns: Some(c.phase_until_ns),
        next_open_ns: Some(c.next_open_ns),
        next_close_ns: Some(c.next_close_ns),
        // A fact about the date the broker answered on, so only reported for
        // that date. The cache already ends there; this keeps the claim honest
        // if it ever does not.
        is_market_day: (common::session::us_session_date(c.broker_ts_ns)
            == common::session::us_session_date(now_ns))
        .then_some(c.is_market_day),
        broker_ts_ns: Some(c.broker_ts_ns),
        checked_at_ns: now_ns,
        fallback_reason: None,
    }
}

/// The fixed windows' answer, as routing falls back to it.
pub fn from_schedule(
    now_ns: i64,
    reason: &'static str,
    broker: Option<&BrokerSessionClock>,
) -> MarketSessionView {
    MarketSessionView {
        source: "schedule",
        phase: phase_token(common::session::us_session_phase(now_ns)),
        broker_phase: broker.map(|c| c.broker_phase.clone()),
        phase_until_ns: common::session::us_session_phase_until(now_ns),
        next_open_ns: common::session::us_next_regular_open(now_ns),
        next_close_ns: common::session::us_next_regular_close(now_ns),
        is_market_day: None,
        broker_ts_ns: broker.map(|c| c.broker_ts_ns),
        checked_at_ns: now_ns,
        fallback_reason: Some(reason),
    }
}

/// The answer for `now_ns` given what the broker said, or did not.
pub fn view(now_ns: i64, client: bool, clock: Option<&BrokerSessionClock>) -> MarketSessionView {
    match (client, clock) {
        (false, _) => from_schedule(now_ns, "no_broker_client", None),
        (true, None) => from_schedule(now_ns, "broker_unreachable", None),
        (true, Some(c)) => match c.phase {
            Some(p) => from_broker(c, p, now_ns),
            None => from_schedule(now_ns, "broker_phase_unmodelled", Some(c)),
        },
    }
}

async fn market_session(State(st): State<MarketSessionState>) -> Json<MarketSessionView> {
    let now = common::time::now_unix_ns();
    let clock = match &st.client {
        Some(c) => c.session_clock(now).await,
        None => None,
    };
    Json(view(now, st.client.is_some(), clock.as_ref()))
}

#[derive(Debug, serde::Deserialize)]
struct CalendarParams {
    start: chrono::NaiveDate,
    end: chrono::NaiveDate,
}

/// `GET /market/calendar?start=&end=`: the US equity session days in the
/// range, from the broker's `/v2/calendar` (cached per New York day). A date
/// not listed is not a session day. 503 when the broker cannot answer: a
/// reader must then assume nothing about holidays.
async fn market_calendar(
    State(st): State<MarketSessionState>,
    axum::extract::Query(p): axum::extract::Query<CalendarParams>,
) -> axum::response::Response {
    use axum::response::IntoResponse;
    if p.end < p.start || (p.end - p.start).num_days() > 366 {
        return (
            axum::http::StatusCode::BAD_REQUEST,
            Json(serde_json::json!({ "error": "bad_range", "message": "start..end, at most a year" })),
        )
            .into_response();
    }
    let days = match &st.client {
        Some(c) => {
            c.market_calendar(common::time::now_unix_ns(), p.start, p.end)
                .await
        }
        None => None,
    };
    match days {
        Some(days) => Json(serde_json::json!({ "days": days, "source": "broker" })).into_response(),
        None => (
            axum::http::StatusCode::SERVICE_UNAVAILABLE,
            Json(serde_json::json!({ "error": "calendar_unavailable", "message": "the broker's calendar could not be read" })),
        )
            .into_response(),
    }
}

pub fn router(state: MarketSessionState) -> Router {
    Router::new()
        .route("/market/session", get(market_session))
        .route("/market/calendar", get(market_calendar))
        .with_state(state)
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::TimeZone;
    use chrono_tz::America::New_York;

    fn et_ns(y: i32, m: u32, d: u32, h: u32, min: u32) -> i64 {
        New_York
            .with_ymd_and_hms(y, m, d, h, min, 0)
            .unwrap()
            .timestamp_nanos_opt()
            .unwrap()
    }

    fn half_day_post() -> BrokerSessionClock {
        // The broker's answer for 2025-11-28 13:30 ET, as recorded in
        // docs/verification/2026-09-16-broker-session-phase.md.
        BrokerSessionClock {
            phase: Some(UsSessionPhase::AfterHours),
            broker_phase: "post".into(),
            phase_until_ns: et_ns(2025, 11, 28, 17, 0),
            is_market_day: true,
            next_open_ns: et_ns(2025, 12, 1, 9, 30),
            next_close_ns: et_ns(2025, 12, 1, 16, 0),
            broker_ts_ns: et_ns(2025, 11, 28, 13, 30),
        }
    }

    #[test]
    fn the_broker_answer_carries_the_half_day_close() {
        let now = et_ns(2025, 11, 28, 13, 30);
        let v = view(now, true, Some(&half_day_post()));
        assert_eq!(v.source, "broker");
        assert_eq!(
            v.phase, "after_hours",
            "the fixed windows would say regular"
        );
        assert_eq!(v.phase_until_ns, Some(et_ns(2025, 11, 28, 17, 0)));
        assert_eq!(v.is_market_day, Some(true));
        assert_eq!(v.fallback_reason, None);
        assert_eq!(
            common::session::us_session_phase(now),
            UsSessionPhase::Regular
        );
    }

    /// `is_market_day` describes the date the broker answered on. A closed
    /// clock read on Saturday says nothing about Monday 01:00.
    #[test]
    fn is_market_day_is_only_reported_for_the_date_it_describes() {
        let sat = BrokerSessionClock {
            phase: Some(UsSessionPhase::Closed),
            broker_phase: "closed".into(),
            phase_until_ns: et_ns(2026, 10, 12, 4, 0),
            is_market_day: false,
            next_open_ns: et_ns(2026, 10, 12, 9, 30),
            next_close_ns: et_ns(2026, 10, 12, 16, 0),
            broker_ts_ns: et_ns(2026, 10, 10, 11, 0),
        };
        assert_eq!(
            view(et_ns(2026, 10, 10, 23, 0), true, Some(&sat)).is_market_day,
            Some(false)
        );
        assert_eq!(
            view(et_ns(2026, 10, 12, 1, 0), true, Some(&sat)).is_market_day,
            None,
            "Saturday's answer is not Monday's"
        );
    }

    #[test]
    fn an_unmodelled_broker_phase_answers_from_the_schedule_and_names_it() {
        let now = et_ns(2026, 8, 13, 12, 0);
        let mut c = half_day_post();
        c.phase = None;
        c.broker_phase = "lunch".into();
        let v = view(now, true, Some(&c));
        assert_eq!(v.source, "schedule");
        assert_eq!(v.phase, "regular");
        assert_eq!(v.fallback_reason, Some("broker_phase_unmodelled"));
        assert_eq!(v.broker_phase.as_deref(), Some("lunch"));
        assert_eq!(v.is_market_day, None, "the schedule cannot know a holiday");
        assert_eq!(v.phase_until_ns, Some(et_ns(2026, 8, 13, 16, 0)));
    }

    #[test]
    fn no_client_and_no_answer_are_told_apart() {
        let now = et_ns(2026, 8, 15, 12, 0); // a Saturday
        let a = view(now, false, None);
        let b = view(now, true, None);
        assert_eq!(a.fallback_reason, Some("no_broker_client"));
        assert_eq!(b.fallback_reason, Some("broker_unreachable"));
        for v in [&a, &b] {
            assert_eq!((v.source, v.phase), ("schedule", "closed"));
            assert_eq!(v.phase_until_ns, Some(et_ns(2026, 8, 17, 4, 0)));
            assert_eq!(v.next_open_ns, Some(et_ns(2026, 8, 17, 9, 30)));
            assert_eq!(v.is_market_day, None);
        }
    }

    #[tokio::test]
    async fn the_route_answers_without_a_broker_client() {
        use axum::body::Body;
        use axum::http::Request;
        use tower::ServiceExt;
        let res = router(MarketSessionState { client: None })
            .oneshot(
                Request::builder()
                    .uri("/market/session")
                    .body(Body::empty())
                    .unwrap(),
            )
            .await
            .unwrap();
        assert_eq!(res.status(), axum::http::StatusCode::OK);
        let body = axum::body::to_bytes(res.into_body(), 1 << 16)
            .await
            .unwrap();
        let j: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(j["source"], "schedule");
        assert_eq!(j["fallback_reason"], "no_broker_client");
        assert!(j["is_market_day"].is_null());
        assert!(j["phase_until_ns"].is_i64());
    }
}
