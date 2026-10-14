//! The gateway connection's **lifecycle**, with no browser in it.
//!
//! # Why this module exists (T-BL4, W-BL1)
//!
//! `socket.rs` is `#[cfg(feature = "web")]` and speaks `gloo_net`, so nothing
//! in it can be compiled — let alone tested — on the host. That is why its own
//! header said "not unit-tested (I/O shell)", and why deleting `web/` in SP5
//! left this repository with **no test of the connection lifecycle in any
//! language**: React's `GatewayClient.test.ts` was the only one.
//!
//! Everything that can be wrong about a connection *without* a real socket
//! lives here — subscribe-on-open, ping cadence, and above all **how the loop
//! terminates** — expressed over plain `Stream`/`Sink` bounds and this
//! module's own [`Incoming`] type rather than `gloo_net::Message`. `socket.rs`
//! is reduced to adapting gloo to these bounds.
//!
//! # W-BL1: termination is explicit now
//!
//! The loop used to merge frames with a ping ticker via `stream::select`,
//! which completes only when **both** inputs do — and an `IntervalStream`
//! never completes. So the read stream ending was no longer an exit at all,
//! while the comment beside it claimed it was. The only remaining exit was a
//! frame `Err`, which held solely because gloo-net 0.6 happens to emit
//! `CloseEvent` before `ConnectionClose`. If that internal ordering ever
//! changed, the socket would ping a dead connection forever, reporting
//! `Status::Open`, and never reconnect.
//!
//! The read side now carries an explicit end-of-stream sentinel
//! ([`Incoming::Closed`], appended by [`with_close_sentinel`]), so exhaustion
//! is an event the loop matches on. Termination no longer depends on any
//! dependency's event order.

use futures_util::{stream, Sink, SinkExt, Stream, StreamExt};

use super::protocol::{fold, ping_json, subscribe_json, MarketState, Status};

/// One thing arriving from the socket. Deliberately **not**
/// `gloo_net::Message`: that type only exists under the `web` feature, and the
/// point of this module is to be host-testable.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Incoming {
    /// A text frame.
    Text(String),
    /// A frame this client does not handle (binary). Dropped, never fatal.
    Other,
    /// A transport error. Fatal for this connection.
    Error,
    /// The read stream ended. Fatal, and **explicit** — see the module doc.
    /// Appended by [`with_close_sentinel`]; a caller must not emit it.
    Closed,
}

/// Why the connection loop stopped. Every variant is a reconnect trigger; they
/// are distinguished so a test (and a log line) can tell them apart.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Exit {
    /// The subscribe frame could not be sent; the connection never opened.
    SubscribeFailed,
    /// The read stream ended (W-BL1's explicit exit).
    ReadClosed,
    /// A transport error arrived on the read stream.
    FrameError,
    /// A keepalive ping could not be written.
    PingFailed,
}

/// What one connection did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the connection ever reached `Open`. The reconnect loop resets
    /// its backoff counter only on `true`, so a run of pre-open failures still
    /// backs off.
    pub reached_open: bool,
    pub exit: Exit,
}

/// Append the end-of-stream sentinel that makes exhaustion observable.
///
/// Merging with a never-ending ticker means the loop cannot see a `None` from
/// the read side, so the terminator has to arrive **as an item**.
pub fn with_close_sentinel<R>(read: R) -> impl Stream<Item = Incoming>
where
    R: Stream<Item = Incoming>,
{
    read.chain(stream::once(async { Incoming::Closed }))
}

