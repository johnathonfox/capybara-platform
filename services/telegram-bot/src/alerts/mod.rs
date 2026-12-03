//! The alert poller: every `poll_secs` it reads the sources, evaluates them,
//! steps the state machine per key, and hands the effects to the sender. In
//! memory on purpose: core-api holds the durable record of everything the
//! bot reports on, and a restart re-announces what is firing, in one
//! message, which is the right failure mode for an alerting component.

pub mod state;
pub mod watch;

use std::collections::BTreeMap;
use std::time::Duration;

use serde_json::Value;

use crate::config::TelegramConfig;
use crate::core::{CoreApi, Fetch};
use state::{Entry, Observation, Policy, Severity, Verdict};

/// A source is one read; its failure freezes its keys and steps `check:<name>`.
#[derive(Debug)]
struct Read {
    source: String,
    fetch: Fetch,
}

pub struct Poller {
    pub cfg: TelegramConfig,
    pub core: CoreApi,
    pub entries: BTreeMap<String, Entry>,
    /// `paper` or `live`, from the last good `/capabilities` read.
    pub mode: Option<String>,
    pub armed: bool,
    /// The US session phase from the last good `/market/session` read
    /// (`pre_market` | `regular` | `after_hours` | `closed`): staleness is
    /// judged against it.
    pub session_phase: Option<String>,
    /// The last good `/feeds` report: which feeds are armed and running,
    /// for the staleness read that follows it.
    last_feeds: Option<Value>,
    /// `(source key, url)` per readiness target, built once: the source
    /// name is part of every `check:` key and must not be allocated per cycle.
    readyz: Vec<(String, String)>,
    /// The last index-watch event sent (DECISIONS 44); `None` until the
    /// first read places it.
    watch_cursor: Option<i64>,
    /// The last desk recommendation sent (DECISIONS 45, W7); the same.
    rec_cursor: Option<i64>,
    review_cursor: Option<i64>,
}

/// One rendered announcement, ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Announcement {
    pub severity: Severity,
    pub text: String,
}

impl Poller {
    pub fn new(cfg: TelegramConfig, core: CoreApi) -> Self {
        let readyz = cfg
            .readyz_targets
            .iter()
            .map(|(name, url)| (format!("readyz:{name}"), format!("{url}/readyz")))
            .collect();
        Self {
            cfg,
            core,
            entries: BTreeMap::new(),
            mode: None,
            armed: false,
            session_phase: None,
            last_feeds: None,
            readyz,
            watch_cursor: None,
            rec_cursor: None,
            review_cursor: None,
        }
    }

    fn policy(&self, key: &str) -> Policy {
        // Services ride out a rolling deploy; everything else fires at once.
        let hold_secs = if key.starts_with("service:") { 120 } else { 0 };
        Policy {
            hold_secs,
            remind_secs: (self.cfg.remind_mins * 60) as i64,
            unknown_after: self.cfg.unknown_after,
        }
    }

    /// Read every source once (concurrently), evaluate, and step. Returns the
    /// announcements in a stable order.
    pub async fn cycle(&mut self, now_ns: i64) -> Vec<Announcement> {
        let reads = self.read_all().await;
        let mut announcements = Vec::new();
        for r in reads {
            let fx = self.apply(r, now_ns);
            announcements.extend(fx);
        }
        announcements.extend(self.watch_feed(now_ns).await);
        announcements.extend(self.rec_feed(now_ns).await);
        announcements.extend(self.review_feed(now_ns).await);
        metrics::gauge!("telegram_alerts_firing")
            .set(self.entries.values().filter(|e| e.is_firing()).count() as f64);
        announcements
    }

    async fn read_all(&self) -> Vec<Read> {
        let c = &self.core;
        let mut reads = Vec::new();
        let ideas_worker = format!("{}/ideas/worker", self.cfg.agent_runner_url);
        let briefs_worker = format!("{}/briefs/worker", self.cfg.agent_runner_url);
        let (caps, session, op, feeds, md, prot, subs, drift, ib, bb, iw, bw, wb) = tokio::join!(
            c.get("/capabilities"),
            c.get("/market/session"),
            c.get("/system/order-path"),
            c.get("/feeds"),
            c.get("/marketdata/feeds"),
            c.get("/positions/protection"),
            c.get("/orders/submissions?status=pending&limit=50"),
            c.get("/strategies/drift"),
            c.get("/ideas/budget"),
            c.get("/briefs/budget"),
            c.get_plain(&ideas_worker),
            c.get_plain(&briefs_worker),
            c.get("/watch/board"),
        );
        // Order matters below: `session` and `feeds` are applied before
        // `md-feeds`, which judges staleness against both.
        for (source, fetch) in [
            ("capabilities", caps),
            ("session", session),
            ("order-path", op),
            ("feeds", feeds),
            ("md-feeds", md),
            ("protection", prot),
            ("submissions", subs),
            ("drift", drift),
            ("ideas-budget", ib),
            ("briefs-budget", bb),
            ("ideas-worker", iw),
            ("briefs-worker", bw),
            ("watch-board", wb),
        ] {
            reads.push(Read {
                source: source.to_string(),
                fetch,
            });
        }
        // The readiness probes run together too: a dead host answers after
        // its connect timeout, and eleven of them in a row would stretch one
        // cycle past the poll interval.
        let probes =
            futures_util::future::join_all(self.readyz.iter().map(|(_, url)| c.get_plain(url)))
                .await;
        for ((source, _), fetch) in self.readyz.iter().zip(probes) {
            reads.push(Read {
                source: source.clone(),
                fetch,
            });
        }
        reads
    }

