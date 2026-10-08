//! `GET /system/health` (gap #46): every service's own `/readyz`, fanned out
//! from core-api so the UI (which reaches core-api only) can show the stack.
//!
//! What it is and is not:
//! - **A row per configured service, never a 5xx for one that is down.** A
//!   service that does not answer is "unreachable" or "timeout"; the route
//!   itself answers 200.
//! - **Process readiness, not "working".** `/readyz` says the process booted
//!   and its clock is trusted; it does not say a feed or a loop is producing.
//!   Only the services built on deferred boot (core-api, gateway, bank-sync)
//!   report waiting on a dependency at all.
//! - **Nothing of the target is echoed**: no URL, host or transport error
//!   text, and `service`/`clock.state` are sanitized to a short charset.
//!
//! Targets come from `SYSTEM_HEALTH_TARGETS` (`name=http://host:port,...`),
//! validated strictly at boot; core-api's own row is always present.

use std::sync::Arc;
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use axum::{extract::State, routing::get, Json, Router};
use serde::{Deserialize, Serialize};

const MAX_TARGETS: usize = 32;
const MAX_BODY: usize = 16 * 1024;
const DEFAULT_TIMEOUT_MS: u64 = 2_000;

/// Services whose `/readyz` can say "waiting for a dependency" (they boot
/// through `common::run_service_deferred`). Everything else reports process
/// readiness only.
const REPORTS_DEPENDENCIES: [&str; 3] = ["core-api", "gateway", "bank-sync"];

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub name: String,
    pub base: String,
}

#[derive(Debug, Clone)]
pub struct SystemConfig {
    pub targets: Vec<Target>,
    pub timeout: Duration,
    /// core-api's own `/readyz`.
    pub self_target: Target,
}

fn name_ok(name: &str) -> bool {
    (1..=40).contains(&name.len())
        && name
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-')
}

/// `name=http://host:port,...`. Strict: a bad entry is a configuration error,
/// not a row that quietly never gets probed.
pub fn parse_targets(raw: &str) -> anyhow::Result<Vec<Target>> {
    let mut out: Vec<Target> = Vec::new();
    for piece in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (name, url) = piece
            .split_once('=')
            .with_context(|| "SYSTEM_HEALTH_TARGETS entry without '='".to_string())?;
        let (name, url) = (name.trim(), url.trim());
        if !name_ok(name) {
            bail!("SYSTEM_HEALTH_TARGETS: name must be [a-z0-9-]{{1,40}}");
        }
        let rest = url
            .strip_prefix("http://")
            .or_else(|| url.strip_prefix("https://"))
            .with_context(|| format!("SYSTEM_HEALTH_TARGETS: {name} must be http(s)"))?;
        if rest.is_empty() || rest.contains(['/', '?', '#', '@']) {
            bail!("SYSTEM_HEALTH_TARGETS: {name} must be scheme://host:port only");
        }
        if out.iter().any(|t| t.name == name) {
            bail!("SYSTEM_HEALTH_TARGETS: duplicate name {name}");
        }
        out.push(Target {
            name: name.to_string(),
            base: url.to_string(),
        });
    }
    if out.len() > MAX_TARGETS {
        bail!("SYSTEM_HEALTH_TARGETS: more than {MAX_TARGETS} entries");
    }
    Ok(out)
}

/// `SYSTEM_PROBE_TIMEOUT_MS`: unset is the default; anything else must parse
/// and sit in 100..=10000.
pub fn parse_timeout(raw: Option<&str>) -> anyhow::Result<Duration> {
    let Some(raw) = raw else {
        return Ok(Duration::from_millis(DEFAULT_TIMEOUT_MS));
    };
    let ms: u64 = raw
        .trim()
        .parse()
        .with_context(|| "SYSTEM_PROBE_TIMEOUT_MS must be an integer".to_string())?;
    if !(100..=10_000).contains(&ms) {
        bail!("SYSTEM_PROBE_TIMEOUT_MS must be within 100..=10000");
    }
    Ok(Duration::from_millis(ms))
}

