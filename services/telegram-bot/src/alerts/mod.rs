//! The alert poller: every `poll_secs` it reads the sources, evaluates them,
//! steps the state machine per key, and hands the effects to the sender. In
//! memory on purpose: core-api holds the durable record of everything the
//! bot reports on, and a restart re-announces what is firing, in one
//! message, which is the right failure mode for an alerting component.

pub mod state;
pub mod watch;

use std::collections::BTreeMap;
use std::time::Duration;

use crate::config::TelegramConfig;
use crate::core::{CoreApi, Fetch};
use state::{Entry, Observation, Policy, Severity, Verdict};

/// A source is one read; its failure freezes its keys and steps `check:<name>`.
#[derive(Debug)]
struct Read {
    source: &'static str,
    fetch: Fetch,
}

pub struct Poller {
    pub cfg: TelegramConfig,
    pub core: CoreApi,
    pub entries: BTreeMap<String, Entry>,
    /// `paper` or `live`, from the last good `/capabilities` read.
    pub mode: Option<String>,
    pub armed: bool,
}

/// One rendered announcement, ready to send.
#[derive(Debug, Clone, PartialEq)]
pub struct Announcement {
    pub severity: Severity,
    pub text: String,
}

impl Poller {
    pub fn new(cfg: TelegramConfig, core: CoreApi) -> Self {
        Self {
            cfg,
            core,
            entries: BTreeMap::new(),
            mode: None,
            armed: false,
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
        metrics::gauge!("telegram_alerts_firing")
            .set(self.entries.values().filter(|e| e.is_firing()).count() as f64);
        announcements
    }

    async fn read_all(&self) -> Vec<Read> {
        let c = &self.core;
        let mut reads = Vec::new();
        let ideas_worker = format!("{}/ideas/worker", self.cfg.agent_runner_url);
        let briefs_worker = format!("{}/briefs/worker", self.cfg.agent_runner_url);
        let (caps, op, feeds, prot, subs, drift, ib, bb, iw, bw) = tokio::join!(
            c.get("/capabilities"),
            c.get("/system/order-path"),
            c.get("/feeds"),
            c.get("/positions/protection"),
            c.get("/orders/submissions?status=pending&limit=50"),
            c.get("/strategies/drift"),
            c.get("/ideas/budget"),
            c.get("/briefs/budget"),
            c.get_plain(&ideas_worker),
            c.get_plain(&briefs_worker),
        );
        for (source, fetch) in [
            ("capabilities", caps),
            ("order-path", op),
            ("feeds", feeds),
            ("protection", prot),
            ("submissions", subs),
            ("drift", drift),
            ("ideas-budget", ib),
            ("briefs-budget", bb),
            ("ideas-worker", iw),
            ("briefs-worker", bw),
        ] {
            reads.push(Read { source, fetch });
        }
        for (name, url) in &self.cfg.readyz_targets {
            let fetch = c.get_plain(&format!("{url}/readyz")).await;
            reads.push(Read {
                source: Box::leak(format!("readyz:{name}").into_boxed_str()),
                fetch,
            });
        }
        reads
    }

    fn apply(&mut self, read: Read, now_ns: i64) -> Vec<Announcement> {
        let source = read.source;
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
            (Fetch::Ok(v), "order-path") => watch::order_path(v, self.armed),
            (Fetch::Ok(v), "feeds") => watch::feeds(v),
            (Fetch::Ok(v), "protection") => watch::protection(v),
            (Fetch::Ok(v), "submissions") => watch::submissions(v),
            (Fetch::Ok(v), "drift") => watch::drift(v),
            (Fetch::Ok(v), "ideas-budget") => vec![watch::budget("ideas", v)],
            (Fetch::Ok(v), "briefs-budget") => vec![watch::budget("briefs", v)],
            (Fetch::Ok(v), "ideas-worker") => watch::worker("ideas", v),
            (Fetch::Ok(v), "briefs-worker") => watch::worker("briefs", v),
            (fetch, s) if s.starts_with("readyz:") => {
                vec![watch::readyz(&s["readyz:".len()..], fetch)]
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
        let mut out = self.step_one(
            Observation {
                key: format!("check:{source}"),
                title: "COULD NOT CHECK".into(),
                severity: Severity::Warn,
                verdict: Verdict::Clear,
            },
            now_ns,
        );
        // Keys this source owned last time but did not report now have
        // cleared (a position closed, a submission resolved): step them clear.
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
        out
    }

    fn step_one(&mut self, obs: Observation, now_ns: i64) -> Vec<Announcement> {
        let policy = self.policy(&obs.key);
        let prev = self.entries.remove(&obs.key);
        let (entry, effects) = state::step(prev, obs, now_ns, &policy);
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

    pub fn poll_interval(&self) -> Duration {
        Duration::from_secs(self.cfg.poll_secs)
    }
}

/// The key prefixes a source owns, so a key it stops reporting is cleared.
fn owned_prefixes(source: &str) -> Vec<&'static str> {
    match source {
        "protection" => vec!["protection:"],
        "submissions" => vec!["submission:"],
        "drift" => vec!["drift:"],
        "feeds" => vec!["feed:"],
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
            allowed_user_ids: vec![1],
            alert_chat_id: Some(1),
            core_api_url: "http://core".into(),
            agent_runner_url: "http://ar".into(),
            bot_service_token: Some("b".into()),
            poll_secs: 30,
            remind_mins: 60,
            unknown_after: 3,
            readyz_targets: vec![],
        };
        Poller::new(
            cfg.clone(),
            CoreApi::new(cfg.core_api_url.clone(), "b".into()),
        )
    }

    const S: i64 = 1_000_000_000;

    #[test]
    fn a_vanished_key_clears_and_a_failed_source_freezes_its_keys() {
        let mut p = poller();
        let body = json!({"positions": [{"instrument_id": "AAPL.US", "qty": "10", "status": "unprotected", "uncovered_qty": "10", "reason": "protect_failed", "alarm": true}]});
        let a = p.apply(
            Read {
                source: "protection",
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
                    source: "protection",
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
                source: "protection",
                fetch: Fetch::Ok(json!({"positions": []})),
            },
            200 * S,
        );
        let texts: Vec<&str> = a.iter().map(|x| x.text.as_str()).collect();
        assert!(
            texts
                .iter()
                .any(|t| t.contains("protection can be checked again")),
            "{texts:?}"
        );
        assert!(texts.iter().any(|t| t.contains("RESOLVED")), "{texts:?}");
        assert!(p.firing().is_empty());
    }

    #[test]
    fn a_404_from_a_disarmed_protection_route_is_not_a_failed_read() {
        let mut p = poller();
        for n in 0..5 {
            let a = p.apply(
                Read {
                    source: "protection",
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
            Read { source: "capabilities", fetch: Fetch::Ok(json!({"mode": "paper", "submit_enabled": true, "risk_degraded": ["gap_stats"]})) },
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
}
