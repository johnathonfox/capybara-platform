//! The server-side overlapping-sweep guard on `POST /admin/panic`.
//!
//! # This deliberately does not match the original plan
//!
//! The design this branch started from (`docs/superpowers/plans/
//! 2026-07-30-admin-panic-safety.md`, Task 5) was a **cooldown**: one
//! `tokio::sync::Mutex<Option<i64>>` holding the last-completion timestamp,
//! held across the whole sweep, refusing anything within `PANIC_COOLDOWN_NS`
//! (10s) of the previous sweep finishing.
//!
//! That plan was written before Task 4 detached the sweep with `tokio::spawn`
//! specifically so a client timeout could not abort it mid-instrument (see
//! `admin::http::panic_handler`'s "Detached from request cancellation" doc).
//! Detachment changes the threat model this guard has to defend against.
//!
//! A cooldown lock **held across the sweep's `.await`** would make a second,
//! concurrent caller *block on the mutex* for as long as the first sweep
//! takes -- 1.5-2 minutes, per that same doc -- and only then get refused.
//! Worse, if the guard were instead awaited *inside* `panic_handler`'s own
//! future rather than inside the spawned task, a client timeout would drop
//! that future, drop the guard's `.await`, and drop the sweep along with it --
//! reintroducing exactly the mid-instrument abort Task 4 exists to prevent.
//!
//! The actual hazard here is not "two clicks two seconds apart" (a real
//! double-click; the sweep hasn't even started twice yet). It is **an
//! operator who retries after a proxy 504** while the *first* sweep is still
//! running, unseen, on the server. That is a genuinely concurrent second
//! sweep, and the fix has to be an **in-flight guard** -- "a sweep is
//! currently running" -- not a time-window cooldown. A cooldown measured from
//! completion either expires while a slow sweep is still going (permitting
//! exactly the concurrent sweep it exists to stop) or has to be set long
//! enough to outlast the sweep, which would disable the panic button for
//! minutes after every legitimate use.
//!
//! # Shape
//!
//! [`PanicGuard::try_start`] is a **non-blocking** check-and-set over a
//! `std::sync::Mutex<Option<i64>>` (never held across an `.await` -- it is
//! only ever locked for the instant it takes to read or write one `Option`).
//! `None` means idle; `Some(started_ns)` means a sweep is in flight. A second
//! caller while one is in flight is refused **immediately** with the elapsed
//! time, not queued behind the first the way a held cooldown lock would queue
//! it -- an operator staring at a spinner deserves an instant "already
//! running", not a 90-second wait for the same answer.
//!
//! On success, `try_start` returns an [`InFlight`] RAII token. The caller
//! moves it **into the `tokio::spawn`ed sweep task**, not into
//! `panic_handler`'s own future -- so a client disconnect (which drops the
//! handler's future, per Task 4) does not touch it. [`InFlight`]'s `Drop`
//! clears the in-flight state, and that Drop runs whether the spawned task
//! returns normally, returns an error, or **panics**: Rust unwinds a
//! panicking task's stack (this workspace does not set `panic = "abort"`),
//! running destructors along the way, and tokio converts the unwind into a
//! `JoinError` at the awaiting side without skipping that unwind. So a wedged
//! *poll* leaves the guard held (correctly -- the sweep really is still
//! running), but a **panicking** sweep releases it immediately. That is the
//! hard requirement: a panic button that a panicking sweep can permanently
//! lock is worse than the double-close it exists to prevent.
//!
//! [`PANIC_GUARD_TTL_NS`] is a backstop, in addition to the Drop-based
//! release, never instead of it: if a task is somehow lost without ever
//! running its destructors (the runtime shuts down mid-poll, or some other
//! path this module cannot see), the guard would otherwise wedge forever.
//! Past the TTL, [`admit`] treats a stale `Some(started_ns)` as if idle and
//! lets a new sweep steal it.
//!
//! **The TTL is derived from the sweep's current worst case, not the
//! pre-Task-4 estimate.** `admin::http::panic_handler`'s "1.5-2 minutes"
//! doc predates Task 4's per-call bound
//! (`submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS`, 15s): under a degraded
//! broker where every call stalls to that bound, one instrument's ~9 broker
//! calls (a list, ~2 cancels, a position read, plus the submit path's own
//! calls — see `panic_handler`'s doc) cost up to `9 * 15s = 135s`. A sweep
//! across a plausible 20-instrument book can therefore legitimately still be
//! running at `20 * 135s = 2700s` = **45 minutes**. Setting the TTL to the
//! old 10-minute figure would let the backstop steal the lock from a sweep
//! that is only slow, not lost, admitting a second concurrent sweep against
//! positions the first is still mid-way through closing — which is the exact
//! hazard this guard exists to prevent. `PANIC_GUARD_TTL_NS` is therefore set
//! to that recomputed worst case, still short enough that a genuinely wedged
//! lock does not survive indefinitely.
//!
//! # What this is not
//!
//! In-memory, so it does not survive a core-api restart and would not
//! coordinate two replicas. Neither matters: a restart mid-panic is a far
//! bigger event than an overlapping request, and this platform runs one
//! core-api against one Alpaca account (the single-operator invariant SP3
//! records as decision 3). A database-backed guard would need a migration for
//! a guarantee nothing in this deployment can use.
//!
//! The decision logic stays pure and unit-tested, per this branch's own
//! convention: [`admit`] takes the guard's whole state as plain values and
//! returns a [`PanicAdmission`], with no clock, mutex, or I/O of its own.
//! [`PanicGuard`] is the thinnest possible wrapper that turns that pure rule
//! into the check-and-set `try_start` needs.