    fn apply(&mut self, read: Read, now_ns: i64) -> Vec<Announcement> {
        let Read { source, fetch } = read;
        let source = source.as_str();
        let read = Read {
            source: source.to_string(),
            fetch,
        };
        // A 404 from a route that is unmounted while the arm is off is not a
        // failed read: the condition does not exist on this host.
        let disarmed_404 =
            matches!(&read.fetch, Fetch::Status(404, _)) && matches!(source, "protection");
        let observations: Vec<Observation> = match (&read.fetch, source) {
            (_, _) if disarmed_404 => Vec::new(),
            (Fetch::Ok(v), "capabilities") => {
                self.mode = watch::mode(v).or(self.mode.take());
                self.armed = watch::submit_enabled(v);
                watch::capabilities(v)
            }
            (Fetch::Ok(v), "session") => {
                self.session_phase = v["phase"].as_str().map(str::to_string);
                Vec::new()
            }
            (Fetch::Ok(v), "order-path") => watch::order_path(v, self.armed),
            (Fetch::Ok(v), "feeds") => {
                self.last_feeds = Some(v.clone());
                watch::feeds(v)
            }
            (Fetch::Ok(v), "md-feeds") => match &self.last_feeds {
                Some(feeds) => watch::staleness(feeds, v, self.session_phase.as_deref(), now_ns),
                None => Vec::new(),
            },
            (Fetch::Ok(v), "protection") => watch::protection(v),
            (Fetch::Ok(v), "submissions") => watch::submissions(v),
            (Fetch::Ok(v), "drift") => watch::drift(v),
            (Fetch::Ok(v), "ideas-budget") => vec![watch::budget("ideas", v)],
            (Fetch::Ok(v), "briefs-budget") => vec![watch::budget("briefs", v)],
            (Fetch::Ok(v), "ideas-worker") => watch::worker("ideas", v),
            (Fetch::Ok(v), "briefs-worker") => watch::worker("briefs", v),
            (Fetch::Ok(v), "watch-board") => {
                watch::watch_board(v, now_ns, self.cfg.watch_stale_mins)
            }
            (fetch, s) if s.starts_with("readyz:") => {
                vec![watch::readyz(s.strip_prefix("readyz:").unwrap_or(s), fetch)]
            }
            (Fetch::Ok(_), _) => Vec::new(),
            (failed, _) => {
                // The source could not be read: say so (after the streak) and
                // freeze its keys. Nothing resolves on a failed read.
                let reason = failed.failure().unwrap_or_default();
                return self.step_one(
                    Observation {
                        key: format!("check:{source}"),
                        title: "COULD NOT CHECK".into(),
                        severity: Severity::Warn,
                        verdict: Verdict::Unknown(reason),
                    },
                    now_ns,
                );
            }
        };
        // Keys this source owned last time but did not report now have
        // cleared (a position closed, a submission resolved): step them clear.
        // This cycle's truth is stepped BEFORE the check key, so a recovery
        // line can say what is true now (state.rs emits CheckRecovered after
        // the transition for the same reason); the check line is then put
        // first in the output so it still reads first.
        let mut out = Vec::new();
        let prefixes = owned_prefixes(source);
        let reported: Vec<String> = observations.iter().map(|o| o.key.clone()).collect();
        let vanished: Vec<Entry> = self
            .entries
            .values()
            .filter(|e| prefixes.iter().any(|p| e.key.starts_with(p)) && !reported.contains(&e.key))
            .cloned()
            .collect();
        for e in vanished {
            out.extend(self.step_one(
                Observation {
                    key: e.key.clone(),
                    title: e.title.clone(),
                    severity: e.severity,
                    verdict: Verdict::Clear,
                },
                now_ns,
            ));
        }
        for o in observations {
            out.extend(self.step_one(o, now_ns));
        }
        let mut head = self.step_one(
            Observation {
                key: format!("check:{source}"),
                title: "COULD NOT CHECK".into(),
                severity: Severity::Warn,
                verdict: Verdict::Clear,
            },
            now_ns,
        );
        head.extend(out);
        head
    }

