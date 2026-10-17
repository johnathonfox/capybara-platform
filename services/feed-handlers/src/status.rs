//! `GET /feeds` (gap #56): what this process armed at boot, and whether each
//! armed task is still alive.
//!
//! Boot records one row per decision, synchronously, before the server binds;
//! every spawned feed future owns an [`ExitGuard`] that marks its row stopped
//! however the task ends: returned, failed or panicked. Configuration facts
//! only: a row never carries a URL, host or credential value. "Armed" means
//! configured and alive, not that the vendor accepted the socket.

use std::sync::{Arc, Mutex};

use axum::{extract::State, routing::get, Json, Router};
use contracts::feeds::{exit, FeedStatus, FeedsReport};

pub struct Board {
    started_at_ns: i64,
    feeds: Mutex<Vec<FeedStatus>>,
}

impl Board {
    pub fn new(started_at_ns: i64) -> Arc<Self> {
        Arc::new(Self {
            started_at_ns,
            feeds: Mutex::new(Vec::new()),
        })
    }

    /// Record a boot decision; returns its row for an [`ExitGuard`].
    pub fn record(&self, status: FeedStatus) -> usize {
        let mut feeds = self.feeds.lock().unwrap_or_else(|p| p.into_inner());
        feeds.push(status);
        feeds.len() - 1
    }

    /// What the equities stream's socket now carries besides the registry's
    /// symbols (DECISIONS 23): the followed equities, as `SYM.US` ids.
    pub fn set_followed(&self, row: usize, followed_ids: Vec<String>) {
        let mut feeds = self.feeds.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(f) = feeds.get_mut(row) {
            f.followed_ids = followed_ids;
        }
    }

    fn stopped(&self, row: usize, how: &str) {
        let mut feeds = self.feeds.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(f) = feeds.get_mut(row) {
            f.running = false;
            f.exit = Some(how.to_string());
        }
    }

    pub fn snapshot(&self, now_ns: i64) -> FeedsReport {
        FeedsReport {
            generated_at_ns: now_ns,
            started_at_ns: self.started_at_ns,
            feeds: self.feeds.lock().unwrap_or_else(|p| p.into_inner()).clone(),
        }
    }
}

/// Moved into a spawned feed future. On drop it marks the row stopped:
/// `panicked` while unwinding, `failed` when the task reported an error,
/// else `returned`.
pub struct ExitGuard {
    board: Arc<Board>,
    row: usize,
    failed: bool,
}

impl ExitGuard {
    pub fn new(board: Arc<Board>, row: usize) -> Self {
        Self {
            board,
            row,
            failed: false,
        }
    }

    /// The task is ending with an error.
    pub fn failed(&mut self) {
        self.failed = true;
    }
}

impl Drop for ExitGuard {
    fn drop(&mut self) {
        let how = if std::thread::panicking() {
            exit::PANICKED
        } else if self.failed {
            exit::FAILED
        } else {
            exit::RETURNED
        };
        self.board.stopped(self.row, how);
    }
}

pub fn router(board: Arc<Board>) -> Router {
    Router::new().route("/feeds", get(feeds)).with_state(board)
}

async fn feeds(State(board): State<Arc<Board>>) -> Json<FeedsReport> {
    Json(board.snapshot(common::time::now_unix_ns()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use contracts::feeds::{kind, name};

    fn armed(board: &Arc<Board>) -> usize {
        board.record(FeedStatus::armed(
            name::COINBASE,
            kind::CRYPTO_QUOTES,
            vec!["BTC-USD.X".into()],
        ))
    }

    #[tokio::test]
    async fn the_guard_marks_how_a_task_ended() {
        let board = Board::new(1);
        for (outcome, expected) in [(0, exit::RETURNED), (1, exit::FAILED), (2, exit::PANICKED)] {
            let row = armed(&board);
            let guard = ExitGuard::new(board.clone(), row);
            let handle = tokio::spawn(async move {
                let mut guard = guard;
                match outcome {
                    1 => guard.failed(),
                    2 => panic!("feed task panicked"),
                    _ => {}
                }
            });
            let _ = handle.await;
            let f = &board.snapshot(2).feeds[row];
            assert!(!f.running, "{f:?}");
            assert_eq!(f.exit.as_deref(), Some(expected));
        }
    }

    #[tokio::test]
    async fn a_live_guard_leaves_the_row_running() {
        let board = Board::new(1);
        let row = armed(&board);
        let _guard = ExitGuard::new(board.clone(), row);
        assert!(board.snapshot(2).feeds[row].running);
    }

    #[tokio::test]
    async fn the_route_serves_the_board() {
        use axum::body::Body;
        use axum::http::{Request, StatusCode};
        use tower::ServiceExt;
        let board = Board::new(7);
        armed(&board);
        let resp = router(board)
            .oneshot(Request::get("/feeds").body(Body::empty()).unwrap())
            .await
            .unwrap();
        assert_eq!(resp.status(), StatusCode::OK);
        let bytes = axum::body::to_bytes(resp.into_body(), usize::MAX)
            .await
            .unwrap();
        let r: FeedsReport = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(r.started_at_ns, 7);
        assert_eq!(r.feeds[0].name, "coinbase");
    }
}