use std::sync::{Arc, Mutex};

/// The instrument-book size [`PANIC_GUARD_TTL_NS`] assumes as a ceiling, not
/// a soft guess.
///
/// **Chosen deliberately over deriving the TTL from the live book size**: the
/// alternative would read the book at admission time (`db::net_positions`
/// count, or similar), but `try_start` is documented and tested as
/// **non-blocking** -- the internal mutex is "never held across an
/// `.await`" (this module's doc, "Shape") -- specifically so a caller is
/// refused or admitted instantly, never queued behind I/O. Adding a database
/// round-trip to every admission check to compute a per-call TTL would
/// violate that invariant for every panic, not just the rare one on a
/// >20-instrument book.
///
/// So instead: this ceiling is documented AND enforced via observability
/// (`admin::panic::panic_all`, Finding D) -- a sweep across a book larger
/// than this logs a warning and increments a metric explaining that the
/// TTL's safety margin may no longer hold, rather than silently trusting an
/// assumption nothing checks. A book than large does NOT refuse to run the
/// emergency flatten (refusing to flatten because the book is "too big"
/// would be strictly worse than the guard weakness it flags); it proceeds,
/// loudly.
pub const PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS: usize = 20;

/// Backstop TTL on the in-flight guard: **45 minutes**.
///
/// Not the normal release path -- [`InFlight`]'s `Drop` is, and it fires on
/// every real exit including a panic. This exists only for the case Drop
/// cannot cover: a task lost without running its destructors.
///
/// Re-derived from Task 4's actual per-call bound, not the pre-Task-4
/// estimate (see this module's doc):
///
/// ```text
/// calls per instrument (worst case)   9   -- 1 list + ~2 cancels + 1 position
///                                             read + ~5 submit-path calls
///                                             (admin::http::panic_handler's doc)
/// × per-call timeout                 15s  -- submit::alpaca::DEFAULT_HTTP_TIMEOUT_SECS
///                                             (Task 4's bound on one call)
/// = per-instrument worst case       135s
/// × plausible instrument count       20   -- PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS,
///                                             admin::http::panic_handler's own
///                                             worked example
/// = sweep worst case                2700s = 45 minutes
/// ```
///
/// Set to that recomputed worst case so it never overrides a legitimately
/// slow (not lost) in-flight sweep, and still short enough that a genuinely
/// wedged lock does not stay locked indefinitely.
///
/// **A book larger than [`PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS`] can
/// legitimately still be running past this TTL** -- the backstop would then
/// admit a concurrent second sweep against positions the first is still
/// mid-way through closing. This module cannot fix that without violating
/// `try_start`'s non-blocking invariant (see that constant's doc); the
/// ceiling is instead documented here and enforced via observability in
/// `admin::panic::panic_all`.
pub const PANIC_GUARD_TTL_NS: i64 = 2_700_000_000_000;

/// Whether a panic sweep may start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PanicAdmission {
    Admit,
    /// Refused: a sweep is already in flight. `since_ns` is `now -
    /// started`, the elapsed time so far -- **negative** if the clock
    /// stepped backwards mid-sweep.
    Busy {
        since_ns: i64,
    },
}