    fn step_one(&mut self, obs: Observation, now_ns: i64) -> Vec<Announcement> {
        let policy = self.policy(&obs.key);
        let prev = self.entries.remove(&obs.key);
        let (entry, mut effects) = state::step(prev, obs, now_ns, &policy);
        // A check key's "firing" fact is about the SOURCE's keys, which only
        // the poller can see; the state machine fills in a placeholder.
        if let Some(src) = entry.key.strip_prefix("check:") {
            let firing = self
                .entries
                .values()
                .any(|e| e.is_firing() && source_owns(src, &e.key));
            for fx in &mut effects {
                match fx {
                    state::Effect::CouldNotCheck { firing: f, .. }
                    | state::Effect::CheckRecovered { firing: f } => *f = firing,
                    _ => {}
                }
            }
        }
        let out = effects
            .iter()
            .map(|fx| Announcement {
                severity: entry.severity,
                text: crate::render::alert(&entry, fx, self.mode.as_deref(), now_ns),
            })
            .collect();
        // A clear entry with nothing pending is dropped so the map holds only
        // what is firing, holding, or unknown.
        if entry.is_firing()
            || matches!(entry.phase, state::Phase::Holding { .. })
            || entry.unknown_streak > 0
        {
            self.entries.insert(entry.key.clone(), entry);
        }
        out
    }

    /// The keys currently firing, for `/status` and the start-up line.
    pub fn firing(&self) -> Vec<&Entry> {
        self.entries.values().filter(|e| e.is_firing()).collect()
    }

    /// What could not be checked: a source whose read keeps failing (its
    /// `check:` key mid-streak) or a row core-api itself could not judge (a
    /// `protection:<id>` with `status: unknown`), so no summary says
    /// "Nothing is firing" while something is unknown.
    pub fn unchecked(&self) -> Vec<&Entry> {
        self.entries
            .values()
            .filter(|e| e.unknown_streak > 0)
            .collect()
    }

    /// The index watch's events (DECISIONS 44): each notifying event after
    /// the cursor, sent once, oldest first. The first read places the
    /// cursor before anything created inside the catch-up window and sends
    /// nothing itself (the start-up line goes first); the next cycle sends
    /// what it placed the cursor before. A failed read moves nothing and
    /// steps `check:watch-events`, so a page is late, never lost.
    async fn watch_feed(&mut self, now_ns: i64) -> Vec<Announcement> {
        let path = match self.watch_cursor {
            None => "/watch/events?notify=true&limit=50".to_string(),
            Some(c) => format!("/watch/events?notify=true&after_id={c}&limit=50"),
        };
        let fetch = self.core.get(&path).await;
        self.watch_step(fetch, now_ns)
    }

    fn watch_step(&mut self, fetch: Fetch, now_ns: i64) -> Vec<Announcement> {
        let check = |verdict| Observation {
            key: "check:watch-events".into(),
            title: "COULD NOT CHECK".into(),
            severity: Severity::Warn,
            verdict,
        };
        let events = match &fetch {
            Fetch::Ok(v) => v["events"].as_array().cloned().unwrap_or_default(),
            failed => {
                let reason = failed.failure().unwrap_or_default();
                return self.step_one(check(Verdict::Unknown(reason)), now_ns);
            }
        };
        let mut out = self.step_one(check(Verdict::Clear), now_ns);
        let id = |e: &Value| e["id"].as_i64().unwrap_or(0);
        match self.watch_cursor {
            None => {
                // Newest first: the cursor goes before the oldest event
                // inside the window, or at the newest when none is.
                let window_start = now_ns - self.cfg.watch_catchup_mins * 60_000_000_000;
                let recent = events
                    .iter()
                    .filter(|e| e["created_at_ns"].as_i64().unwrap_or(0) >= window_start)
                    .map(id)
                    .min();
                let newest = events.iter().map(id).max().unwrap_or(0);
                self.watch_cursor = Some(recent.map(|r| r - 1).unwrap_or(newest));
            }
            Some(cursor) => {
                let mut next = cursor;
                for e in &events {
                    next = next.max(id(e));
                    let severity = match e["severity"].as_str() {
                        Some("page") => Severity::Page,
                        Some("warn") => Severity::Warn,
                        _ => Severity::Info,
                    };
                    out.push(Announcement {
                        severity,
                        text: crate::render::watch_event(e, self.mode.as_deref()),
                    });
                }
                metrics::counter!("telegram_watch_events_total").increment(events.len() as u64);
                self.watch_cursor = Some(next);
            }
        }
        out
    }

