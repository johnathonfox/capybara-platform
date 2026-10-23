//! **Idea pipeline** (UI gaps #69, #74, #75, #77): what the committee worker
//! (agent-runner) and the scanner (idea-scout) say they are doing, from their
//! own reports (`contracts::idea_ops`), passed through by core-api.
//!
//! Deployment facts, not account facts. A failed read is UNKNOWN, never idle
//! or stopped, and never a guessed schedule: the scan time shown is the one
//! the scout computes, so a premarket host never reads "after the close".
//! Ages are measured on each report's own clock (`generated_at_ns`), never
//! the browser's.

use contracts::idea_ops::{
    degraded, drop_reason, scan_failure, scan_note, scan_outcome, scan_window, scout_state,
    stop_reason, worker_state, IdeaWorkerReport, ScoutReport,
};
use dioxus::prelude::*;

use crate::app::Route;
use crate::components::ui::{chip_class, et_date, format_et, Tone, MICRO_LABEL};

/// `12s`, `4m`, `3h`, `2d`: how long before `now_ns` `then_ns` was.
pub fn ago(now_ns: i64, then_ns: i64) -> String {
    let s = (now_ns - then_ns).max(0) / 1_000_000_000;
    if s < 90 {
        format!("{s}s")
    } else if s < 90 * 60 {
        format!("{}m", s / 60)
    } else if s < 36 * 3_600 {
        format!("{}h", s / 3_600)
    } else {
        format!("{}d", s / 86_400)
    }
}

fn since_restart(started_at_ns: i64) -> String {
    format!("since it restarted at {}", format_et(started_at_ns))
}

/// The worker's state chip: tone, label, and a title explaining it.
pub fn worker_chip(r: &IdeaWorkerReport) -> (Tone, String, String) {
    if r.stalled {
        return (
            Tone::Warn,
            "NOT POLLING".into(),
            format!(
                "The worker has not asked for work in over {}s; its task is alive but its loop is not turning.",
                r.stale_after_secs.unwrap_or(0)
            ),
        );
    }
    match r.state.as_str() {
        worker_state::DISABLED => (
            Tone::Neutral,
            "OFF".into(),
            format!(
                "{} is off on this deployment: no idea is analysed here.",
                r.flag.as_deref().unwrap_or("IDEA_WORKER_ENABLED")
            ),
        ),
        worker_state::STARTING => (
            Tone::Info,
            "STARTING".into(),
            "Building its LLM provider; it has not asked for work yet.".into(),
        ),
        worker_state::IDLE => (
            Tone::Good,
            "ARMED · IDLE".into(),
            "Polling for ready ideas; none is waiting.".into(),
        ),
        worker_state::PAUSED_BUDGET => (
            Tone::Warn,
            "PAUSED · DAILY BUDGET".into(),
            "core-api refused its last claim: today's LLM spend cap is reached. It resumes when core-api's New York day rolls over.".into(),
        ),
        worker_state::ANALYZING => {
            let sym = r.current.as_ref().map(|c| c.symbol.as_str()).unwrap_or("?");
            (
                Tone::Info,
                format!("ANALYZING · {sym}"),
                "A committee run is in progress.".into(),
            )
        }
        worker_state::RETRYING => (
            Tone::Warn,
            "RETRYING".into(),
            "Its last step could not reach core-api, or core-api answered with an error; it tries again next poll.".into(),
        ),
        worker_state::STOPPED => {
            let how = r.exit.as_deref().unwrap_or("ended");
            let why = match r.stop_reason.as_deref() {
                Some(stop_reason::PROVIDER_MISCONFIGURED) => " · LLM provider misconfigured",
                Some(stop_reason::CLIENT_INVALID) => " · core-api client invalid",
                _ => "",
            };
            (
                Tone::Bad,
                format!("STOPPED · {how}{why}"),
                "The worker's task has ended; no idea is analysed until agent-runner restarts. Its health check can still read ready.".into(),
            )
        }
        other => (
            Tone::Warn,
            format!("STATE {}", other.to_uppercase()),
            "A state this build does not know.".into(),
        ),
    }
}

/// The provider chip: which LLM, and whether it spends money.
pub fn provider_chip(r: &IdeaWorkerReport) -> Option<(Tone, String)> {
    let p = r.provider.as_deref()?;
    Some(match r.live {
        Some(false) => (
            Tone::Warn,
            format!("{} · no real analysis", p.to_uppercase()),
        ),
        _ => (Tone::Info, format!("{} · LIVE", p.to_uppercase())),
    })
}

