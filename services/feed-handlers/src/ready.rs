//! When a rolling deploy may stop the old pod (BACKLOG `F-36`).
//!
//! feed-handlers rolls with a surge pod: Kubernetes starts the new pod and
//! stops the old one as soon as the new one reads ready. `/readyz` used to
//! read ready as soon as the process served, before the new pod's Alpaca
//! socket was subscribed, so every deploy lost the prints of the moment
//! between the old pod's last read and the new pod's first. On 2026-10-15
//! each of the day's nine deploys left a minute short against Alpaca's REST
//! bars (3 and 5 SOXS prints in the two measured). Neither pod could backfill
//! them: the old one was gone, and the new one had no gap tracker yet.
//!
//! Now `main` boots deferred: the routes, and with them `/readyz`, wait until
//! each armed Alpaca market-data stream has read its first frame after
//! subscribing. Alpaca answers a subscribe with its `subscription` list before
//! any print, and answers it out of hours too, so that frame means the socket
//! is live. The SDK's `subscribe` only sends the request, so the log line
//! after it is not proof.
//!
//! The wait is bounded (`FEED_READY_MAX_WAIT_SECS`): a vendor outage, or the
//! account's connection limit refusing the surge pod's socket, must not hold
//! a deploy forever. A stream task that ends before subscribing stops being
//! waited for at once.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tokio::sync::watch;

/// Held by one stream: marks it subscribed, once.
#[derive(Debug)]
pub struct Subscribed {
    done: AtomicBool,
    tx: watch::Sender<bool>,
}

impl Subscribed {
    /// The stream read a frame after subscribing. Called for every frame, so
    /// all but the first cost one relaxed load.
    pub fn mark(&self) {
        if self.done.load(Ordering::Relaxed) || self.done.swap(true, Ordering::Relaxed) {
            return;
        }
        self.tx.send_replace(true);
    }
}

/// What the boot waits on for one stream.
#[derive(Debug)]
pub struct Pending {
    name: &'static str,
    rx: watch::Receiver<bool>,
}

/// One stream's pair: [`Subscribed`] goes into the stream's task, [`Pending`]
/// to the boot. Dropping the `Subscribed` (the task ended) releases the wait.
pub fn pair(name: &'static str) -> (Subscribed, Pending) {
    let (tx, rx) = watch::channel(false);
    (
        Subscribed {
            done: AtomicBool::new(false),
            tx,
        },
        Pending { name, rx },
    )
}

/// How the wait for the streams ended.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct Outcome {
    pub subscribed: Vec<&'static str>,
    /// Ended before subscribing: nothing more to wait for.
    pub ended: Vec<&'static str>,
    /// Still not subscribed when `max_wait` ran out.
    pub late: Vec<&'static str>,
}

/// Wait until each stream has subscribed or ended, or `max_wait` has passed.
pub async fn wait_all(pending: Vec<Pending>, max_wait: Duration) -> Outcome {
    let deadline = tokio::time::Instant::now() + max_wait;
    let mut outcome = Outcome::default();
    for mut p in pending {
        match tokio::time::timeout_at(deadline, p.rx.wait_for(|subscribed| *subscribed)).await {
            Ok(Ok(_)) => outcome.subscribed.push(p.name),
            Ok(Err(_)) => outcome.ended.push(p.name),
            Err(_) => outcome.late.push(p.name),
        }
    }
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;

    const WAIT: Duration = Duration::from_secs(60);

    #[tokio::test(start_paused = true)]
    async fn nothing_armed_is_ready_at_once() {
        let started = tokio::time::Instant::now();
        assert_eq!(wait_all(Vec::new(), WAIT).await, Outcome::default());
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_is_waited_for_until_it_marks() {
        let (sub, pending) = pair("alpaca_equities");
        let wait = tokio::spawn(wait_all(vec![pending], WAIT));
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(!wait.is_finished(), "not ready before the first frame");
        sub.mark();
        sub.mark();
        let outcome = wait.await.unwrap();
        assert_eq!(outcome.subscribed, ["alpaca_equities"]);
        assert!(outcome.late.is_empty() && outcome.ended.is_empty());
        // Still held: marking again changes nothing.
        sub.mark();
    }

    #[tokio::test(start_paused = true)]
    async fn the_wait_is_bounded() {
        let (_sub, pending) = pair("alpaca_equities");
        let started = tokio::time::Instant::now();
        let outcome = wait_all(vec![pending], WAIT).await;
        assert_eq!(outcome.late, ["alpaca_equities"]);
        assert_eq!(started.elapsed(), WAIT);
    }

    #[tokio::test(start_paused = true)]
    async fn a_stream_that_ended_is_not_waited_for() {
        let (sub, pending) = pair("alpaca_crypto_trades");
        drop(sub);
        let started = tokio::time::Instant::now();
        let outcome = wait_all(vec![pending], WAIT).await;
        assert_eq!(outcome.ended, ["alpaca_crypto_trades"]);
        assert_eq!(started.elapsed(), Duration::ZERO);
    }

    #[tokio::test(start_paused = true)]
    async fn one_deadline_covers_every_stream() {
        let (a, pa) = pair("alpaca_equities");
        let (_b, pb) = pair("alpaca_crypto_trades");
        a.mark();
        let started = tokio::time::Instant::now();
        let outcome = wait_all(vec![pa, pb], WAIT).await;
        assert_eq!(outcome.subscribed, ["alpaca_equities"]);
        assert_eq!(outcome.late, ["alpaca_crypto_trades"]);
        assert_eq!(started.elapsed(), WAIT, "not one max_wait per stream");
    }
}