/// The pure admission rule.
///
/// `current_started_ns` is the guard's whole state: `None` if idle, `Some`
/// with the start time of the in-flight sweep otherwise. A backwards clock
/// while a sweep is running (`now_ns < started_ns`) yields a negative
/// elapsed time, which is less than any non-negative TTL and therefore stays
/// `Busy` -- refusing costs the operator a wait, wrongly admitting risks a
/// second concurrent sweep, so this fails closed exactly like the sibling
/// rule it replaces.
///
/// A `ttl_ns` of `0` disables the backstop (every call steals the lock),
/// which is deliberately still expressible here for the pure function even
/// though production always passes [`PANIC_GUARD_TTL_NS`].
pub fn admit(current_started_ns: Option<i64>, now_ns: i64, ttl_ns: i64) -> PanicAdmission {
    let Some(started) = current_started_ns else {
        return PanicAdmission::Admit;
    };
    let since_ns = now_ns.saturating_sub(started);
    if since_ns >= ttl_ns {
        // Stale past the backstop TTL -- treat as if nothing were running.
        PanicAdmission::Admit
    } else {
        PanicAdmission::Busy { since_ns }
    }
}

/// The guard's whole state: `None` when idle. `generation` increments every
/// time a sweep is admitted, so a stale [`InFlight`] token -- one whose lock
/// was stolen out from under it by the TTL backstop -- can tell its own
/// admission apart from whatever admission holds the lock now, and knows not
/// to clear it. Without this, a wedged sweep that eventually *does* drop
/// (just slow, not actually lost) could clobber a legitimately in-flight
/// later sweep's lock the instant it finally falls out of scope.
struct GuardState {
    started_ns: Option<i64>,
    generation: u64,
}

/// Guards `/admin/panic` against a concurrent second sweep. See the module
/// doc for why this is an in-flight guard and not a cooldown.
pub struct PanicGuard {
    ttl_ns: i64,
    state: Mutex<GuardState>,
}

impl PanicGuard {
    pub fn new(ttl_ns: i64) -> Self {
        Self {
            ttl_ns,
            state: Mutex::new(GuardState {
                started_ns: None,
                generation: 0,
            }),
        }
    }

    /// The configured backstop TTL, so the 409 response can name it rather
    /// than hard-coding a number that could drift from the constant.
    pub fn ttl_ns(&self) -> i64 {
        self.ttl_ns
    }

    /// Try to start a sweep. Non-blocking: the internal lock is held only for
    /// the instant it takes to check and (on admission) set one `Option`,
    /// never across an `.await`.
    ///
    /// On success, returns an [`InFlight`] token the caller must move into
    /// the `tokio::spawn`ed sweep task -- not hold in the request handler's
    /// own future, which a client disconnect can drop. On refusal, returns
    /// `Err(since_ns)`, the time the in-flight sweep has been running.
    ///
    /// Takes `self` behind an `Arc` because the returned [`InFlight`] must
    /// outlive this call and be `'static` + `Send` to live inside a spawned
    /// task; a bare `&self` borrow could not do that.
    pub fn try_start(self: &Arc<Self>, now_ns: i64) -> Result<InFlight, i64> {
        let mut state = self.state.lock().expect("panic guard mutex poisoned");
        match admit(state.started_ns, now_ns, self.ttl_ns) {
            PanicAdmission::Admit => {
                state.started_ns = Some(now_ns);
                state.generation = state.generation.wrapping_add(1);
                let generation = state.generation;
                drop(state);
                Ok(InFlight {
                    guard: self.clone(),
                    generation,
                })
            }
            PanicAdmission::Busy { since_ns } => Err(since_ns),
        }
    }

    /// Clear the in-flight state, but only if `generation` still matches the
    /// admission currently holding the lock. Called only from
    /// [`InFlight::drop`]; see [`GuardState::generation`] for why the check
    /// exists.
    fn release(&self, generation: u64) {
        let mut state = self.state.lock().expect("panic guard mutex poisoned");
        if state.generation == generation {
            state.started_ns = None;
        }
    }
}