    /// The desk's recommendations (DECISIONS 45, W7): each after the
    /// cursor, sent once, oldest first, like the watch's events: the first
    /// read places the cursor before those issued inside the catch-up
    /// window. Recommendations only, never orders, and labelled
    /// unvalidated: none has passed its pre-registered test.
    async fn rec_feed(&mut self, now_ns: i64) -> Vec<Announcement> {
        let path = match self.rec_cursor {
            None => "/watch/recommendations?limit=50".to_string(),
            Some(c) => format!("/watch/recommendations?after_id={c}&limit=50"),
        };
        let fetch = self.core.get(&path).await;
        self.rec_step(fetch, now_ns)
    }

    fn rec_step(&mut self, fetch: Fetch, now_ns: i64) -> Vec<Announcement> {
        let check = |verdict| Observation {
            key: "check:watch-recs".into(),
            title: "COULD NOT CHECK".into(),
            severity: Severity::Warn,
            verdict,
        };
        let recs = match &fetch {
            Fetch::Ok(v) => v["recommendations"].as_array().cloned().unwrap_or_default(),
            failed => {
                let reason = failed.failure().unwrap_or_default();
                return self.step_one(check(Verdict::Unknown(reason)), now_ns);
            }
        };
        let mut out = self.step_one(check(Verdict::Clear), now_ns);
        let id = |r: &Value| r["id"].as_i64().unwrap_or(0);
        match self.rec_cursor {
            None => {
                let window_start = now_ns - self.cfg.watch_catchup_mins * 60_000_000_000;
                let recent = recs
                    .iter()
                    .filter(|r| r["issued_at_ns"].as_i64().unwrap_or(0) >= window_start)
                    .map(id)
                    .min();
                let newest = recs.iter().map(id).max().unwrap_or(0);
                self.rec_cursor = Some(recent.map(|r| r - 1).unwrap_or(newest));
            }
            Some(cursor) => {
                let mut next = cursor;
                for r in &recs {
                    next = next.max(id(r));
                    // Audible: the operator asked for these on the phone.
                    out.push(Announcement {
                        severity: Severity::Warn,
                        text: crate::render::watch_recommendation(r, self.mode.as_deref()),
                    });
                }
                metrics::counter!("telegram_watch_recommendations_total")
                    .increment(recs.len() as u64);
                self.rec_cursor = Some(next);
            }
        }
        out
    }

    /// The frontier take on a page (W3): each finished review after the
    /// cursor, sent once, oldest first, silently (the page itself already
    /// rang). The first read places the cursor before those finished inside
    /// the catch-up window. A read, never a recommendation.
    async fn review_feed(&mut self, now_ns: i64) -> Vec<Announcement> {
        let path = match self.review_cursor {
            None => "/watch/reviews?limit=50".to_string(),
            Some(c) => format!("/watch/reviews?after_id={c}&limit=50"),
        };
        let fetch = self.core.get(&path).await;
        self.review_step(fetch, now_ns)
    }

    fn review_step(&mut self, fetch: Fetch, now_ns: i64) -> Vec<Announcement> {
        let check = |verdict| Observation {
            key: "check:watch-reviews".into(),
            title: "COULD NOT CHECK".into(),
            severity: Severity::Warn,
            verdict,
        };
        let reviews = match &fetch {
            Fetch::Ok(v) => v["reviews"].as_array().cloned().unwrap_or_default(),
            failed => {
                let reason = failed.failure().unwrap_or_default();
                return self.step_one(check(Verdict::Unknown(reason)), now_ns);
            }
        };
        let mut out = self.step_one(check(Verdict::Clear), now_ns);
        let id = |r: &Value| r["id"].as_i64().unwrap_or(0);
        match self.review_cursor {
            None => {
                let window_start = now_ns - self.cfg.watch_catchup_mins * 60_000_000_000;
                let recent = reviews
                    .iter()
                    .filter(|r| r["created_at_ns"].as_i64().unwrap_or(0) >= window_start)
                    .map(id)
                    .min();
                let newest = reviews.iter().map(id).max().unwrap_or(0);
                self.review_cursor = Some(recent.map(|r| r - 1).unwrap_or(newest));
            }
            Some(cursor) => {
                let mut next = cursor;
                for r in &reviews {
                    next = next.max(id(r));
                    out.push(Announcement {
                        severity: Severity::Info,
                        text: crate::render::watch_review(r, self.mode.as_deref()),
                    });
                }
                metrics::counter!("telegram_watch_reviews_total").increment(reviews.len() as u64);
                self.review_cursor = Some(next);
            }
        }
        out
    }

    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.cfg.poll_secs)
    }
}

