//! Evaluators: core-api JSON in, observations out. Pure functions over
//! `serde_json::Value`, one per source, so each is tested against the shapes
//! the routes serve. Every vocabulary here is core-api's own closed one
//! (`order_path.rs` kinds, `capabilities.rs` codes, `FeedsReport`,
//! `SubmissionView`, `drift`); the web-ui's severity choices are mirrored.
//!
//! A source that could not be read produces no observations here; the
//! poller steps that source's `check:<name>` key as Unknown instead, and
//! leaves the source's other keys untouched (frozen, never resolved).

use serde_json::Value;

use super::state::{Observation, Severity, Verdict};

fn s(v: &Value) -> String {
    match v {
        Value::String(x) => x.clone(),
        Value::Null => "—".to_string(),
        other => other.to_string(),
    }
}

fn obs(key: impl Into<String>, title: &str, severity: Severity, verdict: Verdict) -> Observation {
    Observation {
        key: key.into(),
        title: title.to_string(),
        severity,
        verdict,
    }
}

/// `GET /capabilities`: the mode (paper|live) and the degraded risk codes.
pub fn mode(v: &Value) -> Option<String> {
    v["mode"].as_str().map(str::to_string)
}

pub fn submit_enabled(v: &Value) -> bool {
    v["submit_enabled"].as_bool().unwrap_or(false)
}

/// One key per known code so each degrades and clears on its own. The
/// web-ui's reading: `gap_stats*` and `quote_cache` are severe (the gate
/// fails open or needs a restart); `quote_feed` is informational.
pub const RISK_CODES: [&str; 5] = [
    "quote_cache",
    "gap_stats",
    "gap_stats_stale",
    "gap_stats_unconnected",
    "quote_feed",
];

pub fn capabilities(v: &Value) -> Vec<Observation> {
    let degraded: Vec<&str> = v["risk_degraded"]
        .as_array()
        .map(|a| a.iter().filter_map(Value::as_str).collect())
        .unwrap_or_default();
    let armed = submit_enabled(v);
    RISK_CODES
        .iter()
        .map(|code| {
            let severity = match *code {
                "quote_feed" => Severity::Info,
                _ if armed => Severity::Page,
                _ => Severity::Warn,
            };
            let verdict = if degraded.contains(code) {
                Verdict::Firing(match *code {
                    "quote_cache" => "quote cache unreachable: the freshness gate fails open; core-api needs a restart".into(),
                    "gap_stats" => "no overnight-gap statistics: the gap gate allows entries unchecked".into(),
                    "gap_stats_stale" => "overnight-gap statistics are stale".into(),
                    "gap_stats_unconnected" => "gap statistics unreadable (database): core-api needs a restart".into(),
                    _ => "the quote feed is degraded".into(),
                })
            } else {
                Verdict::Clear
            };
            obs(format!("risk:{code}"), "RISK CHECKS DEGRADED", severity, verdict)
        })
        .collect()
}

/// `GET /system/order-path`: the reconcile loop and the broker-update
/// evidence, each a closed vocabulary.
pub fn order_path(v: &Value, armed: bool) -> Vec<Observation> {
    let mut out = Vec::new();
    let r = &v["reconcile"];
    let kind = r["kind"].as_str().unwrap_or("");
    let age = r["last_pass_age_secs"].as_i64();
    let since = age
        .map(|a| format!(" (last pass {a} s ago)"))
        .unwrap_or_default();
    // `reconcile:`, not `protection:`: the protection source clears every
    // `protection:` key it stops reporting, and it never reports this one.
    out.push(obs(
        "reconcile:protection_sweep",
        "POSITION UNPROTECTED",
        Severity::Page,
        if kind == "protection_failing" {
            Verdict::Firing(format!(
                "the protective sweep could not place a stop: failed {}, uncovered {}{since}",
                s(&r["last_protect_failed"]),
                s(&r["last_uncovered_instruments"])
            ))
        } else {
            Verdict::Clear
        },
    ));
    let (sev, detail) = match kind {
        "stalled" => (
            Severity::Page,
            Some(format!(
                "no reconcile pass{since}; nothing places stops or resolves pending orders"
            )),
        ),
        "fetch_failing" => (
            Severity::Warn,
            Some("the broker fetch is failing; the ledger is not being reconciled".into()),
        ),
        "recovery_failing" => (
            Severity::Warn,
            Some("reconcile cannot recover pending orders".into()),
        ),
        "disabled" if armed => (
            Severity::Page,
            Some("reconcile is off while submission is armed".into()),
        ),
        _ => (Severity::Warn, None),
    };
    out.push(obs(
        "reconcile",
        "RECONCILE UNHEALTHY",
        sev,
        detail.map(Verdict::Firing).unwrap_or(Verdict::Clear),
    ));
    let b = &v["broker_updates"];
    let bk = b["kind"].as_str().unwrap_or("");
    let (sev, detail) = match bk {
        "unconfirmed" => (
            Severity::Page,
            Some(format!(
                "an order was submitted {} s ago and no broker update has arrived",
                s(&b["last_submitted_age_secs"])
            )),
        ),
        "not_recording" => (
            Severity::Warn,
            Some("no broker update has ever been recorded".into()),
        ),
        "reconcile_only" => (
            Severity::Warn,
            Some("order events arrive only through reconcile; the broker stream is silent".into()),
        ),
        _ => (Severity::Warn, None),
    };
    out.push(obs(
        "broker_updates",
        "BROKER STREAM SILENT",
        sev,
        detail.map(Verdict::Firing).unwrap_or(Verdict::Clear),
    ));
    out
}