impl SystemConfig {
    pub fn from_env() -> anyhow::Result<Self> {
        let targets = parse_targets(&std::env::var("SYSTEM_HEALTH_TARGETS").unwrap_or_default())?;
        let timeout = parse_timeout(std::env::var("SYSTEM_PROBE_TIMEOUT_MS").ok().as_deref())?;
        let port = common::config::bind_addr().port();
        Ok(Self {
            targets,
            timeout,
            self_target: Target {
                name: "core-api".into(),
                base: format!("http://127.0.0.1:{port}"),
            },
        })
    }
}

/// The body every service's `/readyz` sends (`common::server::Health`),
/// decoded leniently: any field may be missing or of a newer vocabulary.
#[derive(Debug, Default, Deserialize)]
struct LenientHealth {
    #[serde(default)]
    service: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    clock: Option<LenientClock>,
}

#[derive(Debug, Default, Deserialize)]
struct LenientClock {
    #[serde(default)]
    state: Option<String>,
    #[serde(default)]
    offset_ms: Option<i64>,
    #[serde(default)]
    checked_secs_ago: Option<u64>,
    #[serde(default)]
    threshold_ms: Option<i64>,
    #[serde(default)]
    skewed_streak: Option<u32>,
    #[serde(default)]
    skew_streak_required: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ProbedClock {
    pub state: String,
    pub offset_ms: Option<i64>,
    pub checked_secs_ago: Option<u64>,
    pub threshold_ms: Option<i64>,
    pub skewed_streak: Option<u32>,
    pub skew_streak_required: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ServiceHealth {
    pub name: String,
    /// `ready` | `waiting_for_dependency` | `boot_failed` | `clock_skew` |
    /// `unreachable` | `timeout` | `unrecognized`.
    pub status: &'static str,
    pub reports_dependencies: bool,
    pub http_status: Option<u16>,
    pub reported_service: Option<String>,
    pub name_mismatch: bool,
    pub latency_ms: Option<u64>,
    pub clock: Option<ProbedClock>,
}

fn sanitize(s: &str) -> Option<String> {
    let ok = (1..=40).contains(&s.len())
        && s.bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'-' || b == b'_');
    ok.then(|| s.to_string())
}

fn row(target: &Target, status: &'static str) -> ServiceHealth {
    ServiceHealth {
        name: target.name.clone(),
        status,
        reports_dependencies: REPORTS_DEPENDENCIES.contains(&target.name.as_str()),
        http_status: None,
        reported_service: None,
        name_mismatch: false,
        latency_ms: None,
        clock: None,
    }
}

/// One `/readyz` read. Never errors: every outcome is a row.
pub async fn probe(client: &reqwest::Client, target: &Target) -> ServiceHealth {
    let started = Instant::now();
    let resp = match client.get(format!("{}/readyz", target.base)).send().await {
        Ok(r) => r,
        Err(e) if e.is_timeout() => return row(target, "timeout"),
        Err(_) => return row(target, "unreachable"),
    };
    let code = resp.status().as_u16();
    let mut out = row(target, "unrecognized");
    out.http_status = Some(code);
    // Bounded read: a target answering megabytes is not a health answer.
    let mut body: Vec<u8> = Vec::new();
    let mut resp = resp;
    loop {
        match resp.chunk().await {
            Ok(Some(c)) => {
                body.extend_from_slice(&c);
                if body.len() > MAX_BODY {
                    return out;
                }
            }
            Ok(None) => break,
            Err(e) if e.is_timeout() => return row(target, "timeout"),
            Err(_) => return out,
        }
    }
    out.latency_ms = Some(started.elapsed().as_millis() as u64);
    if code != 200 && code != 503 {
        return out;
    }
    let Ok(h) = serde_json::from_slice::<LenientHealth>(&body) else {
        return out;
    };
    let status = match (code, h.status.as_deref()) {
        (200, Some("ready")) => "ready",
        (503, Some("waiting_for_dependency")) => "waiting_for_dependency",
        (503, Some("boot_failed")) => "boot_failed",
        (503, Some("clock_skew")) => "clock_skew",
        _ => "unrecognized",
    };
    out.status = status;
    out.reported_service = h.service.as_deref().and_then(sanitize);
    out.name_mismatch = out
        .reported_service
        .as_deref()
        .is_some_and(|s| s != target.name);
    out.clock = h.clock.map(|c| ProbedClock {
        state: c
            .state
            .as_deref()
            .and_then(sanitize)
            .unwrap_or_else(|| "unrecognized".into()),
        offset_ms: c.offset_ms,
        checked_secs_ago: c.checked_secs_ago,
        threshold_ms: c.threshold_ms,
        skewed_streak: c.skewed_streak,
        skew_streak_required: c.skew_streak_required,
    });
    out
}

/// Every target concurrently; rows come back in configuration order.
pub async fn probe_all(client: &reqwest::Client, targets: &[Target]) -> Vec<ServiceHealth> {
    let mut set = tokio::task::JoinSet::new();
    for (i, t) in targets.iter().cloned().enumerate() {
        let client = client.clone();
        set.spawn(async move { (i, probe(&client, &t).await) });
    }
    let mut rows: Vec<(usize, ServiceHealth)> = Vec::with_capacity(targets.len());
    while let Some(r) = set.join_next().await {
        if let Ok(r) = r {
            rows.push(r);
        }
    }
    rows.sort_by_key(|(i, _)| *i);
    rows.into_iter().map(|(_, r)| r).collect()
}

/// `bad` > `warn` > `ok`. An `unknown` clock or a skew still building is a
/// per-card annotation only (F-5): neither takes a pod out of rotation.
pub fn classify(rows: &[ServiceHealth]) -> &'static str {
    let bad = rows.iter().any(|r| {
        matches!(
            r.status,
            "boot_failed" | "clock_skew" | "unreachable" | "timeout"
        ) || r.clock.as_ref().is_some_and(|c| c.state == "skewed")
    });
    if bad {
        return "bad";
    }
    let warn = rows.iter().any(|r| {
        matches!(r.status, "waiting_for_dependency" | "unrecognized")
            || r.name_mismatch
            || r.clock.as_ref().is_some_and(|c| c.state == "stale")
    });
    if warn {
        "warn"
    } else {
        "ok"
    }
}