/// Whether `key` is one of `source`'s own alerts: every source, for the
/// check-key messages ("its firing alert stands").
fn source_owns(source: &str, key: &str) -> bool {
    match source {
        "capabilities" => key.starts_with("risk:"),
        "order-path" => matches!(
            key,
            "reconcile:protection_sweep" | "reconcile" | "broker_updates"
        ),
        "feeds" => key.starts_with("feed:"),
        "md-feeds" => key.starts_with("stale:"),
        "protection" => key.starts_with("protection:"),
        "submissions" => key.starts_with("submission:"),
        "drift" => key.starts_with("drift:"),
        "ideas-budget" => key == "budget:ideas",
        "briefs-budget" => key == "budget:briefs",
        "ideas-worker" => key.starts_with("worker:ideas:"),
        "briefs-worker" => key.starts_with("worker:briefs:"),
        "watch-board" => key == "watch:stale",
        "watch-recs" => false,
        _ => source
            .strip_prefix("readyz:")
            .is_some_and(|name| key == format!("service:{name}")),
    }
}

/// The key prefixes a source owns, so a key it stops reporting is cleared.
/// Only sources whose keys come and go (a position closed, a submission
/// resolved); a source with a fixed key set steps each key itself.
fn owned_prefixes(source: &str) -> Vec<&'static str> {
    match source {
        "protection" => vec!["protection:"],
        "submissions" => vec!["submission:"],
        "drift" => vec!["drift:"],
        "feeds" => vec!["feed:"],
        "md-feeds" => vec!["stale:"],
        _ => Vec::new(),
    }
}