/// The facts after the chips: cap, models, last poll, counts.
pub fn worker_facts(r: &IdeaWorkerReport) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(cap) = &r.run_cap_usd {
        out.push(format!("cap ${cap} a run"));
    }
    if let Some(m) = &r.models_by_tier {
        let names: Vec<&str> = [m.frontier.as_deref(), m.cheap.as_deref()]
            .into_iter()
            .flatten()
            .collect();
        if !names.is_empty() {
            out.push(names.join(" + "));
        }
    }
    if let Some(c) = &r.current {
        out.push(format!(
            "running {}",
            ago(r.generated_at_ns, c.started_at_ns)
        ));
    } else if let Some(t) = r.last_claim_at_ns {
        out.push(format!(
            "last asked for work {} ago",
            ago(r.generated_at_ns, t)
        ));
    }
    if r.runs_reported > 0 {
        out.push(format!(
            "{} run{} reported, {} failed, {}",
            r.runs_reported,
            if r.runs_reported == 1 { "" } else { "s" },
            r.runs_failed,
            since_restart(r.started_at_ns)
        ));
    }
    if let (Some(class), Some(_)) = (&r.last_error_class, r.last_error_at_ns) {
        out.push(format!("last error: {}", error_class_label(class)));
    }
    out
}

/// A committee run's error class (`contracts::idea_ops::run_error`), in words.
pub fn error_class_label(class: &str) -> String {
    use contracts::idea_ops::run_error as e;
    match class {
        e::RUN_CAP => "hit its per-run spend cap".into(),
        e::THROTTLED => "the LLM provider throttled it".into(),
        e::PROVIDER_STATUS => "the LLM provider answered with an error".into(),
        e::TRANSPORT => "could not reach the LLM provider".into(),
        e::PARSE => "the model's answer could not be parsed".into(),
        e::EMPTY_RESPONSE => "the model returned nothing usable".into(),
        e::REFUSED => "the model refused".into(),
        e::TOKENS_EXHAUSTED => "the model spent its token limit before answering".into(),
        e::MISCONFIGURED => "the LLM provider is misconfigured".into(),
        e::MISSING_PROMPT => "a prompt file is missing".into(),
        e::LEASE_LAPSED => "its lease lapsed with no report".into(),
        e::CORE_API => "could not reach core-api".into(),
        other => other.replace('_', " "),
    }
}

/// The scan schedule as the scout computes it, or `None` when it has none
/// (disabled, or a report without one).
pub fn schedule_line(r: &ScoutReport) -> Option<String> {
    // A stopped or stalled scout runs no scan, whatever its schedule says.
    if r.state != scout_state::RUNNING || r.stalled {
        return None;
    }
    let s = r.schedule.as_ref()?;
    let window = match s.window.as_str() {
        scan_window::PREVIOUS_SESSION => "premarket, scans the previous session",
        scan_window::SAME_SESSION => "after the close, scans that day's session",
        _ => "scans a session",
    };
    let top = s.top_n.map(|n| format!(" · top {n}")).unwrap_or_default();
    let next = match (s.due, s.next_at_ns) {
        (true, _) => " · due now".to_string(),
        (false, Some(t)) => format!(" · next {}", format_et(t)),
        (false, None) => String::new(),
    };
    Some(format!(
        "Daily scan · weekdays {} ET · {window}{top}{next}",
        s.at_et
    ))
}

/// The funnel version the scout's scans run (`schedule.funnel`, one of
/// `contracts::idea_ops::funnel`), as sent, for the scanner row's facts. Kept
/// while stopped or stalled (it says which funnel the scans that did run
/// used); `None` for a disabled scout, which runs none, and from a scout that
/// predates the field.
pub fn funnel_fact(r: &ScoutReport) -> Option<String> {
    if r.state == scout_state::DISABLED {
        return None;
    }
    let f = r.schedule.as_ref()?.funnel.as_deref()?;
    Some(format!("funnel {f}"))
}

