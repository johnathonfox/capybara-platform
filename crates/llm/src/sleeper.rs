//! Injected sleep for the router's adaptive retry — `TokioSleeper` really
//! waits in prod, `NoopSleeper` returns instantly in tests, so retry tests
//! never actually sleep (CLAUDE.md determinism: tests are fast and
//! reproducible). Same anti-`dyn` posture as `Provider` — see
//! `provider.rs`'s doc comment.
use std::time::Duration;

#[allow(async_fn_in_trait)]
pub trait Sleeper {
    async fn sleep(&self, dur: Duration);
}

pub struct NoopSleeper;

impl Sleeper for NoopSleeper {
    async fn sleep(&self, _dur: Duration) {}
}

pub struct TokioSleeper;

impl Sleeper for TokioSleeper {
    async fn sleep(&self, dur: Duration) {
        tokio::time::sleep(dur).await;
    }
}
