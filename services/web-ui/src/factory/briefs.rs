//! Pure helpers for strategy briefs on `/factory` (DECISIONS 22): what a
//! brief's status, verdict and failures mean in words. Everything shown as a
//! verdict is core-api's own promotion record (`RegistryVerdictView`), never
//! the worker's claim.

use contracts::brief_ops::{
    brief_status, run_error, worker_state, BriefView, BriefWorkerReport, RegistryVerdictView,
};

use crate::components::ui::Tone;

/// A brief's status chip: tone, label, and a title explaining it.
pub fn status_chip(b: &BriefView) -> (Tone, &'static str, String) {
    match b.status.as_str() {
        // DECISIONS 23: a brief on a stock just followed waits for its
        // history; without this it would look stuck at QUEUED.
        brief_status::QUEUED
            if b.waiting_for.as_deref() == Some(contracts::brief_ops::waiting_for::HISTORY) =>
        {
            (
                Tone::Info,
                "WAITING FOR HISTORY",
                "Its stock was just followed. The history loader is storing about 3 years of minute bars; the brief worker picks it up once that is done.".into(),
            )
        }
        brief_status::QUEUED => (
            Tone::Info,
            "QUEUED",
            "Waiting for the brief worker to pick it up.".into(),
        ),
        brief_status::AUTHORING => (
            Tone::Info,
            "AUTHORING",
            "The agents are writing the spec, or core-api's gate is backtesting it.".into(),
        ),
        brief_status::DONE => match b.latest.as_ref().and_then(|v| v.verdict.as_deref()) {
            Some("Pass") if b.latest.as_ref().is_some_and(|v| v.active) => (
                Tone::Good,
                "APPROVED",
                "core-api's promotion gate approved the version, and an admin has activated it.".into(),
            ),
            Some("Pass") => (
                Tone::Good,
                "APPROVED",
                "core-api's promotion gate approved the version. It is not running until an admin activates it.".into(),
            ),
            Some(_) => (
                Tone::Warn,
                "REJECTED",
                "core-api's promotion gate rejected the version.".into(),
            ),
            None => (Tone::Neutral, "DONE", "Finished.".into()),
        },
        brief_status::FAILED => (
            Tone::Bad,
            "FAILED",
            reason_label(b.status_reason.as_deref()).to_string(),
        ),
        brief_status::CANCELLED => (Tone::Neutral, "CANCELLED", "Cancelled before it ran.".into()),
        brief_status::EXPIRED => (
            Tone::Neutral,
            "EXPIRED",
            "Nobody picked it up before it expired.".into(),
        ),
        _ => (Tone::Neutral, "UNKNOWN", b.status.clone()),
    }
}

/// Why a brief is long-only, in words (`long_only_reason`).
pub fn long_only_reason_label(reason: &str) -> &'static str {
    match reason {
        "crypto" => "crypto cannot be sold short at the broker",
        "not_shortable" => "the broker will not short this equity",
        _ => "you asked for long only",
    }
}

/// Why a brief failed, in words.
pub fn reason_label(reason: Option<&str>) -> &'static str {
    match reason {
        Some("unpromoted") => "A version was registered, but core-api recorded no verdict for it.",
        Some("failed_after_register") => {
            "The run failed after registering a version; the brief is not authored again."
        }
        Some("lapsed_after_register") => {
            "The worker stopped reporting after registering a version that has no verdict yet."
        }
        Some("lapsed") => "The worker stopped reporting, and no attempts are left.",
        _ => "The run failed, and no attempts are left.",
    }
}