/// What today's scan did, from the scout's own record.
pub fn today_line(r: &ScoutReport) -> (Tone, String) {
    let Some(t) = &r.today else {
        return (Tone::Neutral, "No record of today yet.".into());
    };
    // Only an attempt made on this New York date is today's.
    let todays = r
        .last_attempt
        .as_ref()
        .filter(|a| et_date(a.at_ns) == t.date_et);
    let max = r
        .schedule
        .as_ref()
        .and_then(|s| s.max_attempts)
        .unwrap_or(0);
    match t.note.as_deref() {
        Some(scan_note::WEEKEND) => return (Tone::Neutral, "Weekend: no scan today.".into()),
        Some(scan_note::ALREADY_RAN_TODAY) => {
            return (
                Tone::Good,
                "Today's scan already ran (before the scout last restarted).".into(),
            )
        }
        Some(scan_note::CORE_API_UNREACHABLE) => {
            return (
                Tone::Warn,
                "Waiting for core-api: the scout could not check whether today's scan already ran, so it has not scanned yet.".into(),
            )
        }
        Some(scan_note::GAVE_UP) => {
            let last = todays
                .and_then(|a| a.failure.as_ref())
                .map(|f| format!(" (last: {})", failure_text(f)))
                .unwrap_or_default();
            return (
                Tone::Bad,
                format!(
                    "Gave up for today after {} failed attempt{}{last}; the next weekday tries again.",
                    t.attempts,
                    if t.attempts == 1 { "" } else { "s" }
                ),
            );
        }
        _ => {}
    }
    match todays {
        None if t.attempts == 0 => (
            Tone::Neutral,
            format!("No attempt yet today ({}).", since_restart(r.started_at_ns)),
        ),
        None => (
            Tone::Warn,
            format!("{} attempt(s) today, none recorded by this process.", t.attempts),
        ),
        Some(a) => match a.outcome.as_str() {
            scan_outcome::POSTED => (
                Tone::Good,
                format!(
                    "Scanned at {}: {} posted, {} new idea{}.",
                    format_et(a.at_ns),
                    a.posted.unwrap_or(0),
                    a.inserted.unwrap_or(0),
                    if a.inserted == Some(1) { "" } else { "s" }
                ),
            ),
            scan_outcome::NO_SESSION => (
                Tone::Neutral,
                format!(
                    "Nothing to scan at {} (a market holiday, or the session's data is not out yet).",
                    format_et(a.at_ns)
                ),
            ),
            scan_outcome::SESSION_ALREADY_POSTED => (
                Tone::Neutral,
                "That session was already scanned; nothing new to post.".into(),
            ),
            scan_outcome::FAILED => {
                let why = a
                    .failure
                    .as_ref()
                    .map(failure_text)
                    .unwrap_or_else(|| "unknown cause".into());
                let left = if t.done || max == 0 {
                    String::new()
                } else {
                    format!(" · attempt {} of {max}", t.attempts)
                };
                (
                    Tone::Bad,
                    format!("Scan failed at {}: {why}{left}.", format_et(a.at_ns)),
                )
            }
            other => (Tone::Warn, format!("Last attempt: {other}.")),
        },
    }
}

/// `massive rate-limited it (429)`: which source, what happened, the status.
fn failure_text(f: &contracts::idea_ops::ScanFailure) -> String {
    let status = f.status.map(|s| format!(" ({s})")).unwrap_or_default();
    format!("{} {}{status}", f.source, failure_kind_label(&f.kind))
}

fn failure_kind_label(kind: &str) -> &'static str {
    match kind {
        scan_failure::REFUSED => "refused the request (key or plan)",
        scan_failure::RATE_LIMITED => "rate-limited it",
        scan_failure::NOT_FOUND => "had no such data",
        scan_failure::UPSTREAM => "failed upstream",
        scan_failure::MALFORMED => "answered with data it could not use",
        scan_failure::TRANSPORT => "could not be reached",
        scan_failure::STATUS => "answered with an error",
        _ => "failed",
    }
}

/// When the scout's latest tick failed (a core-api or context step; it
/// retries next poll), say so: the chip alone would stay RUNNING.
pub fn tick_error_line(r: &ScoutReport) -> Option<String> {
    let err = r.last_tick_error_at_ns?;
    if r.last_tick_at_ns.is_some_and(|t| t > err) {
        return None;
    }
    Some(format!(
        "Its last tick failed at {}; it retries every {}s.",
        format_et(err),
        r.poll_secs.unwrap_or(0)
    ))
}

/// The scout's state chip.
pub fn scout_chip(r: &ScoutReport) -> (Tone, String) {
    if r.stalled {
        return (Tone::Warn, "NOT TICKING".into());
    }
    match r.state.as_str() {
        scout_state::DISABLED => (Tone::Neutral, "OFF".into()),
        scout_state::RUNNING => (Tone::Good, "RUNNING".into()),
        scout_state::STOPPED => (
            Tone::Bad,
            format!("STOPPED · {}", r.exit.as_deref().unwrap_or("ended")),
        ),
        other => (Tone::Warn, format!("STATE {}", other.to_uppercase())),
    }
}