#[derive(Debug, Clone, PartialEq, Serialize)]
pub struct ClockSummary {
    pub worst_state: Option<String>,
    pub max_abs_offset_ms: Option<i64>,
    pub threshold_ms: Option<i64>,
    pub any_skew_building: bool,
}

pub fn clock_summary(rows: &[ServiceHealth]) -> ClockSummary {
    let rank = |s: &str| match s {
        "skewed" => 4,
        "stale" => 3,
        "unknown" => 2,
        "ok" => 1,
        _ => 3,
    };
    let clocks: Vec<&ProbedClock> = rows.iter().filter_map(|r| r.clock.as_ref()).collect();
    ClockSummary {
        worst_state: clocks
            .iter()
            .max_by_key(|c| rank(&c.state))
            .map(|c| c.state.clone()),
        max_abs_offset_ms: clocks
            .iter()
            .filter_map(|c| c.offset_ms)
            .map(i64::abs)
            .max(),
        threshold_ms: clocks.iter().filter_map(|c| c.threshold_ms).max(),
        any_skew_building: clocks
            .iter()
            .any(|c| c.state != "skewed" && c.skewed_streak.unwrap_or(0) > 0),
    }
}

#[derive(Clone)]
pub struct SystemState {
    pub cfg: Arc<SystemConfig>,
    pub client: reqwest::Client,
}