/// A failed run's `run_error` class, in words.
pub fn error_class_label(class: &str) -> &'static str {
    match class {
        run_error::RUN_CAP => "stopped at its per-run spend cap",
        run_error::THROTTLED => "the model provider was rate-limiting",
        run_error::PROVIDER_STATUS => "the model provider returned an error",
        run_error::TRANSPORT => "the model provider could not be reached",
        run_error::PARSE | run_error::EMPTY_RESPONSE => "a model answer could not be read",
        run_error::REFUSED => "a model declined to answer",
        run_error::TOKENS_EXHAUSTED => "a model ran out of tokens",
        run_error::MISCONFIGURED => "the worker is misconfigured",
        run_error::MISSING_PROMPT => "a prompt file is missing",
        run_error::INVALID_SPEC => "the spec the agents wrote did not validate",
        run_error::INSUFFICIENT_HISTORY => {
            "too little stored price history for the gate's backtest (nothing was spent)"
        }
        run_error::BARS_UNAVAILABLE => "stored prices could not be read (nothing was spent)",
        run_error::BACKTEST => "the local backtest could not run",
        run_error::REGISTRY_REFUSED => "core-api's registry refused the spec",
        run_error::REGISTRY_UNREACHABLE => "core-api's registry could not be reached",
        run_error::LEASE_LAPSED => "the worker stopped reporting",
        run_error::CORE_API => "core-api could not be reached",
        run_error::OTHER => "failed for a reason with no class",
        _ => "failed",
    }
}

/// A contradiction between the spec and the brief.
pub fn brief_check_label(check: &str) -> String {
    match check {
        "short_side_on_long_only" => {
            "The spec sells short, but the brief asked for long only. Do not activate it.".into()
        }
        other => crate::components::ui::humanize(other),
    }
}

/// core-api's verdict on the brief's version, in one line. `open`: the
/// brief is still queued or authoring, so a missing verdict is one the gate
/// has not given yet rather than one it never will.
pub fn verdict_line(v: &RegistryVerdictView, open: bool) -> String {
    let head = format!("v{}", v.version);
    match v.verdict.as_deref() {
        Some("Pass") if v.active => format!("{head} approved by core-api's gate, and active."),
        Some("Pass") => format!(
            "{head} approved by core-api's gate. Not running: an admin activates it on its page."
        ),
        Some(_) if v.violations.is_empty() => format!("{head} rejected by core-api's gate."),
        Some(_) => format!(
            "{head} rejected by core-api's gate: {}.",
            v.violations
                .iter()
                .map(|k| crate::components::ui::humanize(&snake(k)))
                .collect::<Vec<_>>()
                .join(", ")
        ),
        None if open => format!("{head} registered; core-api's gate is judging it."),
        None => format!("{head} registered; no verdict recorded."),
    }
}

