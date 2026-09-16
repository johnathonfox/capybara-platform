//! Detecting a market-data socket that has died without closing (#108).
//!
//! A middlebox that silently drops an idle connection, or a peer that
//! black-holes, leaves a websocket read pending forever: no error, no close, no
//! reconnect, and health stays green. A plain idle-read timeout would catch it
//! but would also tear down a HEALTHY feed every time the market goes quiet —
//! equities overnight send nothing for hours.
//!
//! So silence is answered with a probe rather than a reconnect. After `idle` with
//! no frame, the session sends something the peer must answer — a websocket
//! Ping to a crypto venue, a repeat of the (idempotent) subscribe to Alpaca, which
//! replies with its `subscription` list — and then requires ANY frame within
//! `answer`. A quiet, live peer answers and the session carries on; a dead one
//! does not, and the session ends so the caller reconnects.

use std::time::Duration;

use anyhow::Context;

const M_PROBES: &str = "feed_liveness_probes_total";
const M_DEAD: &str = "feed_liveness_dead_total";

/// How long a feed may be silent before it is probed, and how long a probe may
/// go unanswered before the socket is declared dead.
#[derive(Clone, Copy, Debug)]
pub struct Liveness {
    pub idle: Duration,
    pub answer: Duration,
}

impl Liveness {
    /// `FEED_IDLE_PROBE_SECS` (default 30) and `FEED_PROBE_ANSWER_SECS`
    /// (default 10).
    pub fn from_env() -> Self {
        Self {
            idle: Duration::from_secs(common::config::env_parse("FEED_IDLE_PROBE_SECS", 30)),
            answer: Duration::from_secs(common::config::env_parse("FEED_PROBE_ANSWER_SECS", 10)),
        }
    }
}

/// A socket this module can read from and probe.
pub trait Probed {
    type Frame;
    /// The next frame; `Ok(None)` when the peer closed. Must be cancel-safe:
    /// it is raced against a timer and dropped when the timer wins.
    fn next_frame(
        &mut self,
    ) -> impl std::future::Future<Output = anyhow::Result<Option<Self::Frame>>> + Send;
    /// Send something the peer is obliged to answer with a frame.
    fn probe(&mut self) -> impl std::future::Future<Output = anyhow::Result<()>> + Send;
}

/// The next frame from `socket`, probing it after `liveness.idle` of silence.
/// Errors when a probe goes unanswered for `liveness.answer`, so the caller's
/// session ends and it reconnects.
pub async fn next_frame<P: Probed>(
    socket: &mut P,
    liveness: Liveness,
    feed: &'static str,
) -> anyhow::Result<Option<P::Frame>> {
    if let Ok(frame) = tokio::time::timeout(liveness.idle, socket.next_frame()).await {
        return frame;
    }
    metrics::counter!(M_PROBES, "feed" => feed).increment(1);
    tokio::time::timeout(liveness.answer, socket.probe())
        .await
        .context("liveness probe could not be sent in time")??;
    match tokio::time::timeout(liveness.answer, socket.next_frame()).await {
        Ok(frame) => frame,
        Err(_) => {
            metrics::counter!(M_DEAD, "feed" => feed).increment(1);
            anyhow::bail!(
                "no frame for {:?}, and none within {:?} of a liveness probe: socket presumed dead",
                liveness.idle,
                liveness.answer
            )
        }
    }
}

pub fn describe_metrics() {
    metrics::describe_counter!(
        M_PROBES,
        "liveness probes sent to a market-data socket after a silent interval"
    );
    metrics::describe_counter!(
        M_DEAD,
        "market-data sockets declared dead after an unanswered liveness probe"
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    /// A scripted peer. `frames` are delivered on reads; `on_probe` is queued
    /// behind them when probed (`None` = the probe is ignored). An empty queue
    /// blocks forever, like a socket with nothing to say.
    struct Peer {
        frames: VecDeque<u32>,
        on_probe: Option<u32>,
        probes: u32,
    }

    impl Probed for Peer {
        type Frame = u32;
        async fn next_frame(&mut self) -> anyhow::Result<Option<u32>> {
            match self.frames.pop_front() {
                Some(f) => Ok(Some(f)),
                None => std::future::pending().await,
            }
        }
        async fn probe(&mut self) -> anyhow::Result<()> {
            self.probes += 1;
            self.frames.extend(self.on_probe);
            Ok(())
        }
    }

    const L: Liveness = Liveness {
        idle: Duration::from_secs(30),
        answer: Duration::from_secs(10),
    };

    #[tokio::test(start_paused = true)]
    async fn a_chatty_peer_is_never_probed() {
        let mut peer = Peer {
            frames: [1].into(),
            on_probe: None,
            probes: 0,
        };
        assert_eq!(next_frame(&mut peer, L, "t").await.unwrap(), Some(1));
        assert_eq!(peer.probes, 0);
    }

    /// Quiet but alive — equities overnight. No reconnect.
    #[tokio::test(start_paused = true)]
    async fn a_quiet_peer_that_answers_the_probe_stays_connected() {
        let mut peer = Peer {
            frames: VecDeque::new(),
            on_probe: Some(7),
            probes: 0,
        };
        assert_eq!(next_frame(&mut peer, L, "t").await.unwrap(), Some(7));
        assert_eq!(peer.probes, 1);
    }

    /// Black-holed. Before #108 this read waited forever.
    #[tokio::test(start_paused = true)]
    async fn a_peer_that_ignores_the_probe_is_declared_dead() {
        let mut peer = Peer {
            frames: VecDeque::new(),
            on_probe: None,
            probes: 0,
        };
        let started = tokio::time::Instant::now();
        let err = next_frame(&mut peer, L, "t").await.unwrap_err();
        assert!(err.to_string().contains("presumed dead"), "{err}");
        assert_eq!(peer.probes, 1);
        assert_eq!(started.elapsed(), L.idle + L.answer);
    }
}