/// A scan's drop reason, in words.
pub fn drop_label(key: &str) -> String {
    match key {
        drop_reason::NOT_EQUITY_SYMBOL => "not a US stock symbol".into(),
        drop_reason::HELD => "already held".into(),
        drop_reason::HELD_UNKNOWN => "holdings could not be read".into(),
        drop_reason::NO_PREVIOUS_CLOSE => "no previous close".into(),
        drop_reason::BELOW_SHORTLIST => "below the shortlist".into(),
        drop_reason::BARS_UNAVAILABLE => "no daily bars".into(),
        drop_reason::PRICE_BELOW_FLOOR => "price below the floor".into(),
        drop_reason::AVG_VOLUME_BELOW_FLOOR => "volume below the floor".into(),
        drop_reason::SPREAD_TOO_WIDE => "spread too wide".into(),
        drop_reason::INSUFFICIENT_HISTORY => "too little history".into(),
        drop_reason::EARNINGS_BLACKOUT => "earnings blackout".into(),
        drop_reason::NO_RECENT_NEWS => "no recent news".into(),
        drop_reason::MALFORMED_SYMBOL => "malformed symbol".into(),
        drop_reason::MALFORMED_DIRECTION => "malformed direction".into(),
        drop_reason::COOLDOWN => "in cooldown".into(),
        drop_reason::ALREADY_OPEN => "already has an open idea".into(),
        // The swing funnel's (F-44 D).
        drop_reason::MOVE_TOO_EXTENDED => "moved too far in a day".into(),
        drop_reason::DOLLAR_VOLUME_BELOW_FLOOR => "dollar volume below the floor".into(),
        drop_reason::NOT_TRADABLE_AT_BROKER => "not tradable at the broker".into(),
        drop_reason::CAP_TIER_EXCLUDED => "excluded cap tier".into(),
        drop_reason::ASSET_CLASS_EXCLUDED => "excluded security type".into(),
        drop_reason::BLANK_CHECK => "blank-check company".into(),
        drop_reason::TOO_VOLATILE => "too volatile".into(),
        drop_reason::MOVE_TOO_EXTENDED_ATR => "moved too many ATRs in a day".into(),
        drop_reason::RUN_TOO_EXTENDED => "20-day run too large".into(),
        drop_reason::VOLUME_FRENZY => "volume frenzy".into(),
        drop_reason::PINNED_AFTER_GAP => "pinned after a gap".into(),
        drop_reason::CORPORATE_ACTION => "recent corporate action".into(),
        drop_reason::PENDING_CORPORATE_ACTION => "corporate action pending".into(),
        drop_reason::LEVEL_TOO_FAR => "setup level too far".into(),
        drop_reason::GEOMETRY_RR_BELOW_FLOOR => "reward to risk below the floor".into(),
        drop_reason::STOP_TOO_TIGHT => "stop too tight".into(),
        drop_reason::SHORT_NOT_SHORTABLE => "short setup, not shortable".into(),
        drop_reason::NO_SETUP => "no setup".into(),
        drop_reason::SETUP_QUOTA_FULL => "setup quota full".into(),
        other => other.replace('_', " "),
    }
}

/// A failed-open source, in words.
pub fn degraded_label(key: &str) -> String {
    match key {
        degraded::MOVERS_UNAVAILABLE => {
            "Movers screener unavailable: the universe was built without it".into()
        }
        degraded::EARNINGS_CALENDAR_UNAVAILABLE => {
            "Earnings calendar unavailable: the earnings blackout was not applied".into()
        }
        degraded::SNAPSHOTS_UNAVAILABLE => "Snapshots unavailable: spreads were not checked".into(),
        degraded::ASSET_LIST_UNAVAILABLE => {
            "Broker asset list unavailable: tradability was not checked and no shorts were admitted"
                .into()
        }
        degraded::UNIVERSE_FACTS_UNAVAILABLE => {
            "Universe facts unavailable: the cap-tier, security-type and blank-check rules were not applied"
                .into()
        }
        degraded::CORPORATE_ACTIONS_UNAVAILABLE => {
            "Corporate actions unavailable: splits, mergers and spin-offs were not checked".into()
        }
        degraded::BENCHMARK_UNAVAILABLE => {
            "Benchmark bars unavailable: relative strength was scored neutral".into()
        }
        other => format!("{} (degraded)", other.replace('_', " ")),
    }
}