/// Drive one connection to completion.
///
/// `write` sends text frames; `read` yields [`Incoming`]; `ticks` fires once
/// per keepalive interval. State changes are reported through the two
/// callbacks rather than written to Dioxus signals, so this is callable from a
/// plain `#[test]` — the signal plumbing stays in `socket.rs`.
///
/// Ordering is load-bearing and asserted by
/// `subscribe_is_sent_before_open_is_reported`: the subscribe frame goes out
/// **before** `Status::Open` is published, so nothing can observe an open
/// connection that has not yet subscribed.
pub async fn drive<W, R, T>(
    instruments: &[String],
    write: &mut W,
    read: R,
    ticks: T,
    initial: MarketState,
    on_status: &mut impl FnMut(Status),
    on_market: &mut impl FnMut(MarketState),
) -> Outcome
where
    W: Sink<String> + Unpin,
    R: Stream<Item = Incoming>,
    T: Stream<Item = ()>,
{
    if write.send(subscribe_json(instruments)).await.is_err() {
        return Outcome {
            reached_open: false,
            exit: Exit::SubscribeFailed,
        };
    }
    // `Status::Open` waits for the server's first text frame (the gateway
    // answers every subscribe with a snapshot). A successful send proves
    // nothing in the browser: a refused upgrade (401, no session) leaves the
    // socket CLOSED, and `send` on a CLOSED socket does not throw. Reporting
    // Open there showed "Feed connected" on a dead socket and reset the
    // caller's backoff, so the signed-out recheck (gap #52) could never run.
    let mut opened = false;

    enum Event {
        In(Incoming),
        Ping,
    }
    let frames = with_close_sentinel(read).map(Event::In);
    let pings = ticks.map(|_| Event::Ping);
    let events = stream::select(frames, pings);
    futures_util::pin_mut!(events);

    let mut market = initial;
    let exit = loop {
        let Some(event) = events.next().await else {
            // Both inputs completed. Unreachable with a real ticker, but a
            // `loop`+`break` must be total, and treating it as a clean close
            // is the safe reading.
            break Exit::ReadClosed;
        };
        match event {
            Event::In(Incoming::Text(text)) => {
                if !opened {
                    opened = true;
                    on_status(Status::Open);
                }
                if let Ok(parsed) = serde_json::from_str(&text) {
                    market = fold(market, parsed);
                    on_market(market.clone());
                }
                // Malformed frame: dropped silently, never panics.
            }
            Event::In(Incoming::Other) => {}
            Event::In(Incoming::Error) => break Exit::FrameError,
            Event::In(Incoming::Closed) => break Exit::ReadClosed,
            Event::Ping => {
                // A ping write failing is the one signal available that the
                // socket is gone when the read side has not said so. Note it
                // is NOT a reliable one -- `WebSocket.send()` on a CLOSED
                // socket does not throw -- which is exactly why the sentinel
                // above, not this arm, is the real terminator.
                if write.send(ping_json()).await.is_err() {
                    break Exit::PingFailed;
                }
            }
        }
    };

    Outcome {
        reached_open: opened,
        exit,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::pin::Pin;
    use std::rc::Rc;
    use std::task::{Context, Poll};

    /// A `Sink<String>` that records what was written, and can be told to fail
    /// from the Nth send onward.
    #[derive(Clone, Default)]
    struct RecordingSink {
        sent: Rc<RefCell<Vec<String>>>,
        fail_from: Option<usize>,
    }

    impl RecordingSink {
        fn failing_from(n: usize) -> Self {
            Self {
                sent: Rc::default(),
                fail_from: Some(n),
            }
        }
        fn sent(&self) -> Vec<String> {
            self.sent.borrow().clone()
        }
    }

    impl Sink<String> for RecordingSink {
        type Error = ();
        fn poll_ready(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
        fn start_send(self: Pin<&mut Self>, item: String) -> Result<(), ()> {
            if let Some(n) = self.fail_from {
                if self.sent.borrow().len() >= n {
                    return Err(());
                }
            }
            self.sent.borrow_mut().push(item);
            Ok(())
        }
        fn poll_flush(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
        fn poll_close(self: Pin<&mut Self>, _: &mut Context<'_>) -> Poll<Result<(), ()>> {
            Poll::Ready(Ok(()))
        }
    }

    /// A tiny park/unpark `block_on`.
    ///
    /// Hand-rolled rather than pulled from a crate on purpose: `futures-util`
    /// ships no executor (that lives in `futures`), and tokio is a
    /// `server`-feature dependency this deliberately-ungated module must not
    /// require. Parking rather than spinning means a `Pending` poll costs
    /// nothing, so a regression that failed to terminate would hang visibly
    /// instead of burning a core.
    fn block_on<F: std::future::Future>(f: F) -> F::Output {
        use std::sync::Arc;
        use std::task::{Wake, Waker};

        struct Unparker(std::thread::Thread);
        impl Wake for Unparker {
            fn wake(self: Arc<Self>) {
                self.0.unpark();
            }
            fn wake_by_ref(self: &Arc<Self>) {
                self.0.unpark();
            }
        }

        let waker = Waker::from(Arc::new(Unparker(std::thread::current())));
        let mut cx = Context::from_waker(&waker);
        let mut f = Box::pin(f);
        loop {
            match f.as_mut().poll(&mut cx) {
                Poll::Ready(v) => return v,
                Poll::Pending => std::thread::park(),
            }
        }
    }

    fn instruments() -> Vec<String> {
        vec!["BTC-USD.X".to_string()]
    }

    /// Run `drive`, collecting statuses and counting market updates.
    fn run(
        read: Vec<Incoming>,
        sink: &mut RecordingSink,
        ticks: usize,
    ) -> (Outcome, Vec<Status>, usize) {
        let mut statuses = Vec::new();
        let mut markets = 0usize;
        let outcome = block_on(drive(
            &instruments(),
            sink,
            stream::iter(read),
            stream::iter(std::iter::repeat_n((), ticks)),
            MarketState::default(),
            &mut |s| statuses.push(s),
            &mut |_| markets += 1,
        ));
        (outcome, statuses, markets)
    }

    /// **T-BL4, subscribe-on-open.** The subscribe frame must be the first
    /// thing written, and must precede `Status::Open` being published --
    /// otherwise a consumer can observe an open socket subscribed to nothing.
    #[test]
    fn subscribe_is_sent_before_open_is_reported() {
        let mut sink = RecordingSink::default();
        let (outcome, statuses, _) = run(vec![Incoming::Text("{}".into())], &mut sink, 0);

        let sent = sink.sent();
        assert_eq!(sent.len(), 1, "exactly one subscribe, no more: {sent:?}");
        assert_eq!(sent[0], subscribe_json(&instruments()));
        assert_eq!(statuses, vec![Status::Open]);
        assert!(outcome.reached_open);
    }

    /// **W-BL1.** An exhausted read stream must end the loop. Before the fix
    /// this could not end it at all, because `stream::select` waits for both
    /// inputs and the ticker never completes.
    ///
    /// The ticker here is deliberately long -- 10_000 ticks -- so a regression
    /// to "wait for the ticker" would show up as this test grinding through
    /// them rather than passing by luck.
    #[test]
    fn an_exhausted_read_stream_ends_the_connection() {
        let mut sink = RecordingSink::default();
        let (outcome, _, _) = run(vec![Incoming::Text("{}".into())], &mut sink, 10_000);
        assert_eq!(outcome.exit, Exit::ReadClosed);
    }

    #[test]
    fn a_transport_error_ends_the_connection() {
        let mut sink = RecordingSink::default();
        let (outcome, _, _) = run(vec![Incoming::Error], &mut sink, 0);
        assert_eq!(outcome.exit, Exit::FrameError);
    }

    #[test]
    fn a_binary_frame_is_dropped_and_is_not_fatal() {
        let mut sink = RecordingSink::default();
        let (outcome, _, markets) = run(vec![Incoming::Other, Incoming::Other], &mut sink, 0);
        assert_eq!(outcome.exit, Exit::ReadClosed, "Other must not be fatal");
        assert_eq!(markets, 0);
    }

    #[test]
    fn a_malformed_text_frame_is_dropped_and_is_not_fatal() {
        let mut sink = RecordingSink::default();
        let (outcome, _, markets) = run(vec![Incoming::Text("not json".into())], &mut sink, 0);
        assert_eq!(outcome.exit, Exit::ReadClosed);
        assert_eq!(markets, 0, "an unparseable frame must not update state");
    }

    /// A failed subscribe means the connection never opened -- and
    /// `reached_open: false` is what keeps the caller's backoff from resetting
    /// on a string of failures.
    #[test]
    fn a_failed_subscribe_never_reports_open() {
        let mut sink = RecordingSink::failing_from(0);
        let (outcome, statuses, _) = run(vec![], &mut sink, 0);
        assert_eq!(
            outcome,
            Outcome {
                reached_open: false,
                exit: Exit::SubscribeFailed
            }
        );
        assert!(
            statuses.is_empty(),
            "Open must never be published when the subscribe failed"
        );
    }

    /// A ping that cannot be written ends the connection so the caller
    /// reconnects. (It is not a *reliable* detector -- see the arm's comment
    /// -- which is why the close sentinel is the real terminator.)
    #[test]
    fn a_failed_ping_ends_the_connection() {
        // Allow the subscribe (send #0), fail the first ping (send #1).
        let mut sink = RecordingSink::failing_from(1);
        let outcome = block_on(drive(
            &instruments(),
            &mut sink,
            stream::iter(vec![Incoming::Text("{}".into())]).chain(stream::pending::<Incoming>()),
            stream::iter(std::iter::repeat_n((), 3)),
            MarketState::default(),
            &mut |_| {},
            &mut |_| {},
        ));
        assert_eq!(outcome.exit, Exit::PingFailed);
        assert!(outcome.reached_open);
    }

    /// Bug review, 2026-10-08: a gateway that refuses the upgrade (401, no
    /// session) leaves the browser socket CLOSED; the subscribe "send"
    /// succeeds anyway and the read side yields an error. That is not an
    /// open connection: no `Status::Open`, and `reached_open` stays false so
    /// the caller backs off and runs the signed-out recheck.
    #[test]
    fn a_refused_upgrade_never_reports_open() {
        let mut sink = RecordingSink::default();
        let (outcome, statuses, _) = run(vec![Incoming::Error], &mut sink, 0);
        assert_eq!(outcome.exit, Exit::FrameError);
        assert!(!outcome.reached_open);
        assert!(statuses.is_empty(), "{statuses:?}");
    }

    /// The keepalive is actually written, and it is the frame the gateway
    /// expects. Pairs with `protocol::ping_json`'s own test.
    /// The keepalive is actually written, and it is the frame the gateway
    /// expects. Pairs with `protocol::ping_json`'s own test.
    ///
    /// Both inputs are finite here so the test cannot hang. An earlier version
    /// paired a *pending* read with a finite ticker, which is a state real
    /// usage never reaches -- the ticker is endless and the read eventually
    /// closes -- and it deadlocked. Kept as a note because the deadlock was in
    /// the fixture, not the driver.
    #[test]
    fn keepalive_pings_are_written_while_the_connection_lives() {
        let mut sink = RecordingSink::default();
        let outcome = block_on(drive(
            &instruments(),
            &mut sink,
            stream::iter(vec![Incoming::Other; 4]),
            stream::iter(std::iter::repeat_n((), 2)),
            MarketState::default(),
            &mut |_| {},
            &mut |_| {},
        ));
        assert_eq!(outcome.exit, Exit::ReadClosed);

        let sent = sink.sent();
        assert_eq!(sent[0], subscribe_json(&instruments()));
        assert!(
            sent.len() > 1,
            "at least one ping must have been written: {sent:?}"
        );
        assert!(
            sent.iter().skip(1).all(|m| *m == ping_json()),
            "everything after the subscribe must be a ping: {sent:?}"
        );
    }
}