/// Convenience for tests and `/status`: the last read of `/capabilities`
/// told us the mode.
pub fn mode_tag(mode: Option<&str>) -> &'static str {
    match mode {
        Some("live") => "[live]",
        Some("paper") => "[paper]",
        _ => "[mode unknown]",
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{json, Value};

    fn poller() -> Poller {
        let cfg = TelegramConfig {
            enabled: true,
            actions_enabled: false,
            bot_token: Some("t".into()),
            operator_user_id: Some(1),
            alert_chat_id: Some(1),
            core_api_url: "http://core".into(),
            agent_runner_url: "http://ar".into(),
            core_api_token: Some("b".into()),
            digest_at_et: None,
            watch_catchup_mins: 10,
            watch_stale_mins: 10,
            poll_secs: 30,
            remind_mins: 60,
            unknown_after: 3,
            readyz_targets: vec![],
            readyz_targets_error: None,
        };
        Poller::new(
            cfg.clone(),
            CoreApi::new(cfg.core_api_url.clone(), "b".into()),
        )
    }

    const S: i64 = 1_000_000_000;

    fn ok(source: &str, v: Value) -> Read {
        Read {
            source: source.to_string(),
            fetch: Fetch::Ok(v),
        }
    }

    fn event(id: i64, created_s: i64, severity: &str) -> Value {
        json!({
            "id": id, "kind": "move", "symbol": "NVDA", "severity": severity,
            "title": "NVDA DOWN 1.6 ATR IN 30 MIN", "detail": "100 to 96.8 <fast>",
            "url": null, "observed_at_ns": created_s * S, "created_at_ns": created_s * S,
            "notify": true,
        })
    }

    #[test]
    fn the_watch_feed_catches_up_the_window_then_sends_each_event_once() {
        let mut p = poller();
        let now = 10_000 * S;
        // The first read: newest first, two inside the 10-minute window.
        let first = json!({"events": [event(9, 9_900, "page"), event(8, 9_500, "warn"), event(5, 1_000, "warn")]});
        assert!(p.watch_step(Fetch::Ok(first), now).is_empty());
        assert_eq!(p.watch_cursor, Some(7));
        // The next read is after 7, oldest first.
        let next = json!({"events": [event(8, 9_500, "warn"), event(9, 9_900, "page")]});
        let sent = p.watch_step(Fetch::Ok(next), now + 30 * S);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[1].severity, Severity::Page);
        assert!(sent[1]
            .text
            .contains("<b>PAGE  NVDA DOWN 1.6 ATR IN 30 MIN</b>"));
        assert!(sent[1].text.contains("100 to 96.8 &lt;fast&gt;"), "escaped");
        assert!(sent[1].text.contains("<code>watch:9</code>"));
        assert_eq!(p.watch_cursor, Some(9));
        // Nothing new: nothing sent, the cursor stays.
        assert!(p
            .watch_step(Fetch::Ok(json!({"events": []})), now + 60 * S)
            .is_empty());
        assert_eq!(p.watch_cursor, Some(9));
    }

    #[test]
    fn a_failed_watch_read_moves_nothing_and_says_so_after_the_streak() {
        let mut p = poller();
        p.watch_cursor = Some(3);
        let mut said = Vec::new();
        for i in 0..3 {
            said.extend(p.watch_step(Fetch::Unreachable("timeout".into()), i * 30 * S));
        }
        assert_eq!(p.watch_cursor, Some(3));
        assert_eq!(said.len(), 1);
        assert!(said[0].text.contains("could not check watch-events"));
        // No window events on a fresh cursor: it starts at the newest.
        let mut q = poller();
        q.watch_step(
            Fetch::Ok(json!({"events": [event(4, 1, "warn")]})),
            10_000 * S,
        );
        assert_eq!(q.watch_cursor, Some(4));
        let mut empty = poller();
        empty.watch_step(Fetch::Ok(json!({"events": []})), 10_000 * S);
        assert_eq!(empty.watch_cursor, Some(0));
    }

    #[test]
    fn a_quiet_index_watch_warns_and_an_absent_one_is_not_a_row() {
        let mut p = poller();
        let now = 10_000 * S;
        assert!(p
            .apply(
                ok("watch-board", json!({"board": null, "heartbeat": null})),
                now
            )
            .is_empty());
        assert!(p
            .apply(
                ok(
                    "watch-board",
                    json!({"heartbeat": {"last_tick_ns": now - 120 * S}})
                ),
                now
            )
            .is_empty());
        let fired = p.apply(
            ok(
                "watch-board",
                json!({"heartbeat": {"last_tick_ns": now - 700 * S}}),
            ),
            now,
        );
        assert_eq!(fired.len(), 1);
        assert!(fired[0].text.contains("INDEX WATCH NOT TICKING"));
        assert!(fired[0].text.contains("last tick 11 min ago"));
    }

    #[test]
    fn the_sweep_page_survives_the_protection_read_that_follows_it() {
        let mut p = poller();
        let failing = json!({"reconcile": {"kind": "protection_failing", "last_protect_failed": 1}, "broker_updates": {"kind": "confirmed"}});
        let fired = p.apply(ok("order-path", failing.clone()), 100 * S);
        assert_eq!(fired.len(), 1, "{fired:?}");
        assert!(fired[0].text.contains("POSITION UNPROTECTED"));
        // The protection source, with no rows, and disarmed (404): neither
        // may clear a key it never owned.
        let none = p.apply(ok("protection", json!({"positions": []})), 100 * S);
        assert!(none.is_empty(), "{none:?}");
        let disarmed = p.apply(
            Read {
                source: "protection".to_string(),
                fetch: Fetch::Status(404, Value::Null),
            },
            100 * S,
        );
        assert!(disarmed.is_empty(), "{disarmed:?}");
        assert!(p
            .firing()
            .iter()
            .any(|e| e.key == "reconcile:protection_sweep"));
        // And the next cycle reminds nothing new: still one firing key.
        let again = p.apply(ok("order-path", failing), 130 * S);
        assert!(again.is_empty(), "{again:?}");
    }

    #[test]
    fn a_check_message_says_the_sources_own_alert_stands() {
        let mut p = poller();
        let alarm = json!({"positions": [{"instrument_id": "AAPL.US", "qty": "10", "status": "unprotected", "uncovered_qty": "10", "reason": "protect_failed", "alarm": true}]});
        assert_eq!(p.apply(ok("protection", alarm.clone()), 100 * S).len(), 1);
        let fail = |p: &mut Poller, t: i64| {
            p.apply(
                Read {
                    source: "protection".to_string(),
                    fetch: Fetch::Status(502, Value::Null),
                },
                t * S,
            )
        };
        assert!(fail(&mut p, 130).is_empty());
        assert!(fail(&mut p, 160).is_empty());
        let said = fail(&mut p, 190);
        assert_eq!(said.len(), 1, "{said:?}");
        assert!(
            said[0].text.contains("firing alert stands"),
            "{}",
            said[0].text
        );
        // Recovered, the alarm still there and inside its reminder interval:
        // one line, true on its own, promising no message that never comes.
        let back = p.apply(ok("protection", alarm), 220 * S);
        assert_eq!(back.len(), 1, "{back:?}");
        assert!(
            back[0].text.contains("can be checked again") && back[0].text.contains("alert stands"),
            "{}",
            back[0].text
        );
        assert!(!back[0].text.contains("next message"));
        assert!(p.unchecked().is_empty());
        // Recovering INTO a new alarm says so, then the page follows.
        let mut q = poller();
        assert!(q
            .apply(ok("protection", json!({"positions": []})), 0)
            .is_empty());
        for t in [30, 60, 90] {
            let _ = fail(&mut q, t);
        }
        let into = q.apply(ok("protection", json!({"positions": [{"instrument_id": "SPY.US", "qty": "3", "status": "unprotected", "uncovered_qty": "3", "reason": "protect_failed", "alarm": true}]})), 120 * S);
        let texts: Vec<&str> = into.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts[0].contains("can be checked again") && texts[0].contains("alert stands"),
            "{texts:?}"
        );
        assert!(texts[1].contains("POSITION UNPROTECTED"), "{texts:?}");
    }

    #[test]
    fn a_row_core_api_could_not_judge_counts_as_unchecked_not_firing() {
        let mut p = poller();
        let unknown = json!({"positions": [{"instrument_id": "SPY.US", "qty": "3", "status": "unknown", "alarm": false, "reason": "the broker's orders for it could not be read"}]});
        let _ = p.apply(ok("protection", unknown), 100 * S);
        assert!(p.firing().is_empty());
        assert!(p.unchecked().iter().any(|e| e.key == "protection:SPY.US"));
        let line = crate::render::startup("b", None, &p.firing(), &p.unchecked());
        assert!(
            !line.contains("Nothing is firing") && line.contains("protection:SPY.US"),
            "{line}"
        );
        let judged = json!({"positions": [{"instrument_id": "SPY.US", "qty": "3", "status": "protected", "alarm": false}]});
        let _ = p.apply(ok("protection", judged), 130 * S);
        assert!(p.unchecked().is_empty());
    }

    #[test]
    fn a_disabled_worker_resolves_what_it_raised() {
        let mut p = poller();
        let failing = json!({"enabled": true, "state": "idle", "last_error_class": "provider_status", "last_error_at_ns": 200, "last_finished_at_ns": 200});
        let fired = p.apply(ok("ideas-worker", failing), 100 * S);
        assert!(
            fired
                .iter()
                .any(|a| a.text.contains("LLM PROVIDER FAILING")),
            "{fired:?}"
        );
        // A core-api blip overwrites the class without a run: unknown, not clear.
        let blip = json!({"enabled": true, "state": "retrying", "last_error_class": "core_api", "last_error_at_ns": 230, "last_finished_at_ns": 200});
        assert!(p.apply(ok("ideas-worker", blip), 130 * S).is_empty());
        assert!(
            p.firing().iter().any(|e| e.key == "worker:ideas:provider"),
            "frozen, not resolved"
        );
        let off = json!({"enabled": false, "state": "disabled"});
        let resolved = p.apply(ok("ideas-worker", off), 160 * S);
        assert!(
            resolved.iter().any(|a| a.text.contains("RESOLVED")),
            "{resolved:?}"
        );
        assert!(p.firing().is_empty());
    }

    #[test]
    fn a_vanished_key_clears_and_a_failed_source_freezes_its_keys() {
        let mut p = poller();
        let body = json!({"positions": [{"instrument_id": "AAPL.US", "qty": "10", "status": "unprotected", "uncovered_qty": "10", "reason": "protect_failed", "alarm": true}]});
        let a = p.apply(
            Read {
                source: "protection".to_string(),
                fetch: Fetch::Ok(body),
            },
            0,
        );
        assert_eq!(a.len(), 1);
        assert!(a[0].text.contains("POSITION UNPROTECTED"), "{}", a[0].text);
        assert!(p.firing().iter().any(|e| e.key == "protection:AAPL.US"));

        // Three failed reads: one "could not check", and the alarm stays.
        for n in 1..=3 {
            let a = p.apply(
                Read {
                    source: "protection".to_string(),
                    fetch: Fetch::Status(502, Value::Null),
                },
                n * 30 * S,
            );
            if n < 3 {
                assert!(a.is_empty(), "silent until the streak");
            } else {
                assert_eq!(a.len(), 1);
                assert!(
                    a[0].text.contains("could not check protection"),
                    "{}",
                    a[0].text
                );
            }
            assert!(
                p.firing().iter().any(|e| e.key == "protection:AAPL.US"),
                "frozen, not resolved"
            );
        }

        // The read recovers with the position gone: recovered, then resolved.
        let a = p.apply(
            Read {
                source: "protection".to_string(),
                fetch: Fetch::Ok(json!({"positions": []})),
            },
            200 * S,
        );
        let texts: Vec<&str> = a.iter().map(|x| x.text.as_str()).collect();
        assert_eq!(texts.len(), 2, "{texts:?}");
        assert!(
            texts[0].contains("protection can be checked again")
                && texts[0].contains("Nothing is firing from it"),
            "the recovery line describes this read, not the last one: {texts:?}"
        );
        assert!(texts[1].contains("RESOLVED"), "{texts:?}");
        assert!(p.firing().is_empty());
    }

    #[test]
    fn a_404_from_a_disarmed_protection_route_is_not_a_failed_read() {
        let mut p = poller();
        for n in 0..5 {
            let a = p.apply(
                Read {
                    source: "protection".to_string(),
                    fetch: Fetch::Status(404, Value::Null),
                },
                n * 30 * S,
            );
            assert!(a.is_empty());
        }
        assert!(p.entries.is_empty());
    }

    #[test]
    fn capabilities_set_the_mode_the_messages_carry() {
        let mut p = poller();
        let a = p.apply(
            Read { source: "capabilities".to_string(), fetch: Fetch::Ok(json!({"mode": "paper", "submit_enabled": true, "risk_degraded": ["gap_stats"]})) },
            0,
        );
        assert_eq!(p.mode.as_deref(), Some("paper"));
        assert!(p.armed);
        assert_eq!(a.len(), 1);
        assert!(
            a[0].text.contains("[paper]") && a[0].text.contains("PAGE"),
            "{}",
            a[0].text
        );
    }

    fn review(id: i64, at_s: i64) -> Value {
        json!({
            "id": id, "event_id": 40 + id, "symbol": "NVDA",
            "event_title": "NVDA GAP DOWN 4.2% AFTER HOURS", "created_at_ns": at_s * S,
            "output": {"take": "8% of the index <alone>; AMD flat.",
                       "confirms": ["Still down at the open"], "undoes": []},
            "cost_usd": "0.07", "model": "claude-opus-5-5",
        })
    }

    #[test]
    fn reviews_follow_the_page_once_silently() {
        let mut p = poller();
        let now = 10_000 * S;
        let first = json!({"reviews": [review(1, 1_000), review(2, 9_950)]});
        assert!(p.review_step(Fetch::Ok(first), now).is_empty());
        assert_eq!(
            p.review_cursor,
            Some(1),
            "the one inside the window is next"
        );
        let next = json!({"reviews": [review(2, 9_950)]});
        let sent = p.review_step(Fetch::Ok(next), now + 30 * S);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0].severity, Severity::Info, "silent: the page rang");
        assert!(
            sent[0].text.contains("NVDA GAP DOWN 4.2% AFTER HOURS"),
            "{}",
            sent[0].text
        );
        assert!(sent[0].text.contains("&lt;alone&gt;"), "escaped");
        assert!(sent[0]
            .text
            .contains("Would confirm: Still down at the open"));
        assert!(sent[0].text.contains("not a recommendation"));
        assert_eq!(p.review_cursor, Some(2));
        p.review_step(Fetch::Unreachable("timeout".into()), now + 60 * S);
        assert_eq!(p.review_cursor, Some(2));
    }

    fn rec(id: i64, issued_s: i64, action: &str, source: &str) -> Value {
        json!({
            "id": id, "source": source, "action": action, "horizon": "1-5d",
            "why": "Risk EXTREME <ATR 8%>. Breadth thin.", "evidence_for": [],
            "evidence_against": [], "invalidation": ["composite closes above SMA20"],
            "issued_at_ns": issued_s * S, "expires_at_ns": null, "soxl_price": "40.5",
            "model": null, "grades": [],
        })
    }

    #[test]
    fn recommendations_are_sent_once_oldest_first_and_never_name_a_price() {
        let mut p = poller();
        let now = 10_000 * S;
        let first = json!({"recommendations": [rec(4, 9_900, "stay_flat", "sweep"), rec(2, 1_000, "wait", "rules")]});
        assert!(p.rec_step(Fetch::Ok(first), now).is_empty());
        assert_eq!(
            p.rec_cursor,
            Some(3),
            "the one inside the window is sent next"
        );
        let next = json!({"recommendations": [rec(4, 9_900, "stay_flat", "sweep"), rec(5, 9_990, "consider_entry", "rules")]});
        let sent = p.rec_step(Fetch::Ok(next), now + 30 * S);
        assert_eq!(sent.len(), 2);
        assert_eq!(sent[0].severity, Severity::Warn, "audible");
        assert!(
            sent[0].text.contains("<b>STAY FLAT</b>"),
            "{}",
            sent[0].text
        );
        assert!(sent[0].text.contains("UNVALIDATED"));
        assert!(sent[0].text.contains("&lt;ATR 8%&gt;"), "escaped");
        assert!(sent[0].text.contains("<code>rec:4</code>"));
        assert!(!sent[0].text.contains("40.5"), "no SOXL price");
        assert!(sent[1].text.contains("CONSIDER ENTRY (long only)"));
        assert_eq!(p.rec_cursor, Some(5));
        assert!(p
            .rec_step(Fetch::Ok(json!({"recommendations": []})), now + 60 * S)
            .is_empty());
        assert_eq!(p.rec_cursor, Some(5));
        // A failed read moves nothing.
        p.rec_step(Fetch::Unreachable("timeout".into()), now + 90 * S);
        assert_eq!(p.rec_cursor, Some(5));
    }
}