/// RAII proof that a sweep was admitted. Move this into the spawned sweep
/// task and let it fall out of scope there -- its `Drop` clears the guard on
/// every exit path of that task, including a panic, because Rust unwinds a
/// panicking task's stack (no `panic = "abort"` in this workspace) and tokio
/// turns that unwind into a `JoinError` without skipping it.
///
/// Carries nothing but the `Arc<PanicGuard>` and the generation it was
/// admitted under -- no `since_ns`, no summary -- because its only job is
/// releasing the lock it owns, not reporting.
pub struct InFlight {
    guard: Arc<PanicGuard>,
    generation: u64,
}

impl Drop for InFlight {
    fn drop(&mut self) {
        self.guard.release(self.generation);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const MINUTE_NS: i64 = 60_000_000_000;
    const HOUR_NS: i64 = 3_600_000_000_000;

    // -- the pure rule --

    #[test]
    fn an_idle_guard_is_always_admitted() {
        assert_eq!(
            admit(None, 1_000, PANIC_GUARD_TTL_NS),
            PanicAdmission::Admit
        );
    }

    #[test]
    fn a_second_sweep_while_one_is_in_flight_is_refused_with_the_elapsed_time() {
        // The real bug: a client retries after a 504 while the first sweep is
        // still genuinely running on the server -- concurrent closes for the
        // same instruments.
        let started = 1_000_000_000_000;
        let two_seconds_later = started + 2_000_000_000;
        assert_eq!(
            admit(Some(started), two_seconds_later, HOUR_NS),
            PanicAdmission::Busy {
                since_ns: 2_000_000_000
            }
        );
    }

    #[test]
    fn past_the_ttl_backstop_a_stale_lock_is_admitted() {
        let started = 1_000_000_000_000;
        assert_eq!(
            admit(
                Some(started),
                started + PANIC_GUARD_TTL_NS + 1,
                PANIC_GUARD_TTL_NS
            ),
            PanicAdmission::Admit
        );
    }

    #[test]
    fn exactly_at_the_ttl_boundary_is_admitted() {
        let started = 1_000_000_000_000;
        assert_eq!(
            admit(
                Some(started),
                started + PANIC_GUARD_TTL_NS,
                PANIC_GUARD_TTL_NS
            ),
            PanicAdmission::Admit
        );
    }

    #[test]
    fn a_backwards_clock_while_a_sweep_is_running_still_refuses() {
        // NTP stepping the clock back while a sweep is in flight must never
        // turn into "elapsed looks huge, admit a second one". Refusing costs
        // the operator one retry; admitting risks two concurrent sweeps.
        let started = 1_000_000_000_000;
        assert_eq!(
            admit(Some(started), started - 5_000_000_000, HOUR_NS),
            PanicAdmission::Busy {
                since_ns: -5_000_000_000
            }
        );
    }

    #[test]
    fn a_zero_ttl_disables_the_backstop_and_admits_everything() {
        let started = 1_000_000_000_000;
        assert_eq!(admit(Some(started), started, 0), PanicAdmission::Admit);
    }

    #[test]
    fn the_default_ttl_backstop_matches_the_recomputed_worst_case() {
        // 9 calls/instrument * 15s/call (Task 4's DEFAULT_HTTP_TIMEOUT_SECS)
        // * PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS = 2700s = 45 minutes. See
        // PANIC_GUARD_TTL_NS's doc for the full arithmetic and why the old
        // 10-minute figure (from before Task 4 bounded each broker call) is
        // no longer safe.
        let calls_per_instrument = 9;
        let per_call_timeout_ns = 15 * 1_000_000_000;
        let expected =
            calls_per_instrument * per_call_timeout_ns * PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS as i64;
        assert_eq!(PANIC_GUARD_TTL_NS, expected);
        assert_eq!(PANIC_GUARD_TTL_NS, 2_700_000_000_000);
    }

    #[test]
    fn the_assumed_max_instruments_ceiling_is_the_documented_twenty() {
        assert_eq!(PANIC_GUARD_ASSUMED_MAX_INSTRUMENTS, 20);
    }

    // -- the guard itself --

    #[test]
    fn the_first_call_is_admitted_and_holds_the_guard() {
        let guard = Arc::new(PanicGuard::new(HOUR_NS));
        let token = guard.try_start(common::time::now_unix_ns());
        assert!(token.is_ok());
    }

    #[test]
    fn a_concurrent_second_call_is_refused_immediately_while_the_first_is_still_in_flight() {
        // THE POINT OF THE GUARD. Not queued behind the first call the way a
        // cooldown lock held across the sweep's .await would queue it -- an
        // immediate refusal, because the caller must not block waiting for
        // an answer it could get right now.
        let guard = Arc::new(PanicGuard::new(HOUR_NS));
        let now = common::time::now_unix_ns();
        let _first = guard.try_start(now).expect("first sweep is admitted");

        let second = guard.try_start(now);
        assert!(
            second.is_err(),
            "a concurrent sweep must be refused, not queued"
        );
    }

    #[test]
    fn dropping_the_in_flight_token_releases_the_guard_for_a_later_call() {
        let guard = Arc::new(PanicGuard::new(HOUR_NS));
        let now = common::time::now_unix_ns();
        let first = guard.try_start(now).expect("first sweep is admitted");
        drop(first);

        let second = guard.try_start(common::time::now_unix_ns());
        assert!(
            second.is_ok(),
            "the guard must be free again once the first token is dropped"
        );
    }

    #[tokio::test]
    async fn a_panicking_sweep_task_still_releases_the_guard() {
        // THE HARD REQUIREMENT. The token is moved into a spawned task --
        // exactly how panic_handler uses it -- and that task panics before
        // ever dropping the token by falling out of scope normally. If Drop
        // did not run during the unwind, the guard would be locked forever
        // and the panic button would be permanently disabled, which is
        // strictly worse than the double-close this guard prevents.
        let guard = Arc::new(PanicGuard::new(HOUR_NS));
        let spawned_guard = guard.clone();
        let now = common::time::now_unix_ns();

        let handle = tokio::spawn(async move {
            let _in_flight = spawned_guard
                .try_start(now)
                .expect("first sweep is admitted");
            panic!("simulated sweep panic mid-instrument");
        });

        let outcome = handle.await;
        assert!(outcome.is_err(), "the spawned task must have panicked");

        let after = guard.try_start(common::time::now_unix_ns());
        assert!(
            after.is_ok(),
            "the guard must be released even though the sweep that held it panicked"
        );
    }

    #[tokio::test]
    async fn a_normally_completing_spawned_sweep_releases_the_guard_too() {
        let guard = Arc::new(PanicGuard::new(HOUR_NS));
        let spawned_guard = guard.clone();
        let now = common::time::now_unix_ns();

        let handle = tokio::spawn(async move {
            let _in_flight = spawned_guard
                .try_start(now)
                .expect("first sweep is admitted");
            1u8
        });

        assert_eq!(handle.await.unwrap(), 1u8);
        assert!(guard.try_start(common::time::now_unix_ns()).is_ok());
    }

    #[test]
    fn a_stale_token_dropped_after_its_lock_was_stolen_does_not_clobber_the_new_one() {
        // The scenario the generation counter exists for: the "wedged" sweep
        // wasn't actually lost, just slow. Its TTL expires, a new sweep steals
        // the lock, and only THEN does the original token finally drop. That
        // drop must be a no-op -- it must not release the lock the new sweep
        // is legitimately holding.
        let guard = Arc::new(PanicGuard::new(MINUTE_NS));
        let start = common::time::now_unix_ns();
        let stale = guard.try_start(start).expect("first sweep is admitted");

        let stolen_at = start + MINUTE_NS + 1;
        let fresh = guard
            .try_start(stolen_at)
            .expect("past the TTL, the stale lock can be stolen");

        drop(stale); // the original, slow-but-not-lost sweep finally finishes

        let still_busy = guard.try_start(stolen_at + 1);
        assert!(
            still_busy.is_err(),
            "the fresh sweep's lock must survive the stale token's late drop"
        );

        drop(fresh);
        assert!(
            guard.try_start(stolen_at + 2).is_ok(),
            "the fresh sweep's own drop must still release normally"
        );
    }

    #[test]
    fn a_stale_lock_past_the_ttl_can_be_stolen_by_a_later_call() {
        // Only reachable in production if a task were somehow lost without
        // running its Drop -- the backstop this module's doc describes as a
        // last resort, never the normal release path.
        let guard = Arc::new(PanicGuard::new(MINUTE_NS));
        let start = common::time::now_unix_ns();
        let _stuck = guard.try_start(start).expect("first sweep is admitted");

        let too_soon = guard.try_start(start + 1_000_000_000);
        assert!(too_soon.is_err(), "well within the TTL, still busy");

        let after_ttl = guard.try_start(start + MINUTE_NS + 1);
        assert!(
            after_ttl.is_ok(),
            "past the TTL backstop, a stale lock can be stolen"
        );
    }
}