/// A scan's `dropped` map split into drops (largest first) and fail-open
/// markers. Tolerant: a value that is not a count is skipped.
pub fn split_dropped(v: &serde_json::Value) -> (Vec<(String, i64)>, Vec<String>) {
    let mut drops = Vec::new();
    let mut markers = Vec::new();
    if let Some(map) = v.as_object() {
        for (k, n) in map {
            if degraded::ALL.contains(&k.as_str()) {
                markers.push(k.clone());
            } else if let Some(n) = n.as_i64().filter(|n| *n > 0) {
                drops.push((k.clone(), n));
            }
        }
    }
    drops.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
    markers.sort();
    (drops, markers)
}

/// The pipeline strip: the worker and the scout, each from its own report.
#[component]
pub fn PipelineStrip(
    worker: Option<Result<IdeaWorkerReport, ServerFnError>>,
    scout: Option<Result<ScoutReport, ServerFnError>>,
) -> Element {
    rsx! {
        section { class: "mb-4 rounded-xl border border-slate-200 bg-white p-3 text-sm",
            "aria-label": "Idea pipeline",
            div { class: "mb-2 flex items-baseline justify-between",
                span { class: MICRO_LABEL, "Idea pipeline · this deployment" }
            }
            WorkerRow { worker }
            ScoutRows { scout }
        }
    }
}

#[component]
fn WorkerRow(worker: Option<Result<IdeaWorkerReport, ServerFnError>>) -> Element {
    match worker {
        None => rsx! {
            div { class: "text-xs text-slate-500", "Committee worker · reading…" }
        },
        Some(Err(_)) => rsx! {
            div { class: "flex flex-wrap items-center gap-2",
                span { class: "font-medium text-slate-700", "Committee worker" }
                span { class: chip_class(Tone::Warn), "UNKNOWN" }
                span { class: "text-xs text-slate-600",
                    "agent-runner could not be asked; this is not the same as idle or stopped."
                }
            }
        },
        Some(Ok(r)) => {
            let (tone, label, title) = worker_chip(&r);
            let provider = provider_chip(&r);
            let facts = worker_facts(&r);
            let current = r.current.clone();
            rsx! {
                div { class: "flex flex-wrap items-center gap-2",
                    span { class: "font-medium text-slate-700", "Committee worker" }
                    span { class: chip_class(tone), title: "{title}", "{label}" }
                    if let Some((pt, pl)) = provider {
                        span { class: chip_class(pt), "{pl}" }
                    }
                    if let Some(c) = current {
                        Link {
                            to: Route::IdeaDetail { id: c.idea_id.clone() },
                            class: "text-xs text-brand-strong underline",
                            "open {c.symbol}"
                        }
                    }
                    for f in facts {
                        span { class: "text-xs text-slate-500", "{f}" }
                    }
                }
            }
        }
    }
}