impl SystemState {
    pub fn new(cfg: SystemConfig) -> anyhow::Result<Self> {
        let client = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .connect_timeout(cfg.timeout.min(Duration::from_secs(1)))
            .redirect(reqwest::redirect::Policy::none())
            // Re-resolve every probe: a headless Service's pod set changes.
            .pool_max_idle_per_host(0)
            .build()
            .context("system health client")?;
        Ok(Self {
            cfg: Arc::new(cfg),
            client,
        })
    }
}

/// Human only: this lists the deployment's services.
pub fn router(st: SystemState) -> Router {
    Router::new()
        .route("/system/health", get(health))
        .layer(axum::middleware::from_fn(
            crate::ideas::guard::require_human,
        ))
        .with_state(st)
}

async fn health(State(st): State<SystemState>) -> Json<serde_json::Value> {
    let mut targets = vec![st.cfg.self_target.clone()];
    targets.extend(st.cfg.targets.iter().cloned());
    let services = probe_all(&st.client, &targets).await;
    let worst = classify(&services);
    let overall = if worst != "bad" && st.cfg.targets.is_empty() {
        "unconfigured"
    } else {
        worst
    };
    Json(serde_json::json!({
        "checked_at_ns": common::time::now_unix_ns(),
        "probe_timeout_ms": st.cfg.timeout.as_millis() as u64,
        "overall": overall,
        "clock_summary": clock_summary(&services),
        "services": services,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::StatusCode;
    use axum::response::IntoResponse;

    #[test]
    fn targets_parse_strictly() {
        let t = parse_targets(" gateway=http://gateway-probe:8080 , scanner=https://s:1").unwrap();
        assert_eq!(t.len(), 2);
        assert_eq!(
            t[0],
            Target {
                name: "gateway".into(),
                base: "http://gateway-probe:8080".into()
            }
        );
        assert!(parse_targets("").unwrap().is_empty());
        for bad in [
            "gateway",
            "gateway=ftp://x:1",
            "gateway=http://x:1/readyz",
            "gateway=http://x:1?q",
            "gateway=http://u@x:1",
            "Gateway=http://x:1",
            "a=http://x:1,a=http://y:1",
            "a b=http://x:1",
        ] {
            assert!(parse_targets(bad).is_err(), "{bad}");
        }
        let many: Vec<String> = (0..33).map(|i| format!("s{i}=http://x:{i}")).collect();
        assert!(parse_targets(&many.join(",")).is_err());
    }

    #[test]
    fn the_timeout_parses_strictly() {
        assert_eq!(parse_timeout(None).unwrap(), Duration::from_millis(2_000));
        assert_eq!(
            parse_timeout(Some("500")).unwrap(),
            Duration::from_millis(500)
        );
        for bad in ["", "abc", "0", "99", "10001", "-1"] {
            assert!(parse_timeout(Some(bad)).is_err(), "{bad}");
        }
    }

    async fn upstream(app: Router) -> String {
        let l = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = l.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(l, app.into_make_service()).await.unwrap() });
        format!("http://{addr}")
    }

    fn client(ms: u64) -> reqwest::Client {
        SystemState::new(SystemConfig {
            targets: vec![],
            timeout: Duration::from_millis(ms),
            self_target: Target {
                name: "core-api".into(),
                base: String::new(),
            },
        })
        .unwrap()
        .client
    }

    fn readyz(code: StatusCode, body: &'static str) -> Router {
        Router::new().route(
            "/readyz",
            get(move || async move { (code, body).into_response() }),
        )
    }

    const CLOCK: &str = r#""clock":{"state":"ok","offset_ms":-3,"checked_secs_ago":12,"threshold_ms":250,"skewed_streak":0,"skew_streak_required":3}"#;

    #[tokio::test]
    async fn the_probe_reads_each_answer_as_a_row() {
        let c = client(2_000);
        let ready: &'static str = Box::leak(
            format!(r#"{{"service":"gateway","version":"0.1.0","status":"ready",{CLOCK}}}"#)
                .into_boxed_str(),
        );
        let base = upstream(readyz(StatusCode::OK, ready)).await;
        let r = probe(
            &c,
            &Target {
                name: "gateway".into(),
                base,
            },
        )
        .await;
        assert_eq!(r.status, "ready");
        assert!(r.reports_dependencies);
        assert_eq!(r.clock.as_ref().unwrap().offset_ms, Some(-3));
        assert!(!r.name_mismatch);

        for (status, want) in [
            ("boot_failed", "boot_failed"),
            ("clock_skew", "clock_skew"),
            ("waiting_for_dependency", "waiting_for_dependency"),
        ] {
            let body: &'static str =
                Box::leak(format!(r#"{{"service":"x","status":"{status}"}}"#).into_boxed_str());
            let base = upstream(readyz(StatusCode::SERVICE_UNAVAILABLE, body)).await;
            assert_eq!(
                probe(
                    &c,
                    &Target {
                        name: "x".into(),
                        base
                    }
                )
                .await
                .status,
                want
            );
        }

        let base = upstream(readyz(StatusCode::OK, "<html>hi</html>")).await;
        assert_eq!(
            probe(
                &c,
                &Target {
                    name: "x".into(),
                    base
                }
            )
            .await
            .status,
            "unrecognized"
        );

        let base = upstream(readyz(
            StatusCode::OK,
            r#"{"service":"scanner","status":"ready"}"#,
        ))
        .await;
        let r = probe(
            &c,
            &Target {
                name: "gateway".into(),
                base,
            },
        )
        .await;
        assert!(r.name_mismatch);
        assert_eq!(r.reported_service.as_deref(), Some("scanner"));

        // A strange clock state is passed through sanitized, never trusted.
        let base = upstream(readyz(
            StatusCode::OK,
            r#"{"service":"x","status":"ready","clock":{"state":"<b>"}}"#,
        ))
        .await;
        assert_eq!(
            probe(
                &c,
                &Target {
                    name: "x".into(),
                    base
                }
            )
            .await
            .clock
            .unwrap()
            .state,
            "unrecognized"
        );
    }

    #[tokio::test]
    async fn the_probe_never_follows_redirects_or_reads_a_huge_body() {
        let c = client(2_000);
        let redirect = Router::new().route(
            "/readyz",
            get(|| async {
                (StatusCode::FOUND, [("location", "http://example.com/")]).into_response()
            }),
        );
        let base = upstream(redirect).await;
        let r = probe(
            &c,
            &Target {
                name: "x".into(),
                base,
            },
        )
        .await;
        assert_eq!((r.status, r.http_status), ("unrecognized", Some(302)));

        let huge = Router::new().route("/readyz", get(|| async { "x".repeat(MAX_BODY + 10) }));
        let base = upstream(huge).await;
        assert_eq!(
            probe(
                &c,
                &Target {
                    name: "x".into(),
                    base
                }
            )
            .await
            .status,
            "unrecognized"
        );
    }

    #[tokio::test]
    async fn a_dead_or_slow_target_is_a_row_not_an_error() {
        let c = client(200);
        let r = probe(
            &c,
            &Target {
                name: "x".into(),
                base: "http://127.0.0.1:9".into(),
            },
        )
        .await;
        assert_eq!(r.status, "unreachable");
        let slow = Router::new().route(
            "/readyz",
            get(|| async {
                tokio::time::sleep(Duration::from_secs(2)).await;
                "late"
            }),
        );
        let base = upstream(slow).await;
        assert_eq!(
            probe(
                &c,
                &Target {
                    name: "x".into(),
                    base
                }
            )
            .await
            .status,
            "timeout"
        );
    }

    #[tokio::test]
    async fn rows_keep_configuration_order() {
        let c = client(2_000);
        let slow = Router::new().route(
            "/readyz",
            get(|| async {
                tokio::time::sleep(Duration::from_millis(150)).await;
                (StatusCode::OK, r#"{"status":"ready"}"#).into_response()
            }),
        );
        let a = upstream(slow).await;
        let b = upstream(readyz(StatusCode::OK, r#"{"status":"ready"}"#)).await;
        let rows = probe_all(
            &c,
            &[
                Target {
                    name: "a".into(),
                    base: a,
                },
                Target {
                    name: "b".into(),
                    base: b,
                },
            ],
        )
        .await;
        assert_eq!(
            rows.iter().map(|r| r.name.as_str()).collect::<Vec<_>>(),
            ["a", "b"]
        );
    }

    fn with(status: &'static str, clock: Option<(&str, u32)>) -> ServiceHealth {
        let mut r = row(
            &Target {
                name: "x".into(),
                base: String::new(),
            },
            status,
        );
        r.clock = clock.map(|(state, streak)| ProbedClock {
            state: state.into(),
            offset_ms: Some(5),
            checked_secs_ago: Some(1),
            threshold_ms: Some(250),
            skewed_streak: Some(streak),
            skew_streak_required: Some(3),
        });
        r
    }

    #[test]
    fn overall_is_bad_warn_or_ok() {
        assert_eq!(classify(&[with("ready", Some(("ok", 0)))]), "ok");
        // F-5: unknown and a building streak are annotations only.
        assert_eq!(classify(&[with("ready", Some(("unknown", 1)))]), "ok");
        assert_eq!(classify(&[with("ready", Some(("stale", 0)))]), "warn");
        assert_eq!(classify(&[with("waiting_for_dependency", None)]), "warn");
        assert_eq!(classify(&[with("ready", Some(("skewed", 3)))]), "bad");
        for s in ["boot_failed", "clock_skew", "unreachable", "timeout"] {
            assert_eq!(
                classify(&[with("ready", None), with(s, None)]),
                "bad",
                "{s}"
            );
        }
        let cs = clock_summary(&[
            with("ready", Some(("ok", 1))),
            with("ready", Some(("stale", 0))),
        ]);
        assert_eq!(cs.worst_state.as_deref(), Some("stale"));
        assert!(cs.any_skew_building);
        assert_eq!(cs.threshold_ms, Some(250));
    }

    #[tokio::test]
    async fn only_a_human_session_may_read_it() {
        use crate::auth::session::{AuthedUser, ROLE_ADMIN, ROLE_SERVICE};
        use tower::ServiceExt;
        let st = SystemState::new(SystemConfig {
            targets: vec![],
            timeout: Duration::from_millis(200),
            self_target: Target {
                name: "core-api".into(),
                base: "http://127.0.0.1:9".into(),
            },
        })
        .unwrap();
        for (role, want) in [
            (Some(ROLE_ADMIN), StatusCode::OK),
            (Some(ROLE_SERVICE), StatusCode::FORBIDDEN),
            (None, StatusCode::FORBIDDEN),
        ] {
            let mut req = axum::http::Request::get("/system/health")
                .body(axum::body::Body::empty())
                .unwrap();
            if let Some(r) = role {
                req.extensions_mut().insert(AuthedUser {
                    username: "u".into(),
                    role: r.into(),
                    csrf_token: String::new(),
                });
            }
            let resp = router(st.clone()).oneshot(req).await.unwrap();
            assert_eq!(resp.status(), want, "{role:?}");
            if want == StatusCode::OK {
                let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
                    .await
                    .unwrap();
                let json: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
                // Self row unreachable here: bad wins over unconfigured.
                assert_eq!(json["overall"], "bad", "{json}");
                assert_eq!(json["services"][0]["name"], "core-api");
                assert_eq!(json["services"][0]["status"], "unreachable");
            }
        }
    }
}
