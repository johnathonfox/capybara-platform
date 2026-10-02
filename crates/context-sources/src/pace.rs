//! Client-side pacing shared by every adapter (CLAUDE.md legacy lessons: pace
//! outbound vendor calls; an SDK 429-retry hang is worse than waiting).

use std::time::Duration;

use common::rate::RateGate;
use tokio::sync::Mutex;

/// A `RateGate` behind a lock so `&self` adapter methods can share it.
pub(crate) struct Pacer(Mutex<RateGate>);

impl Pacer {
    pub(crate) fn new(min_interval: Duration) -> Self {
        Self(Mutex::new(RateGate::new(min_interval)))
    }

    /// Wait for the next slot. Held only for the wait, not for the call.
    pub(crate) async fn slot(&self) {
        self.0.lock().await.wait().await;
    }
}