#[component]
fn ScoutRows(scout: Option<Result<ScoutReport, ServerFnError>>) -> Element {
    match scout {
        None => rsx! {
            div { class: "mt-2 text-xs text-slate-500", "Scanner · reading…" }
        },
        Some(Err(_)) => rsx! {
            div { class: "mt-2 flex flex-wrap items-center gap-2",
                span { class: "font-medium text-slate-700", "Scanner" }
                span { class: chip_class(Tone::Warn), "UNKNOWN" }
                span { class: "text-xs text-slate-600",
                    "idea-scout could not be asked; the scan schedule and today's attempts are unknown."
                }
            }
        },
        Some(Ok(r)) => {
            let (tone, label) = scout_chip(&r);
            let schedule = schedule_line(&r);
            let funnel = funnel_fact(&r);
            let disabled = r.state == scout_state::DISABLED;
            let stopped = r.state == scout_state::STOPPED;
            let tick_error = tick_error_line(&r);
            let flag = r
                .flag
                .clone()
                .unwrap_or_else(|| "IDEA_SCOUT_ENABLED".into());
            let (ttone, today) = today_line(&r);
            rsx! {
                div { class: "mt-2 flex flex-wrap items-center gap-2",
                    span { class: "font-medium text-slate-700", "Scanner" }
                    span { class: chip_class(tone), "{label}" }
                    if disabled {
                        span { class: "text-xs text-slate-600", "{flag} is off on this deployment: no daily scan runs here." }
                    } else if let Some(s) = schedule {
                        span { class: "text-xs text-slate-600", "{s}" }
                    } else if stopped {
                        span { class: "text-xs text-slate-600", "No scan runs until idea-scout restarts." }
                    }
                    if let Some(f) = funnel {
                        span { class: "text-xs text-slate-500", "{f}" }
                    }
                }
                if let Some(line) = tick_error {
                    div { class: "mt-1 text-xs text-amber-900", "{line}" }
                }
                if !disabled {
                    div { class: "mt-1 flex flex-wrap items-center gap-2 text-xs",
                        span { class: chip_class(ttone), "TODAY" }
                        span { class: "text-slate-600", "{today}" }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::idea_ops::{
        funnel, kind, CurrentRun, ModelsByTier, ScanAttempt, ScanDay, ScanFailure, ScanSchedule,
    };
    use serde_json::json;

    const S: i64 = 1_000_000_000;
    // 2026-10-09 13:00:00Z.
    const NOW: i64 = 1_791_550_800 * S;

    fn worker(state: &str) -> IdeaWorkerReport {
        serde_json::from_value(json!({
            "kind": kind::IDEA_WORKER, "generated_at_ns": NOW, "started_at_ns": NOW - 3_600 * S,
            "enabled": true, "state": state, "provider": "anthropic", "live": true,
            "run_cap_usd": "2", "stale_after_secs": 90
        }))
        .unwrap()
    }

    #[test]
    fn worker_states_read_as_what_they_are() {
        assert_eq!(worker_chip(&worker("idle")).1, "ARMED · IDLE");
        assert_eq!(
            worker_chip(&worker("paused_budget")).1,
            "PAUSED · DAILY BUDGET"
        );
        let mut a = worker("analyzing");
        a.current = Some(CurrentRun {
            run_id: 1,
            idea_id: "idea_x".into(),
            symbol: "AAPL".into(),
            started_at_ns: NOW - 125 * S,
        });
        assert_eq!(worker_chip(&a).1, "ANALYZING · AAPL");
        assert!(worker_facts(&a).iter().any(|f| f == "running 2m"));
        let mut s = worker("stopped");
        s.exit = Some("failed".into());
        s.stop_reason = Some("provider_misconfigured".into());
        let (tone, label, title) = worker_chip(&s);
        assert_eq!(tone, Tone::Bad);
        assert_eq!(label, "STOPPED · failed · LLM provider misconfigured");
        assert!(title.contains("can still read ready"));
        let mut d = worker("disabled");
        d.flag = Some("IDEA_WORKER_ENABLED".into());
        assert_eq!(worker_chip(&d).0, Tone::Neutral);
        assert!(worker_chip(&d).2.contains("IDEA_WORKER_ENABLED"));
        assert_eq!(worker_chip(&worker("brand_new")).1, "STATE BRAND_NEW");
    }

    #[test]
    fn a_stall_outranks_the_state_and_mock_is_called_out() {
        let mut w = worker("idle");
        w.stalled = true;
        assert_eq!(worker_chip(&w).1, "NOT POLLING");
        let mut m = worker("idle");
        m.provider = Some("mock".into());
        m.live = Some(false);
        assert_eq!(
            provider_chip(&m),
            Some((Tone::Warn, "MOCK · no real analysis".into()))
        );
        assert_eq!(
            provider_chip(&worker("idle")),
            Some((Tone::Info, "ANTHROPIC · LIVE".into()))
        );
    }

    #[test]
    fn worker_facts_name_cap_models_and_counts_since_restart() {
        let mut w = worker("idle");
        w.models_by_tier = Some(ModelsByTier {
            frontier: Some("claude-opus-5-5".into()),
            cheap: Some("claude-haiku-5-5".into()),
        });
        w.last_claim_at_ns = Some(NOW - 30 * S);
        w.runs_reported = 3;
        w.runs_failed = 1;
        w.last_error_class = Some("throttled".into());
        w.last_error_at_ns = Some(NOW - 600 * S);
        let f = worker_facts(&w);
        assert_eq!(f[0], "cap $2 a run");
        assert_eq!(f[1], "claude-opus-5-5 + claude-haiku-5-5");
        assert_eq!(f[2], "last asked for work 30s ago");
        assert!(f[3].starts_with("3 runs reported, 1 failed, since it restarted at"));
        assert_eq!(f[4], "last error: the LLM provider throttled it");
    }

    fn scout() -> ScoutReport {
        ScoutReport {
            kind: kind::IDEA_SCOUT.into(),
            generated_at_ns: NOW,
            started_at_ns: NOW - 7_200 * S,
            enabled: true,
            state: "running".into(),
            flag: None,
            exit: None,
            schedule: Some(ScanSchedule {
                at_et: "08:30".into(),
                window: scan_window::PREVIOUS_SESSION.into(),
                weekdays_only: true,
                top_n: Some(5),
                max_attempts: Some(3),
                funnel: None,
                next_at_ns: Some(NOW - 30 * 60 * S),
                due: false,
            }),
            today: Some(ScanDay {
                date_et: "2026-10-09".into(),
                attempts: 0,
                done: false,
                note: None,
                deferred_at_ns: None,
            }),
            last_attempt: None,
            last_tick_at_ns: Some(NOW - 10 * S),
            last_tick_error_at_ns: None,
            poll_secs: Some(30),
            stale_after_secs: Some(660),
            stalled: false,
        }
    }

    #[test]
    fn the_schedule_is_the_scouts_and_names_the_premarket_window() {
        let line = schedule_line(&scout()).unwrap();
        assert!(line.starts_with("Daily scan · weekdays 08:30 ET · premarket, scans the previous session · top 5 · next "), "{line}");
        let mut due = scout();
        due.schedule.as_mut().unwrap().due = true;
        assert!(schedule_line(&due).unwrap().ends_with("· due now"));
        let mut off = scout();
        off.schedule = None;
        assert_eq!(
            schedule_line(&off),
            None,
            "no schedule is never a guessed one"
        );
    }

    #[test]
    fn the_funnel_is_a_fact_only_when_the_scout_names_one() {
        let mut swing = scout();
        swing.schedule.as_mut().unwrap().funnel = Some(funnel::SWING_V1.into());
        assert_eq!(funnel_fact(&swing).as_deref(), Some("funnel swing_v1"));
        // The schedule's own line is the same with or without it.
        assert_eq!(schedule_line(&swing), schedule_line(&scout()));
        // A scout that predates the field names none: no fact, never a guess.
        assert_eq!(funnel_fact(&scout()), None);
        // Stopped or stalled, the schedule line goes but the funnel the scans
        // ran stays.
        let mut stopped = swing.clone();
        stopped.state = scout_state::STOPPED.into();
        assert_eq!(schedule_line(&stopped), None);
        assert_eq!(funnel_fact(&stopped).as_deref(), Some("funnel swing_v1"));
        let mut stalled = swing.clone();
        stalled.stalled = true;
        assert_eq!(funnel_fact(&stalled).as_deref(), Some("funnel swing_v1"));
        // A disabled scout runs no scan, whatever it sends.
        let mut off = swing;
        off.state = scout_state::DISABLED.into();
        assert_eq!(funnel_fact(&off), None);
    }

    #[test]
    fn today_reads_failures_with_their_class_and_attempts() {
        let mut r = scout();
        r.today.as_mut().unwrap().attempts = 2;
        r.last_attempt = Some(ScanAttempt {
            at_ns: NOW - 60 * S,
            outcome: "failed".into(),
            as_of: None,
            session_date: None,
            universe: None,
            ranked: None,
            posted: None,
            inserted: None,
            macro_stored: None,
            failure: Some(ScanFailure {
                source: "massive".into(),
                kind: "rate_limited".into(),
                status: Some(429),
            }),
        });
        let (tone, line) = today_line(&r);
        assert_eq!(tone, Tone::Bad);
        assert!(line.contains("massive rate-limited it (429)"), "{line}");
        assert!(line.contains("attempt 2 of 3"), "{line}");

        let mut gave = scout();
        let t = gave.today.as_mut().unwrap();
        t.attempts = 3;
        t.note = Some(scan_note::GAVE_UP.into());
        assert!(today_line(&gave)
            .1
            .starts_with("Gave up for today after 3 failed attempts;"));
        gave.last_attempt = r.last_attempt.clone();
        let line = today_line(&gave).1;
        assert!(
            line.contains("3 failed attempts (last: massive rate-limited it (429))"),
            "{line}"
        );

        let none = scout();
        let (_, l) = today_line(&none);
        assert!(
            l.starts_with("No attempt yet today (since it restarted at"),
            "{l}"
        );
        assert!(!l.contains("no failures"));
    }

    #[test]
    fn yesterdays_attempt_is_not_todays() {
        let mut r = scout();
        // Posted on the 8th; the report's today is the 9th with no attempt.
        r.last_attempt = Some(ScanAttempt {
            at_ns: NOW - 86_400 * S,
            outcome: "posted".into(),
            as_of: None,
            session_date: None,
            universe: None,
            ranked: None,
            posted: Some(5),
            inserted: Some(3),
            macro_stored: None,
            failure: None,
        });
        let (_, line) = today_line(&r);
        assert!(line.starts_with("No attempt yet today"), "{line}");
    }

    #[test]
    fn a_stopped_or_stalled_scout_promises_no_scan_and_a_failed_tick_shows() {
        let mut stopped = scout();
        stopped.state = "stopped".into();
        assert_eq!(schedule_line(&stopped), None);
        let mut stalled = scout();
        stalled.stalled = true;
        assert_eq!(schedule_line(&stalled), None);

        let mut failing = scout();
        failing.last_tick_at_ns = Some(NOW - 10 * S);
        failing.last_tick_error_at_ns = Some(NOW - 9 * S);
        assert!(tick_error_line(&failing)
            .unwrap()
            .contains("retries every 30s"));
        failing.last_tick_at_ns = Some(NOW - 2 * S);
        assert_eq!(tick_error_line(&failing), None, "a later tick started");
    }

    #[test]
    fn dropped_splits_counts_from_fail_open_markers() {
        let v = json!({"held": 2, "below_shortlist": 40, "earnings_calendar_unavailable": 1,
                       "price_below_floor": 7, "odd": "x"});
        let (drops, markers) = split_dropped(&v);
        assert_eq!(
            drops,
            vec![
                ("below_shortlist".to_string(), 40),
                ("price_below_floor".to_string(), 7),
                ("held".to_string(), 2)
            ]
        );
        assert_eq!(markers, vec!["earnings_calendar_unavailable".to_string()]);
        assert!(degraded_label(&markers[0]).contains("blackout was not applied"));
        assert_eq!(split_dropped(&json!(null)), (vec![], vec![]));
    }

    #[test]
    fn the_swing_funnels_markers_are_markers_and_each_says_what_it_skipped() {
        let v = json!({"no_setup": 30, "corporate_action": 2,
                       "asset_list_unavailable": 1, "benchmark_unavailable": 1});
        let (drops, markers) = split_dropped(&v);
        assert_eq!(
            drops,
            vec![
                ("no_setup".to_string(), 30),
                ("corporate_action".to_string(), 2)
            ]
        );
        assert_eq!(
            markers,
            vec![
                "asset_list_unavailable".to_string(),
                "benchmark_unavailable".to_string()
            ]
        );
        assert_eq!(drop_label(&drops[1].0), "recent corporate action");
        // Every marker has its own sentence, never the generic fallback.
        for m in degraded::ALL {
            let l = degraded_label(m);
            assert!(!l.ends_with("(degraded)") && l.contains(": "), "{m}: {l}");
        }
    }

    #[test]
    fn the_strip_says_unknown_for_a_failed_read_never_idle() {
        let html = crate::testing::render(
            PipelineStrip,
            PipelineStripProps {
                worker: Some(Err(ServerFnError::new("x"))),
                scout: Some(Err(ServerFnError::new("x"))),
            },
        );
        assert!(html.contains("UNKNOWN"));
        assert!(
            !html.contains("IDLE") && !html.contains("STOPPED"),
            "{html}"
        );
        assert!(
            !html.contains("17:00") && !html.contains("after the close"),
            "{html}"
        );
    }

    #[test]
    fn the_strip_renders_a_live_worker_and_a_disabled_scout() {
        let mut off = scout();
        off.state = "disabled".into();
        off.enabled = false;
        off.flag = Some("IDEA_SCOUT_ENABLED".into());
        off.schedule = None;
        let html = crate::testing::render(
            PipelineStrip,
            PipelineStripProps {
                worker: Some(Ok(worker("idle"))),
                scout: Some(Ok(off)),
            },
        );
        assert!(
            html.contains("ARMED · IDLE") && html.contains("ANTHROPIC · LIVE"),
            "{html}"
        );
        assert!(html.contains("IDEA_SCOUT_ENABLED is off"), "{html}");
        assert!(!html.contains("Daily scan"), "{html}");
    }

    #[test]
    fn the_scanner_row_names_its_funnel_beside_the_schedule() {
        let strip = |scout: ScoutReport| {
            crate::testing::render(
                PipelineStrip,
                PipelineStripProps {
                    worker: Some(Ok(worker("idle"))),
                    scout: Some(Ok(scout)),
                },
            )
        };
        let mut movers = scout();
        movers.schedule.as_mut().unwrap().funnel = Some(funnel::MOVERS_V1.into());
        let html = strip(movers);
        assert!(
            html.contains("Daily scan · weekdays 08:30 ET") && html.contains("funnel movers_v1"),
            "{html}"
        );
        let html = strip(scout());
        assert!(
            html.contains("Daily scan") && !html.contains("funnel "),
            "{html}"
        );
    }
}