/// `MinTrades` -> `min_trades`, so `humanize` can read a violation kind.
fn snake(pascal: &str) -> String {
    let mut out = String::with_capacity(pascal.len() + 4);
    for (i, c) in pascal.chars().enumerate() {
        if c.is_ascii_uppercase() {
            if i > 0 {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
        } else {
            out.push(c);
        }
    }
    out
}

pub fn can_cancel(b: &BriefView) -> bool {
    b.status == brief_status::QUEUED
}

pub fn is_open(b: &BriefView) -> bool {
    brief_status::OPEN.contains(&b.status.as_str())
}

/// The brief's cost so far, said as what it is: a run in progress has not
/// reported, and a lapsed run is held at its cap.
pub fn cost_text(b: &BriefView) -> String {
    let mut s = format!("${}", b.cost_usd);
    if b.status == brief_status::AUTHORING {
        s.push_str(" + a run in progress");
    }
    if b.cost_estimated {
        s.push_str(" (estimated)");
    }
    s
}

/// The brief worker in one line: tone and words. `Err` is unknown, never off.
pub fn worker_line(r: Option<&Result<BriefWorkerReport, String>>) -> (Tone, String) {
    let r = match r {
        None => return (Tone::Neutral, "Checking the brief worker…".into()),
        Some(Err(_)) => return (
            Tone::Warn,
            "The brief worker's state is unknown: core-api could not ask it. Briefs still queue."
                .into(),
        ),
        Some(Ok(r)) => r,
    };
    let provider = match (r.provider.as_deref(), r.live) {
        (Some(p), Some(true)) => format!(" on {p} (live, spends money)"),
        (Some(p), _) => format!(" on {p} (no spend)"),
        _ => String::new(),
    };
    let cap = r
        .run_cap_usd
        .as_deref()
        .map(|c| format!(", up to ${c} a run"))
        .unwrap_or_default();
    if r.stalled {
        return (
            Tone::Warn,
            "The brief worker has stopped asking for work; briefs will wait.".into(),
        );
    }
    match r.state.as_str() {
        worker_state::DISABLED => (
            Tone::Neutral,
            format!(
                "Strategy authoring is off on this deployment ({}).",
                r.flag.as_deref().unwrap_or("BRIEF_WORKER_ENABLED")
            ),
        ),
        worker_state::STOPPED => (
            Tone::Bad,
            format!(
                "The brief worker has stopped{}: briefs will queue but nothing authors them.",
                r.stop_reason
                    .as_deref()
                    .map(|s| format!(" ({})", crate::components::ui::humanize(s)))
                    .unwrap_or_default()
            ),
        ),
        worker_state::PAUSED_BUDGET => (
            Tone::Warn,
            "Today's brief budget is spent; queued briefs wait for tomorrow (New York time)."
                .into(),
        ),
        worker_state::AUTHORING | worker_state::VERIFYING => {
            let what = r
                .current
                .as_ref()
                .map(|c| match c.version {
                    Some(v) => format!(" ({} v{v}: core-api's gate is judging it)", c.strategy_id),
                    None => format!(" ({}: the agents are writing it)", c.strategy_id),
                })
                .unwrap_or_default();
            (Tone::Info, format!("Authoring a strategy{provider}{what}."))
        }
        worker_state::RETRYING => (
            Tone::Warn,
            "The brief worker could not reach core-api, or core-api answered with an error; it keeps retrying.".into(),
        ),
        worker_state::STARTING => (Tone::Info, "The brief worker is starting.".into()),
        worker_state::IDLE => (Tone::Good, format!("Ready{provider}{cap}.")),
        other => (
            Tone::Warn,
            format!("The brief worker reports a state this build does not know ({other})."),
        ),
    }
}

/// Whether the form should send: a worker that is off or stopped would
/// leave the brief queued until it expires.
pub fn worker_accepts(r: Option<&Result<BriefWorkerReport, String>>) -> bool {
    !matches!(r, Some(Ok(w)) if w.state == worker_state::DISABLED || w.state == worker_state::STOPPED)
}

/// `12 / 1000`: the objective's length against core-api's limits, and
/// whether it fits.
pub fn objective_count(text: &str, min: i64, max: i64) -> (String, bool) {
    let n = text.trim().chars().count() as i64;
    (format!("{n} / {max}"), n >= min && n <= max)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_long_only_reason_reads_in_words() {
        assert_eq!(
            long_only_reason_label("not_shortable"),
            "the broker will not short this equity"
        );
        assert_eq!(
            long_only_reason_label("crypto"),
            "crypto cannot be sold short at the broker"
        );
        assert_eq!(
            long_only_reason_label("operator"),
            "you asked for long only"
        );
    }

    fn brief(status: &str, verdict: Option<&str>) -> BriefView {
        BriefView {
            id: "brief_0123456789abcdef0123456789abcdef".into(),
            instrument_id: "MSFT.US".into(),
            objective: "x".into(),
            long_only: true,
            long_only_reason: "operator".into(),
            strategy_id: "msft-us-1a2b".into(),
            strategy_id_source: "derived".into(),
            status: status.into(),
            status_reason: None,
            attempts: 1,
            max_attempts: 2,
            created_by: "op".into(),
            created_at: "2026-10-09T12:00:00Z".into(),
            finished_at: None,
            cost_usd: "0.4".into(),
            runs: 1,
            latest: verdict.map(|v| RegistryVerdictView {
                strategy_id: "msft-us-1a2b".into(),
                version: 3,
                status: "approved".into(),
                verdict: Some(v.into()),
                violations: vec!["MinTrades".into(), "StatedNeqRecomputed".into()],
                active: false,
            }),
            latest_brief_check: None,
            latest_error_class: None,
            cost_estimated: false,
            waiting_for: None,
        }
    }

    /// A queued brief on a stock just followed says what it waits for, so
    /// it does not look stuck (DECISIONS 23).
    #[test]
    fn a_queued_brief_waiting_for_history_says_so() {
        let mut b = brief("queued", None);
        b.waiting_for = Some(contracts::brief_ops::waiting_for::HISTORY.into());
        let (_, label, title) = status_chip(&b);
        assert_eq!(label, "WAITING FOR HISTORY");
        assert!(title.contains("history loader"), "{title}");
        // Only a queued brief waits.
        b.status = "authoring".into();
        assert_eq!(status_chip(&b).1, "AUTHORING");
    }

    #[test]
    fn a_done_brief_reads_core_apis_verdict() {
        assert_eq!(status_chip(&brief("done", Some("Pass"))).1, "APPROVED");
        assert_eq!(status_chip(&brief("done", Some("Fail"))).1, "REJECTED");
        assert_eq!(status_chip(&brief("queued", None)).1, "QUEUED");
        let (tone, label, title) = status_chip(&BriefView {
            status_reason: Some("unpromoted".into()),
            ..brief("failed", None)
        });
        assert_eq!((tone, label), (Tone::Bad, "FAILED"));
        assert!(title.contains("no verdict"), "{title}");
    }

    #[test]
    fn the_verdict_line_names_the_violations_and_says_approval_is_not_running() {
        let b = brief("done", Some("Fail"));
        assert_eq!(
            verdict_line(b.latest.as_ref().unwrap(), false),
            "v3 rejected by core-api's gate: Min trades, Stated neq recomputed."
        );
        let b = brief("done", Some("Pass"));
        assert!(verdict_line(b.latest.as_ref().unwrap(), false).contains("an admin activates it"));
        let mut judging = b.latest.clone().unwrap();
        judging.verdict = None;
        assert!(verdict_line(&judging, true).contains("is judging it"));
        assert!(verdict_line(&judging, false).contains("no verdict recorded"));
    }

    #[test]
    fn every_run_error_class_has_words() {
        for c in run_error::ALL {
            assert_ne!(error_class_label(c), "failed", "{c}");
        }
        assert!(error_class_label(run_error::INSUFFICIENT_HISTORY).contains("nothing was spent"));
    }

    #[test]
    fn a_cost_in_progress_or_held_at_its_cap_says_so() {
        assert_eq!(cost_text(&brief("done", Some("Pass"))), "$0.4");
        assert_eq!(
            cost_text(&brief("authoring", None)),
            "$0.4 + a run in progress"
        );
        let held = BriefView {
            cost_estimated: true,
            ..brief("queued", None)
        };
        assert_eq!(cost_text(&held), "$0.4 (estimated)");
    }

    #[test]
    fn only_a_queued_brief_can_be_cancelled() {
        assert!(can_cancel(&brief("queued", None)));
        assert!(!can_cancel(&brief("authoring", None)));
    }

    fn report(state: &str) -> BriefWorkerReport {
        serde_json::from_value(serde_json::json!({
            "kind": "brief_worker", "generated_at_ns": 2, "started_at_ns": 1,
            "enabled": state != "disabled", "state": state, "flag": "BRIEF_WORKER_ENABLED",
            "provider": "anthropic", "live": true, "run_cap_usd": "2"
        }))
        .unwrap()
    }

    #[test]
    fn the_form_holds_back_only_for_a_worker_that_is_off_or_stopped() {
        assert!(!worker_accepts(Some(&Ok(report("disabled")))));
        assert!(!worker_accepts(Some(&Ok(report("stopped")))));
        assert!(worker_accepts(Some(&Ok(report("idle")))));
        assert!(worker_accepts(Some(&Err("unreachable".into()))));
        assert!(worker_accepts(None));
        let (_, line) = worker_line(Some(&Ok(report("idle"))));
        assert_eq!(
            line,
            "Ready on anthropic (live, spends money), up to $2 a run."
        );
        let (tone, line) = worker_line(Some(&Err("x".into())));
        assert_eq!(tone, Tone::Warn);
        assert!(line.contains("unknown"), "{line}");
        assert_eq!(worker_line(Some(&Ok(report("starting")))).0, Tone::Info);
        let (tone, line) = worker_line(Some(&Ok(report("hibernating"))));
        assert_eq!(tone, Tone::Warn, "an unknown state is never ready");
        assert!(line.contains("hibernating"));
    }

    #[test]
    fn the_counter_holds_the_objective_to_core_apis_limits() {
        assert_eq!(
            objective_count("  short ", 10, 1000),
            ("5 / 1000".into(), false)
        );
        assert!(objective_count("Buy pullbacks in an uptrend", 10, 1000).1);
    }
}