/// `GET /feeds`: an armed feed whose task has ended. `armed: false` is never
/// an alert (the host chose not to run it).
pub fn feeds(v: &Value) -> Vec<Observation> {
    v["feeds"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|f| f["armed"].as_bool() == Some(true))
                .map(|f| {
                    let name = s(&f["name"]);
                    let running = f["running"].as_bool().unwrap_or(false);
                    let broker = name == "alpaca_trade_updates";
                    obs(
                        format!("feed:{name}"),
                        if broker {
                            "BROKER STREAM DOWN"
                        } else {
                            "DATA FEED DOWN"
                        },
                        Severity::Page,
                        if running {
                            Verdict::Clear
                        } else {
                            Verdict::Firing(format!("{name} task exited: {}", s(&f["exit"])))
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /positions/protection`: core-api's own alarm, set only when a
/// platform order asked for a stop that is not held at the broker.
pub fn protection(v: &Value) -> Vec<Observation> {
    v["positions"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|p| {
                    let id = s(&p["instrument_id"]);
                    // `status: unknown` is core-api saying it could not read
                    // the broker's orders for this symbol (or did not try):
                    // a failed check, which must never resolve a page.
                    let verdict = if p["alarm"].as_bool() == Some(true) {
                        Verdict::Firing(format!(
                            "{id} {} ({}), uncovered {}: {}",
                            s(&p["qty"]),
                            s(&p["status"]),
                            s(&p["uncovered_qty"]),
                            s(&p["reason"])
                        ))
                    } else if p["status"].as_str() == Some("unknown") {
                        Verdict::Unknown(
                            p["reason"].as_str().unwrap_or("status unknown").to_string(),
                        )
                    } else {
                        Verdict::Clear
                    };
                    obs(
                        format!("protection:{id}"),
                        "POSITION UNPROTECTED",
                        Severity::Page,
                        verdict,
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /orders/submissions?status=pending`: a submission past its settle
/// window with no OMS row is an order whose fate is unknown.
pub fn submissions(v: &Value) -> Vec<Observation> {
    v["submissions"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .filter(|r| r["status"] == "pending")
                .map(|r| {
                    let id = s(&r["client_order_id"]);
                    let settled = r["settled"].as_bool() == Some(true) && r["oms_status"].is_null();
                    obs(
                        format!("submission:{id}"),
                        "ORDER FATE UNKNOWN",
                        Severity::Warn,
                        if settled {
                            Verdict::Firing(format!(
                                "{} {} {} submitted and never confirmed; it may or may not have reached the broker",
                                s(&r["instrument_id"]),
                                s(&r["side"]),
                                s(&r["qty"])
                            ))
                        } else {
                            Verdict::Clear
                        },
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /strategies/drift`: an active strategy not confirmed running.
pub fn drift(v: &Value) -> Vec<Observation> {
    v["drifted"]
        .as_array()
        .map(|rows| {
            rows.iter()
                .map(|d| {
                    let id = s(&d["strategy_id"]);
                    obs(
                        format!("drift:{id}"),
                        "STRATEGY NOT RUNNING",
                        Severity::Warn,
                        Verdict::Firing(format!(
                            "{id}: {} (active v{}, reported {})",
                            s(&d["kind"]),
                            s(&d["active_version"]),
                            s(&d["reported_version"])
                        )),
                    )
                })
                .collect()
        })
        .unwrap_or_default()
}

/// `GET /watch/board`: the index watch (DECISIONS 44) has gone quiet. No
/// board at all is a watch that never ran on this host: not a row.
pub fn watch_board(v: &Value, now_ns: i64, stale_mins: i64) -> Vec<Observation> {
    let Some(last) = v["heartbeat"]["last_tick_ns"].as_i64() else {
        return Vec::new();
    };
    let age_mins = (now_ns - last) / 60_000_000_000;
    vec![obs(
        "watch:stale",
        "INDEX WATCH NOT TICKING",
        Severity::Warn,
        if age_mins >= stale_mins {
            Verdict::Firing(format!(
                "last tick {age_mins} min ago: no price events or news are being watched"
            ))
        } else {
            Verdict::Clear
        },
    )]
}

/// `GET /ideas/budget` and `GET /briefs/budget`: the day's cap reached.
pub fn budget(which: &str, v: &Value) -> Observation {
    let remaining = v["remaining_usd"]
        .as_str()
        .and_then(|x| x.parse::<f64>().ok());
    let spent = s(&v["spent_usd"]);
    let cap = s(&v["cap_usd"]);
    obs(
        format!("budget:{which}"),
        "DAILY LLM CAP REACHED",
        Severity::Info,
        match remaining {
            Some(r) if r <= 0.0 => Verdict::Firing(format!(
                "{which}: ${spent} of ${cap} spent today; resumes at midnight ET"
            )),
            _ => Verdict::Clear,
        },
    )
}

/// agent-runner's own worker report (`/ideas/worker`, `/briefs/worker` on
/// agent-runner itself): stopped, or stalled, or failing on the provider.
/// Only the error CLASS is ever shown, never provider text.
pub fn worker(which: &str, v: &Value) -> Vec<Observation> {
    let keys = [
        ("stopped", "LLM WORKER STOPPED"),
        ("provider", "LLM PROVIDER FAILING"),
        ("stalled", "LLM WORKER NOT POLLING"),
    ];
    // A worker that does not exist cannot be stopped, stalled or failing on
    // its provider: every key steps clear, so an alert raised while it was
    // enabled resolves on the read that reports it disabled.
    if v["enabled"].as_bool() != Some(true) {
        return keys
            .iter()
            .map(|(k, title)| {
                obs(
                    format!("worker:{which}:{k}"),
                    title,
                    Severity::Warn,
                    Verdict::Clear,
                )
            })
            .collect();
    }
    let state = v["state"].as_str().unwrap_or("");
    let class = v["last_error_class"].as_str().unwrap_or("");
    // agent-runner never clears `last_error_class` on a later success; a
    // success shows only as `last_finished_at_ns` moving past
    // `last_error_at_ns`. So "the latest run failed" is a timestamp
    // comparison, not a state (the worker is `idle` between runs, failed or
    // not, and `retrying` only inside one run's own backoff).
    let last_err = v["last_error_at_ns"].as_i64();
    let last_fin = v["last_finished_at_ns"].as_i64();
    let latest_run_failed = match (last_err, last_fin) {
        (Some(e), Some(f)) => e >= f,
        (Some(_), None) => true,
        _ => false,
    };
    let provider_class = matches!(class, "provider_status" | "throttled" | "misconfigured");
    // `core_api` was written by a STEP that failed to reach core-api (a
    // claim or a write), overwriting the run's class without a verdict on
    // the provider: unknown, never a resolve. agent-runner now keeps step
    // errors apart (`last_step_error_at_ns`), so only an older agent-runner
    // still reports it here.
    let step_error = class == "core_api" && latest_run_failed;
    let mut out = Vec::new();
    out.push(obs(
        format!("worker:{which}:stopped"),
        "LLM WORKER STOPPED",
        Severity::Warn,
        if state == "stopped" {
            Verdict::Firing(format!("{which} worker stopped: {}", s(&v["stop_reason"])))
        } else {
            Verdict::Clear
        },
    ));
    out.push(obs(
        format!("worker:{which}:provider"),
        "LLM PROVIDER FAILING",
        Severity::Warn,
        if latest_run_failed && provider_class {
            Verdict::Firing(format!(
                "{which} worker's last run failed on the provider (class {class}): check the provider account and key"
            ))
        } else if step_error {
            Verdict::Unknown(format!("{which} worker's last error is a core-api step error; no verdict on the provider"))
        } else {
            Verdict::Clear
        },
    ));
    out.push(obs(
        format!("worker:{which}:stalled"),
        "LLM WORKER NOT POLLING",
        Severity::Warn,
        if v["stalled"].as_bool() == Some(true) {
            Verdict::Firing(format!(
                "{which} worker has not asked for work in over {} s; its task is alive but its loop is not turning",
                s(&v["stale_after_secs"])
            ))
        } else {
            Verdict::Clear
        },
    ));
    out
}

/// How old the newest frame of a class may be before the class is stale,
/// given the US session phase; `None` means never (the market is closed, or
/// the phase is unknown and a false page is worse than a late one). Crypto
/// trades around the clock; a quiet minute on a small pair is normal, five
/// is not.
pub fn stale_after_secs(class: &str, phase: Option<&str>) -> Option<i64> {
    match (class, phase) {
        ("crypto", _) => Some(300),
        ("equities", Some("regular")) => Some(180),
        ("equities", Some("pre_market" | "after_hours")) => Some(900),
        _ => None,
    }
}

/// `GET /marketdata/feeds` (frames stored, per stream and instrument)
/// against `GET /feeds` (which feeds are armed and running) and the session
/// phase: an armed, running market-data feed whose class has no frame newer
/// than the session allows. A socket that reconnects forever stays
/// `running: true` and stores nothing, so `feed:<name>` never fires for it;
/// this is the read that sees it. Keys `stale:equities`, `stale:crypto`.
pub fn staleness(feeds: &Value, md: &Value, phase: Option<&str>, now_ns: i64) -> Vec<Observation> {
    let running = |kinds: &[&str]| {
        feeds["feeds"].as_array().is_some_and(|rows| {
            rows.iter().any(|f| {
                f["armed"].as_bool() == Some(true)
                    && f["running"].as_bool() == Some(true)
                    && kinds.contains(&f["kind"].as_str().unwrap_or(""))
            })
        })
    };
    let as_of = md["as_of_ns"].as_i64().unwrap_or(now_ns);
    let newest = |suffix: &str| -> Option<i64> {
        md["rows"]
            .as_array()?
            .iter()
            .filter(|r| {
                r["instrument_id"]
                    .as_str()
                    .is_some_and(|id| id.ends_with(suffix))
            })
            .filter_map(|r| {
                r["last_recv_ns"]
                    .as_i64()
                    .or_else(|| r["last_event_ns"].as_i64())
            })
            .max()
    };
    let classes = [
        ("equities", &["equity_trades"][..], ".US"),
        ("crypto", &["crypto_trades", "crypto_quotes"][..], ".X"),
    ];
    classes
        .iter()
        .filter(|(_, kinds, _)| running(kinds))
        .filter_map(|(class, _, suffix)| {
            let limit = stale_after_secs(class, phase)?;
            let age = newest(suffix).map(|t| (as_of - t) / 1_000_000_000);
            let verdict = match age {
                Some(a) if a <= limit => Verdict::Clear,
                Some(a) => Verdict::Firing(format!(
                    "no {class} frame for {a} s (limit {limit} s, session {})",
                    phase.unwrap_or("unknown")
                )),
                None => Verdict::Firing(format!(
                    "no {class} frame in the report's window (limit {limit} s, session {})",
                    phase.unwrap_or("unknown")
                )),
            };
            Some(obs(
                format!("stale:{class}"),
                "DATA FEED SILENT",
                Severity::Page,
                verdict,
            ))
        })
        .collect()
}

/// A `/readyz` probe: the body's `status`, or no answer.
pub fn readyz(name: &str, fetch: &crate::core::Fetch) -> Observation {
    use crate::core::Fetch;
    let severity = if name == "core-api" {
        Severity::Page
    } else {
        Severity::Warn
    };
    let verdict = match fetch {
        Fetch::Ok(v) => match v["status"].as_str() {
            Some("ready") => Verdict::Clear,
            Some(other) => Verdict::Firing(format!("{name}: {other}")),
            None => Verdict::Firing(format!("{name}: unrecognised readiness answer")),
        },
        Fetch::Status(code, v) => Verdict::Firing(format!(
            "{name}: HTTP {code} {}",
            v["status"].as_str().unwrap_or("")
        )),
        Fetch::Unreachable(why) => Verdict::Firing(format!("{name}: {why}")),
    };
    obs(
        format!("service:{name}"),
        "SERVICE NOT READY",
        severity,
        verdict,
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn firing(o: &[Observation], key: &str) -> Option<String> {
        o.iter()
            .find(|x| x.key == key)
            .and_then(|x| match &x.verdict {
                Verdict::Firing(d) => Some(d.clone()),
                _ => None,
            })
    }

    #[test]
    fn risk_codes_degrade_one_key_each_and_are_pages_only_when_armed() {
        let v = json!({"submit_enabled": true, "mode": "paper", "risk_degraded": ["gap_stats_stale", "quote_feed"]});
        let o = capabilities(&v);
        assert_eq!(o.len(), 5);
        assert!(firing(&o, "risk:gap_stats_stale").is_some());
        assert!(firing(&o, "risk:quote_feed").is_some());
        assert!(firing(&o, "risk:gap_stats").is_none());
        assert_eq!(
            o.iter()
                .find(|x| x.key == "risk:gap_stats_stale")
                .unwrap()
                .severity,
            Severity::Page
        );
        assert_eq!(
            o.iter()
                .find(|x| x.key == "risk:quote_feed")
                .unwrap()
                .severity,
            Severity::Info
        );
        let disarmed =
            capabilities(&json!({"submit_enabled": false, "risk_degraded": ["gap_stats"]}));
        assert_eq!(
            disarmed
                .iter()
                .find(|x| x.key == "risk:gap_stats")
                .unwrap()
                .severity,
            Severity::Warn
        );
        assert_eq!(mode(&v).as_deref(), Some("paper"));
    }

    #[test]
    fn the_order_path_kinds_map_to_their_alerts() {
        let v = json!({
            "reconcile": {"enabled": true, "kind": "protection_failing", "last_protect_failed": 1, "last_uncovered_instruments": 0, "last_pass_age_secs": 38},
            "broker_updates": {"kind": "unconfirmed", "last_submitted_age_secs": 130}
        });
        let o = order_path(&v, true);
        assert!(firing(&o, "reconcile:protection_sweep")
            .unwrap()
            .contains("failed 1"));
        assert!(firing(&o, "reconcile").is_none());
        assert!(firing(&o, "broker_updates").unwrap().contains("130 s"));
        let stalled = order_path(
            &json!({"reconcile": {"kind": "stalled", "last_pass_age_secs": 412}, "broker_updates": {"kind": "confirmed"}}),
            true,
        );
        assert!(firing(&stalled, "reconcile").unwrap().contains("412"));
        assert!(firing(&stalled, "broker_updates").is_none());
        // Reconcile off is only an alert while submission is armed.
        let off =
            json!({"reconcile": {"kind": "disabled"}, "broker_updates": {"kind": "no_orders"}});
        assert!(firing(&order_path(&off, true), "reconcile").is_some());
        assert!(firing(&order_path(&off, false), "reconcile").is_none());
    }

    #[test]
    fn a_dead_armed_feed_fires_and_a_disarmed_one_is_not_a_row() {
        let v = json!({"feeds": [
            {"name": "alpaca_equities", "armed": true, "running": true},
            {"name": "alpaca_trade_updates", "armed": true, "running": false, "exit": "failed"},
            {"name": "coinbase", "armed": false, "running": false}
        ]});
        let o = feeds(&v);
        assert_eq!(o.len(), 2);
        assert!(firing(&o, "feed:alpaca_equities").is_none());
        assert_eq!(
            firing(&o, "feed:alpaca_trade_updates").as_deref(),
            Some("alpaca_trade_updates task exited: failed")
        );
        assert_eq!(o[1].title, "BROKER STREAM DOWN");
    }

    #[test]
    fn protection_alarms_submissions_drift_and_budget_read_their_rows() {
        let p = protection(&json!({"positions": [
            {"instrument_id": "BTC-USD.X", "qty": "0.04", "status": "unprotected", "uncovered_qty": "0.04", "reason": "protect_failed", "alarm": true},
            {"instrument_id": "AAPL.US", "qty": "10", "status": "protected", "alarm": false},
            {"instrument_id": "SPY.US", "qty": "3", "status": "unknown", "alarm": false, "reason": "the broker's orders for it could not be read"}
        ]}));
        assert!(firing(&p, "protection:BTC-USD.X")
            .unwrap()
            .contains("protect_failed"));
        assert!(firing(&p, "protection:AAPL.US").is_none());
        assert!(
            matches!(&p.iter().find(|o| o.key == "protection:SPY.US").unwrap().verdict, Verdict::Unknown(r) if r.contains("could not be read")),
            "a row core-api could not judge is unknown, never clear"
        );

        let sub = submissions(&json!({"submissions": [
            {"client_order_id": "capy-1", "status": "pending", "settled": true, "oms_status": null, "instrument_id": "SPY.US", "side": "buy", "qty": "5"},
            {"client_order_id": "capy-2", "status": "pending", "settled": false, "oms_status": null},
            {"client_order_id": "capy-3", "status": "pending", "settled": true, "oms_status": "filled"}
        ]}));
        assert!(firing(&sub, "submission:capy-1")
            .unwrap()
            .contains("SPY.US buy 5"));
        assert!(
            firing(&sub, "submission:capy-2").is_none(),
            "not settled yet"
        );
        assert!(
            firing(&sub, "submission:capy-3").is_none(),
            "the ledger has it"
        );

        let d = drift(
            &json!({"drifted": [{"strategy_id": "soxl-swing", "active_version": 2, "reported_version": null, "kind": "stale"}]}),
        );
        assert!(firing(&d, "drift:soxl-swing").unwrap().contains("stale"));
        assert!(drift(&json!({"drifted": []})).is_empty());

        let b = budget(
            "ideas",
            &json!({"spent_usd": "10.00", "cap_usd": "10.00", "remaining_usd": "0"}),
        );
        assert!(matches!(b.verdict, Verdict::Firing(_)));
        let b = budget(
            "ideas",
            &json!({"spent_usd": "1.00", "cap_usd": "10.00", "remaining_usd": "9.00"}),
        );
        assert_eq!(b.verdict, Verdict::Clear);
    }

    #[test]
    fn worker_reports_show_only_the_error_class() {
        // The real shape: idle between runs, the class left behind, the
        // timestamps saying the last run failed.
        let v = json!({"enabled": true, "state": "idle", "last_error_class": "provider_status", "last_error": "Your credit balance is too low", "last_error_at_ns": 200, "last_finished_at_ns": 200});
        let o = worker("ideas", &v);
        let d = firing(&o, "worker:ideas:provider").unwrap();
        assert!(d.contains("provider_status") && !d.contains("credit"));
        // A later success moves last_finished_at_ns past the error: clear.
        let v = json!({"enabled": true, "state": "idle", "last_error_class": "provider_status", "last_error_at_ns": 200, "last_finished_at_ns": 300});
        assert!(firing(&worker("ideas", &v), "worker:ideas:provider").is_none());
        // A non-provider class is not this alert.
        let v = json!({"enabled": true, "state": "idle", "last_error_class": "gate_rejected", "last_error_at_ns": 200, "last_finished_at_ns": 200});
        assert!(firing(&worker("ideas", &v), "worker:ideas:provider").is_none());
        // A loop that stopped polling while the task lives.
        let v = json!({"enabled": true, "state": "idle", "stalled": true, "stale_after_secs": 220});
        assert!(firing(&worker("ideas", &v), "worker:ideas:stalled")
            .unwrap()
            .contains("220"));
        let off = worker("ideas", &json!({"enabled": false, "state": "disabled"}));
        assert!(
            off.len() == 3 && off.iter().all(|x| x.verdict == Verdict::Clear),
            "{off:?}"
        );
        // A core-api step error after a provider failure: unknown, not clear.
        let v = json!({"enabled": true, "state": "retrying", "last_error_class": "core_api", "last_error_at_ns": 230, "last_finished_at_ns": 200});
        assert!(matches!(
            worker("ideas", &v)
                .iter()
                .find(|o| o.key == "worker:ideas:provider")
                .unwrap()
                .verdict,
            Verdict::Unknown(_)
        ));
        let stopped = worker(
            "briefs",
            &json!({"enabled": true, "state": "stopped", "stop_reason": "prompts_missing"}),
        );
        assert!(firing(&stopped, "worker:briefs:stopped")
            .unwrap()
            .contains("prompts_missing"));
    }

    #[test]
    fn readiness_is_clear_only_on_ready() {
        use crate::core::Fetch;
        assert_eq!(
            readyz("gateway", &Fetch::Ok(json!({"status": "ready"}))).verdict,
            Verdict::Clear
        );
        assert!(
            matches!(readyz("gateway", &Fetch::Status(503, json!({"status": "waiting_for_dependency"}))).verdict, Verdict::Firing(d) if d.contains("waiting_for_dependency"))
        );
        let core = readyz("core-api", &Fetch::Unreachable("connection refused".into()));
        assert_eq!(core.severity, Severity::Page);
        assert!(matches!(core.verdict, Verdict::Firing(d) if d.contains("connection refused")));
    }
}

#[cfg(test)]
mod staleness_tests {
    use super::*;
    use serde_json::json;

    const S: i64 = 1_000_000_000;

    fn feeds(equities: bool, crypto: bool) -> Value {
        json!({"feeds": [
            {"name": "alpaca_equities", "kind": "equity_trades", "armed": equities, "running": equities},
            {"name": "coinbase", "kind": "crypto_trades", "armed": crypto, "running": crypto},
            {"name": "alpaca_trade_updates", "kind": "broker_order_updates", "armed": true, "running": true},
        ]})
    }

    fn md(now: i64, eq_age: Option<i64>, cr_age: Option<i64>) -> Value {
        let mut rows = Vec::new();
        if let Some(a) = eq_age {
            rows.push(json!({"stream": "trades", "instrument_id": "AAPL.US", "last_recv_ns": now - a * S}));
        }
        if let Some(a) = cr_age {
            rows.push(json!({"stream": "crypto_mid", "instrument_id": "BTC-USD.X", "last_event_ns": now - a * S}));
        }
        json!({"as_of_ns": now, "rows": rows})
    }

    fn firing(o: &[Observation], key: &str) -> Option<String> {
        o.iter()
            .find(|x| x.key == key)
            .and_then(|x| match &x.verdict {
                Verdict::Firing(d) => Some(d.clone()),
                _ => None,
            })
    }

    #[test]
    fn a_silent_running_feed_fires_by_session_and_class() {
        let now = 10_000 * S;
        let o = staleness(
            &feeds(true, true),
            &md(now, Some(400), Some(30)),
            Some("regular"),
            now,
        );
        assert!(firing(&o, "stale:equities").unwrap().contains("400 s"));
        assert_eq!(firing(&o, "stale:crypto"), None);
        // Extended hours are quieter: 400 s is fine, 1000 s is not.
        let o = staleness(
            &feeds(true, true),
            &md(now, Some(400), Some(30)),
            Some("after_hours"),
            now,
        );
        assert_eq!(firing(&o, "stale:equities"), None);
        let o = staleness(
            &feeds(true, true),
            &md(now, Some(1000), Some(30)),
            Some("pre_market"),
            now,
        );
        assert!(firing(&o, "stale:equities").is_some());
    }

    #[test]
    fn a_closed_or_unknown_session_never_pages_equities_but_crypto_is_always_judged() {
        let now = 10_000 * S;
        for phase in [Some("closed"), None] {
            let o = staleness(&feeds(true, true), &md(now, None, Some(900)), phase, now);
            assert!(o.iter().all(|x| x.key != "stale:equities"), "{phase:?}");
            assert!(firing(&o, "stale:crypto").unwrap().contains("900 s"));
        }
    }

    #[test]
    fn a_class_with_no_rows_at_all_is_stale_and_a_disarmed_class_is_not_a_row() {
        let now = 10_000 * S;
        let o = staleness(
            &feeds(true, false),
            &md(now, None, None),
            Some("regular"),
            now,
        );
        assert!(firing(&o, "stale:equities").unwrap().contains("window"));
        assert!(
            o.iter().all(|x| x.key != "stale:crypto"),
            "crypto is not armed here"
        );
        let o = staleness(
            &feeds(false, false),
            &md(now, None, None),
            Some("regular"),
            now,
        );
        assert!(o.is_empty());
    }

    #[test]
    fn the_limits_are_the_documented_ones() {
        assert_eq!(stale_after_secs("equities", Some("regular")), Some(180));
        assert_eq!(stale_after_secs("equities", Some("after_hours")), Some(900));
        assert_eq!(stale_after_secs("equities", Some("closed")), None);
        assert_eq!(stale_after_secs("crypto", Some("closed")), Some(300));
        assert_eq!(stale_after_secs("crypto", None), Some(300));
    }
}
