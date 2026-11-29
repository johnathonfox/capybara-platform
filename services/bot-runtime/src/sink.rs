//! Translate spec-engine's abstract `Intent`s into broker-side order actions
//! (principle #6: every directional `Enter` gets a broker-held bracket/oto —
//! never an in-memory "mental stop"). `OrderSink` is generic so a dry-run
//! `RecordingSink` (tests, the Task 9 parity test) and the live
//! `HttpOrderSink` share one call surface.

use rust_decimal::Decimal;
use serde_json::json;

/// Decimal places kept on a crypto entry quantity. Finer than the minimum
/// increment of any pair in the registry, and safely inside Alpaca's precision
/// limit; truncation to it can only ever under-spend.
/// 2026-08-21 10:00 ET. Every test predating extended sessions assumes the
/// regular session, which is what they were written against.
#[cfg(test)]
const REGULAR_TEST_BAR_NS: i64 = 1_787_320_800_000_000_000;
/// 2026-08-21 08:00 ET — pre-market.
#[cfg(test)]
const EXTENDED_TEST_BAR_NS: i64 = 1_787_313_600_000_000_000;

const CRYPTO_QTY_SCALE: u32 = 8;
/// Equity prices must land on the penny. Alpaca refuses a sub-penny increment
/// outright (`42210000`), and `mark * (1 +/- pct)` almost never lands on one by
/// itself — which cost `soxs-intraday-mean-reversion` 47 consecutive entries.
/// Two decimals is a legal increment at every price: below $1.00 Alpaca allows
/// four, and a 2dp price is still a multiple of that finer tick.
const EQUITY_PX_SCALE: u32 = 2;

use spec_engine::{HaltReason, Intent, Side};

use crate::core_api_client::CoreApiClient;

/// How the broker will end up holding this position's protection.
///
/// Both variants satisfy principle #6 — the stop lives at Alpaca either way.
/// They differ only in *when* it gets there, and that is forced by the broker
/// rather than chosen: Alpaca refuses an attached bracket on crypto outright,
/// and refuses a plain `stop` for crypto too. Measured, not inferred; see the
/// capability matrix in `spec_boot`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Protection {
    /// Bracket/OTO legs submitted *with* the entry and held at the broker from
    /// the moment it fills. Equities. Requires a whole-share `qty` — Alpaca
    /// refuses a bracket on a fractional order.
    Attached,
    /// A standalone `stop_limit` core-api places once the entry fills (R-BL9).
    /// Crypto. The entry itself is a simple order carrying the intended stop
    /// level as metadata, so fractional quantities are fine.
    ///
    /// The gap between fill and placement is real, and is why core-api pairs
    /// its fill trigger with a sweep; see `core_api::submit::protect`.
    PostFill,
}

#[derive(Debug, Clone, PartialEq)]
pub enum OrderAction {
    Enter {
        symbol: String,
        side: Side,
        /// Quantity in units of the instrument.
        ///
        /// Floored to WHOLE units under [`Protection::Attached`]: Alpaca
        /// refuses a bracket on a fractional order (`fractional orders must be
        /// simple`), so a fractional equity entry could carry no broker-held
        /// protection at all. Under [`Protection::PostFill`] the entry is a
        /// simple order, so the fraction is kept — flooring a 0.16 BTC entry to
        /// zero would silently cancel every crypto trade the spec asked for.
        /// See [`intent_to_action`].
        qty: Decimal,
        stop_price: Decimal,
        take_profit_price: Option<Decimal>,
        protection: Protection,
    },
    Buy {
        symbol: String,
        notional: Decimal,
    },
    Exit {
        symbol: String,
        /// Decides the ORDER of the two broker calls a close needs. See the
        /// `Exit` arm of `HttpOrderSink::submit` — for crypto, closing before
        /// cancelling cannot work at all.
        protection: Protection,
    },
    Halt {
        reason: HaltReason,
    },
    /// Cancel this strategy's own stale resting entry orders on `symbol`, by
    /// client order id (#154). The ids are the entry-side orders this bar's
    /// working-orders read listed for the symbol.
    CancelEntry {
        symbol: String,
        client_order_ids: Vec<String>,
    },
}

/// `base * (1 - pct/100)` (stop, below) or `base * (1 + pct/100)` (target,
/// above). Unlike `spec_engine`'s own `checked_pct_level` (crate-private to
/// spec-engine), this falls back to `base` on overflow rather than
/// propagating `None` — these percentages are already boot-validated to be
/// in-range (`spec_boot::assert_live_safe`), so the fallback is a pure
/// never-panic backstop, not an expected path.
fn pct_level(base: Decimal, pct: Decimal, add: bool) -> Decimal {
    let hundred = Decimal::from(100);
    let ratio = match pct.checked_div(hundred) {
        Some(r) => r,
        None => return base,
    };
    let factor = if add {
        Decimal::ONE.checked_add(ratio)
    } else {
        Decimal::ONE.checked_sub(ratio)
    };
    match factor.and_then(|f| base.checked_mul(f)) {
        Some(v) => v,
        None => base,
    }
}

/// The protection shape an ENTRY submitted at `ts_ns` can actually use.
///
/// **`ts_ns` is when the order will be SUBMITTED, never when the bar closed.**
/// The two differ by however long evaluation took, and near a boundary they
/// fall on opposite sides of it: a 09:29 bar acted on at 09:31 is a
/// regular-session order however the bar is labelled. Reading the bar clock
/// here put this function on a different session from core-api, which routes
/// on wall clock (`http::extended_session_limit_px`) — so the bot could pick
/// PostFill for an order core-api then submitted into the regular session,
/// downgrading an equity from an atomic bracket to a deferred stop for no
/// reason. One clock, and it is the submitting one.
///
/// An attached bracket is the shape with no unguarded window, and it is what an
/// equity entry uses in the regular session. **Alpaca refuses `bracket`, `oco`
/// and `oto` outright when `extended_hours` is set**, so out of hours that shape
/// does not exist and an entry using it is simply rejected.
///
/// What does exist is [`Protection::PostFill`]: a simple entry carrying the stop
/// LEVEL as metadata, with core-api placing a standalone stop once the fill
/// lands. That order is accepted out of hours — measured on the account
/// 2026-08-21, a `stop`/`gtc` submitted at 16:02 ET was accepted and rested —
/// it simply cannot TRIGGER until the regular session, exactly like a bracket
/// leg carried overnight.
///
/// PostFill's usual cost, the window between fill and stop placement, is **free
/// here**: no stop could have fired in that window anyway. It is the same shape
/// crypto has used in production since R-BL9, for the same reason (Alpaca
/// refuses brackets there too).
///
/// Crypto is unaffected — it is already `PostFill` and has no session.
///
/// This does NOT decide whether trading out of hours is wise; the spec decides
/// that by declaring `sessions: extended`, and the promotion gate judges it on
/// per-session friction and on legs that cannot fill out of hours (`F-3`/R7).
/// This function only makes the capability exist.
fn entry_protection(boot_shape: Protection, ts_ns: i64) -> Protection {
    match boot_shape {
        Protection::PostFill => Protection::PostFill,
        Protection::Attached if !common::session::is_us_regular_hours(ts_ns) => {
            Protection::PostFill
        }
        Protection::Attached => Protection::Attached,
    }
}

/// Translate one `Intent` into an `OrderAction`, given this bar's `mark`
/// (close), current `equity` (for `Enter`'s notional sizing), and the spec's
/// fixed exit thresholds. `stop_loss_pct`/`take_profit_pct` are `None` only
/// for a DCA spec (whose `Buy`/`Exit` never read them).
pub fn intent_to_action(
    intent: &Intent,
    mark: Decimal,
    equity: Decimal,
    stop_loss_pct: Option<Decimal>,
    take_profit_pct: Option<Decimal>,
    // The BOOT shape — a stand-in for asset class. It decides SIZING, which is
    // an asset-class property and not a session one.
    protection: Protection,
    // When this order will be SUBMITTED -- wall clock, not the bar's label.
    // Only the ENTRY BODY reads it, via `entry_protection`: out of hours the
    // bracket shape does not exist.
    submit_ts_ns: i64,
) -> OrderAction {
    match intent {
        Intent::Enter {
            symbol,
            side,
            target_fraction,
            exit_override,
        } => {
            // An ATR spec's legs were resolved by the interpreter on this very
            // close (D2); the broker must hold the same stop and target the
            // interpreter evaluates. Empty for every other spec, which keeps
            // the spec's own percents exactly as before.
            let stop_loss_pct = stop_loss_pct.map(|spec| exit_override.stop_loss_or(spec));
            let take_profit_pct = exit_override.take_profit_or(take_profit_pct);
            debug_assert!(
                stop_loss_pct.is_some(),
                "a signal_based Enter must carry a stop_loss_pct (principle #6); DCA never emits Enter"
            );
            // `equity * target_fraction` is a dollar amount; divide by the mark
            // to get units. Truncated or floored, never rounded up:
            // `max_gross_exposure` is a cap, so overshooting the requested
            // fraction is the one direction that is never safe.
            let qty = if mark.is_zero() {
                // Never divide by a zero mark. A bar cannot legitimately close
                // at zero, so this is a corrupt-input backstop, and zero units
                // is the safe answer -- the sink skips it.
                Decimal::ZERO
            } else {
                let raw = equity * *target_fraction / mark;
                // Keyed on the BOOT shape deliberately, never on
                // `entry_protection`'s per-bar answer. This is an ASSET-CLASS
                // rule: Alpaca supports fractional equity only as a market
                // order, so a fractional equity position cannot carry a stop of
                // any kind -- not a bracket leg and not the standalone stop the
                // PostFill shape places. Flooring is required out of hours for
                // the same reason it is required in it. Reading the per-bar
                // shape here sized an out-of-hours AAPL entry at
                // 2083.33333333 shares; the parity golden caught it.
                match protection {
                    // Whole shares only. Alpaca refuses a bracket on a
                    // fractional order, so a fractional equity entry would
                    // reach the broker with no protective legs at all. A
                    // fraction worth less than one share floors to zero and the
                    // sink skips it loudly.
                    Protection::Attached => raw.floor(),
                    // Crypto entries are simple orders, so the fraction is
                    // KEPT -- flooring 0.16 BTC to zero would silently drop
                    // every entry the spec asked for. Truncated to 8dp, which
                    // is finer than any pair we trade and safely inside
                    // Alpaca's precision limit, and truncation can only ever
                    // under-spend.
                    Protection::PostFill => raw.trunc_with_scale(CRYPTO_QTY_SCALE),
                }
            };
            // Side-aware geometry, mirroring spec-engine's exit.rs convention:
            // LONG stop sits below entry (add=false), target above (add=true);
            // SHORT inverts both — stop above entry (add=true), target below
            // (add=false). Getting this wrong breaks core-api's risk gate
            // (`bracket_legs`), which rejects a `sell` bracket unless
            // take_profit < stop.
            let stop_adds = *side == Side::Short;
            let target_adds = *side == Side::Long;
            let stop_price = pct_level(mark, stop_loss_pct.unwrap_or(Decimal::ZERO), stop_adds);
            let take_profit_price = take_profit_pct.map(|tp| pct_level(mark, tp, target_adds));
            // Round to the venue's tick HERE, not in core-api's mapper, so the
            // price the risk engine validates, the price stored in
            // `order_submissions.request`, and the price Alpaca receives are
            // one number. Rounding at the mapper would recreate exactly the
            // silent server-side coercion finding I4 already calls a defect
            // (the crypto `time_in_force` rewrite, invisible in the audit
            // trail). Crypto is left alone — this is an equity tick rule.
            let (stop_price, take_profit_price) = match protection {
                Protection::Attached => (
                    stop_price.round_dp(EQUITY_PX_SCALE),
                    take_profit_price.map(|p| p.round_dp(EQUITY_PX_SCALE)),
                ),
                Protection::PostFill => (stop_price, take_profit_price),
            };
            OrderAction::Enter {
                symbol: symbol.clone(),
                side: *side,
                qty,
                stop_price,
                take_profit_price,
                // The BODY shape, which unlike sizing does depend on the
                // session.
                protection: entry_protection(protection, submit_ts_ns),
            }
        }
        Intent::Buy { symbol, notional } => OrderAction::Buy {
            symbol: symbol.clone(),
            notional: *notional,
        },
        // The spec's own protection shape, never a default: an `Attached`
        // hardcoded here would make every crypto exit close-before-cancel,
        // which is the exact bug R-BL10 fixes.
        Intent::Exit { symbol, .. } => OrderAction::Exit {
            symbol: symbol.clone(),
            protection,
        },
        Intent::Halt { reason } => OrderAction::Halt { reason: *reason },
        // No ids here: which orders to cancel is a broker fact the driver read
        // this bar, so `driver::on_closed_bar` fills them in (#154).
        Intent::CancelEntry { symbol, .. } => OrderAction::CancelEntry {
            symbol: symbol.clone(),
            client_order_ids: Vec::new(),
        },
    }
}

/// Internal trait: only this crate's own `driver.rs`/tests implement or
/// consume it, and it never crosses a crate boundary as a `dyn` object, so
/// the `async_fn_in_trait` lint's caller-specified auto-trait-bound concerns
/// don't apply here (same precedent as `CoreApiClient`).
#[allow(async_fn_in_trait)]
pub trait OrderSink {
    async fn submit(&mut self, action: OrderAction);

    /// The strategy id this sink attributes its orders to, or `""` when it
    /// attributes none. The driver asks core-api for the orders still working
    /// under exactly this id (#154), so "which orders are ours" can never
    /// drift from how they were tagged.
    fn strategy_id(&self) -> &str;
}

/// Dry-run sink: collects every submitted action instead of calling out.
/// Used by unit tests and the Task 9 parity test.
#[derive(Debug, Default)]
pub struct RecordingSink {
    pub actions: Vec<OrderAction>,
    /// Empty by default: no attribution, so no working-order read.
    pub strategy_id: String,
}

impl OrderSink for RecordingSink {
    async fn submit(&mut self, action: OrderAction) {
        self.actions.push(action);
    }

    fn strategy_id(&self) -> &str {
        &self.strategy_id
    }
}

/// `order_class` is `"bracket"` (both legs) when a take-profit is set,
/// `"oto"` (stop-loss leg only) otherwise — see this task's design note.
/// `side` opens the position: `Side::Long` → `"buy"`, `Side::Short` →
/// `"sell"`. Closing a short is handled entirely by core-api's side-aware
/// `close_position` (Task 5) — the `Exit` path never calls this function.
/// `strategy_id` is set on the body only when non-empty, so a
/// health-only/misconfigured bot (empty `config.strategy_id`) sends no
/// attribution rather than `"strategy_id":""`.
#[allow(clippy::too_many_arguments)] // every argument is an independent scalar of the order being built; bundling them would move the same fields one level down for no clarity gain.
fn build_enter_body_tagged(
    symbol: &str,
    side: Side,
    qty: Decimal,
    stop_price: Decimal,
    take_profit_price: Option<Decimal>,
    protection: Protection,
    strategy_id: &str,
    strategy_version: Option<i32>,
) -> serde_json::Value {
    let side_str = match side {
        Side::Long => "buy",
        Side::Short => "sell",
    };
    let mut body = json!({
        "instrument_id": symbol,
        "side": side_str,
        "order_type": "market",
        "qty": qty.to_string(),
    });

    match protection {
        Protection::Attached => {
            body["time_in_force"] = json!("day");
            body["stop_loss"] = json!({ "stop_price": stop_price.to_string() });
            match take_profit_price {
                Some(tp) => {
                    body["order_class"] = json!("bracket");
                    body["take_profit"] = json!({ "limit_price": tp.to_string() });
                }
                None => {
                    body["order_class"] = json!("oto");
                }
            }
        }
        Protection::PostFill => {
            // A SIMPLE order. Any `order_class` here is refused outright
            // (`crypto orders not allowed for advanced order_class: otoco`),
            // and so is a plain `stop` leg -- which is the whole reason the
            // stop level travels as metadata instead.
            //
            // GTC because a crypto close is rejected with `day` (LESSONS), and
            // because the protective stop core-api derives from this must not
            // expire at the end of a session and quietly stop protecting.
            body["time_in_force"] = json!("gtc");
            body["protective_stop_px"] = json!(stop_price.to_string());
            // The take-profit is DELIBERATELY dropped, not forgotten. Alpaca
            // gives crypto no OCO, so a resting take-profit and a resting stop
            // would each reserve the same balance and neither would cancel the
            // other on fill -- the second could execute against a position that
            // no longer exists and open the opposite one. spec-engine still
            // evaluates take_profit on bar close (exit.rs), so what is lost is
            // intrabar precision on the profitable side; a missed STOP costs
            // capital, which is why the two are not treated alike.
        }
    }

    tag_attribution(&mut body, strategy_id, strategy_version);
    body
}

fn build_buy_body_tagged(
    symbol: &str,
    notional: Decimal,
    strategy_id: &str,
    strategy_version: Option<i32>,
) -> serde_json::Value {
    let mut body = json!({
        "instrument_id": symbol,
        "side": "buy",
        "order_type": "market",
        "notional": notional_for_wire(notional).to_string(),
        "time_in_force": "day",
    });
    tag_attribution(&mut body, strategy_id, strategy_version);
    body
}

/// Format a USD notional for the wire: **truncated to 2 decimal places**.
///
/// Alpaca rejects a notional with more than 2 decimals outright
/// (`42210000 "notional value must be limited to 2 decimal places"`), and
/// `Enter`'s notional is `equity * target_fraction` — an account equity like
/// `103508.771929824` produces exactly that. Before this, EVERY bot entry was
/// refused at the broker; found by the first end-to-end run in which a bot
/// actually emitted an order (R-BL8), not by any test, because nothing below
/// this line had ever reached Alpaca.
///
/// TRUNCATED, not rounded: rounding up would push the order marginally past the
/// exposure the spec's `target_fraction` asked for, and `max_gross_exposure` is
/// a cap rather than a target. Truncating can only ever under-spend.
fn notional_for_wire(notional: Decimal) -> Decimal {
    notional.trunc_with_scale(2)
}

/// Attach `(strategy_id, strategy_version)` to an order body.
///
/// The version is set ONLY inside the non-empty-id branch, and that nesting is
/// the point: core-api rejects a `strategy_version` with no `strategy_id` at
/// the boundary (400), because the attribution key is the pair and a version
/// alone names nothing. A file-mode bot sends the id with no version, which is
/// the legitimate "version unrecorded" bucket — never version 1.
fn tag_attribution(body: &mut serde_json::Value, strategy_id: &str, version: Option<i32>) {
    if strategy_id.is_empty() {
        return;
    }
    body["strategy_id"] = json!(strategy_id);
    if let Some(v) = version {
        body["strategy_version"] = json!(v);
    }
}

/// Live sink: every action goes through core-api's one order path.
/// `strategy_id` (from `config.strategy_id`) attributes every OPEN order this
/// sink submits (Enter/Buy) to the strategy that placed it, for the
/// leaderboard; empty means no attribution (health-only/misconfigured boot).
pub struct HttpOrderSink<C: CoreApiClient> {
    client: C,
    strategy_id: String,
    /// The registry version this process booted with (R-BL5). `None` in file
    /// mode — the honest "version unrecorded" attribution bucket.
    strategy_version: Option<i32>,
}

impl<C: CoreApiClient> HttpOrderSink<C> {
    pub fn new(client: C, strategy_id: String, strategy_version: Option<i32>) -> Self {
        Self {
            client,
            strategy_id,
            strategy_version,
        }
    }
}

impl<C: CoreApiClient> OrderSink for HttpOrderSink<C> {
    fn strategy_id(&self) -> &str {
        &self.strategy_id
    }

    async fn submit(&mut self, action: OrderAction) {
        // Every order this bot places passes through here, from a bar loop that
        // is nobody's HTTP request — so without this, nothing waits for it.
        //
        // The arm that makes it matter is `Exit`: it cancels the protective
        // order and only then closes. Dying between those two steps leaves a
        // live position whose protection has already been cancelled, which is
        // the precise state principle 6 exists to forbid — reached by shutting
        // down at the wrong moment rather than by any bug in the logic.
        //
        // `DryRunSink` needs none of this: it calls nothing, and records to
        // memory that is gone at exit anyway.
        let _critical = common::shutdown::critical().await;
        match action {
            OrderAction::Enter {
                symbol,
                side,
                qty,
                stop_price,
                take_profit_price,
                protection,
            } => {
                // Sizing rounded down to nothing. Skip it loudly: a
                // zero-quantity order is rejected by the broker anyway, and
                // silently dropping an entry the spec asked for is precisely
                // the kind of quiet divergence between backtest and live that
                // principle #8 exists to prevent.
                if qty <= Decimal::ZERO {
                    let why = match protection {
                        Protection::Attached => {
                            "target fraction is worth less than one whole share"
                        }
                        Protection::PostFill => "target fraction rounds to zero units",
                    };
                    tracing::warn!(symbol, why, "entry skipped");
                    metrics::counter!("bot_entry_below_one_share_total").increment(1);
                    return;
                }
                let body = build_enter_body_tagged(
                    &symbol,
                    side,
                    qty,
                    stop_price,
                    take_profit_price,
                    protection,
                    &self.strategy_id,
                    self.strategy_version,
                );
                if let Err(e) = self.client.submit_order(&body).await {
                    tracing::error!(error = %e, symbol, "enter submit failed");
                    metrics::counter!("bot_order_submit_errors_total").increment(1);
                }
            }
            OrderAction::Buy { symbol, notional } => {
                let body = build_buy_body_tagged(
                    &symbol,
                    notional,
                    &self.strategy_id,
                    self.strategy_version,
                );
                if let Err(e) = self.client.submit_order(&body).await {
                    tracing::error!(error = %e, symbol, "buy submit failed");
                    metrics::counter!("bot_order_submit_errors_total").increment(1);
                }
            }
            OrderAction::Exit { symbol, protection } => {
                // Both calls are symbol-scoped, never account-wide: an
                // account-wide cancel from a bot would kill every other bot's
                // and every manual resting order on a shared paper account
                // (coordinator-rejected design).
                //
                // The pre-close cancel a crypto exit needs is not a style
                // choice -- it is forced -- but since #168 it is no longer a
                // call the bot makes. It is a FLAG on the close, so core-api
                // performs it inside the instrument lock it already holds.
                //
                // Two calls left the lock free between them, and the protection
                // sweep took an epoch in that gap on 2026-09-16 08:01 ET: the
                // row had just been re-armed by the cancel and the balance had
                // just been released, so the sweep tried to arm a position that
                // was deliberately mid-close. It lost the race and logged the
                // run's only alarm. Winning would have been worse -- a rested
                // stop re-reserves the balance, and the close finds nothing to
                // sell.
                let cancel_resting = match protection {
                    // A resting crypto stop_limit reserves the WHOLE position:
                    // `qty_available` drops to 0, so a close that sells
                    // min(ledger, qty_available) finds nothing to sell and the
                    // exit silently does nothing. Cancelling releases the
                    // balance -- measured live 2026-08-04, R-BL10.
                    //
                    // The position is still briefly unprotected between the
                    // cancel and the close, but that window is now INSIDE the
                    // lock, where the sweep cannot reach it. A cancel that
                    // fails refuses the close server-side, leaving the stop
                    // resting -- the same safe failure as before, decided by
                    // the one component that can see both halves.
                    Protection::PostFill => true,
                    // An attached bracket's resting sell legs DO reserve the
                    // shares — `qty_available` reads 0, measured against the
                    // live paper account on 2026-08-20. This arm used to claim
                    // the opposite and close first on that basis; see the
                    // trailing-cancel comment below for what that cost.
                    //
                    // `close_position` cancels the reservation itself, gated on
                    // exactly this symptom, so the exit does not ask for one
                    // here. Cancelling twice is what broke it.
                    Protection::Attached => false,
                };

                // ONE call. A separate cancel would re-open the #168 window,
                // and a retry or fallback here would defeat the point: if
                // core-api refused, the stop is still resting and the position
                // is still protected, which is the safe state to leave. The
                // next bar re-decides.
                if let Err(e) = self.client.close_position(&symbol, cancel_resting).await {
                    tracing::error!(error = %e, symbol, cancel_resting, "exit close failed");
                    metrics::counter!("bot_order_close_errors_total").increment(1);
                }

                // NO trailing cancel. It used to run here for `Attached`, to
                // sweep up legs the broker had not cleared — and it raced the
                // close it had just issued.
                //
                // Measured on the live paper account, 2026-08-20, three times:
                //
                //   16:16:04Z  bracket legs canceled   (by `close_position`)
                //   16:16:06Z  sell market submitted   (the close)
                //   16:16:07Z  sell market CANCELED    (by this cancel)
                //
                // One second apart. The position kept its shares and lost its
                // stop — the exact combination principle #6 exists to prevent —
                // and the next bar repeated it. Nothing cleans up after the
                // close now because there is nothing left to clean: the only
                // resting orders are the reservation, and `close_position`
                // cancels those before it sells.
            }
            OrderAction::Halt { reason } => {
                // No broker call here: Task 9's driver already issued one
                // `Exit{symbol}` (close + symbol-scoped cancel, the arm
                // above) per symbol in the spec's Universe::Static set
                // BEFORE submitting this `Halt` marker. This arm only
                // records/logs that the strategy is now halted.
                tracing::warn!(
                    ?reason,
                    "strategy halted; no further orders will be submitted"
                );
            }
            OrderAction::CancelEntry {
                symbol,
                client_order_ids,
            } => {
                // By id, and only ids core-api attributes to this strategy: a
                // symbol-scoped cancel would also take another strategy's or a
                // manual order on the same instrument. A failure is left to the
                // interpreter, which asks again on the next bar the entry still
                // works.
                for id in &client_order_ids {
                    match self
                        .client
                        .cancel_working_order(&self.strategy_id, id)
                        .await
                    {
                        Ok(()) => {
                            tracing::info!(%symbol, client_order_id = %id, "stale entry cancelled");
                            metrics::counter!("bot_stale_entries_cancelled_total").increment(1);
                        }
                        Err(e) => {
                            tracing::warn!(%symbol, client_order_id = %id, error = %e,
                                "stale entry cancel failed; retried next bar");
                            metrics::counter!("bot_stale_entry_cancel_errors_total").increment(1);
                        }
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    use spec_engine::{ExitReason, Side};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// An equity entry out of hours cannot use a bracket — the venue refuses
    /// `bracket`/`oco`/`oto` with `extended_hours` — so it takes the PostFill
    /// shape: a simple order carrying the stop LEVEL, with core-api placing a
    /// standalone stop once the fill lands. That stop is accepted out of hours
    /// (measured 2026-08-21, 16:02 ET); it simply cannot trigger until the
    /// regular session, exactly like a bracket leg carried overnight.
    #[test]
    fn an_equity_entry_out_of_hours_takes_the_post_fill_shape() {
        assert_eq!(
            entry_protection(Protection::Attached, EXTENDED_TEST_BAR_NS),
            Protection::PostFill
        );
    }

    /// In the regular session the bracket is available and is strictly better —
    /// atomic with the entry, no unguarded window at all. Nothing changes there.
    #[test]
    fn an_equity_entry_in_the_regular_session_still_uses_a_bracket() {
        assert_eq!(
            entry_protection(Protection::Attached, REGULAR_TEST_BAR_NS),
            Protection::Attached
        );
    }

    /// Crypto is already PostFill at every hour and has no session. A rule that
    /// quietly changed its behaviour would be a regression wearing a feature's
    /// clothes.
    #[test]
    fn crypto_is_post_fill_at_every_hour() {
        for ts in [EXTENDED_TEST_BAR_NS, REGULAR_TEST_BAR_NS] {
            assert_eq!(
                entry_protection(Protection::PostFill, ts),
                Protection::PostFill
            );
        }
    }

    /// **Sizing is an asset-class rule, not a session one.** An out-of-hours
    /// equity entry still floors to whole shares: Alpaca supports fractional
    /// equity only as a market order, so a fractional position could carry
    /// neither a bracket leg nor the standalone stop PostFill places. Reading
    /// the per-bar shape here sized this entry at 2083.33333333 shares, and the
    /// parity golden caught it.
    #[test]
    fn an_out_of_hours_equity_entry_still_floors_to_whole_shares() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            None,
            Protection::Attached,
            EXTENDED_TEST_BAR_NS,
        );
        let OrderAction::Enter {
            qty, protection, ..
        } = action
        else {
            panic!("expected Enter")
        };
        assert_eq!(qty, d("2083"), "whole shares, never fractional");
        assert_eq!(protection, Protection::PostFill, "but the PostFill shape");
    }

    #[tokio::test]
    async fn enter_maps_to_a_bracket_with_stop_and_take_profit() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        let mut sink = RecordingSink::default();
        sink.submit(action.clone()).await;

        assert_eq!(
            action,
            OrderAction::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                qty: d("2083"),
                stop_price: d("11.4"),
                protection: Protection::Attached,
                take_profit_price: Some(d("14.4")),
            }
        );
        assert_eq!(sink.actions, vec![action]);
    }

    /// The live defect: `soxs-intraday-mean-reversion` failed 47 consecutive
    /// entries over two days with Alpaca 42210000, "sub-penny increment does
    /// not fulfill minimum pricing criteria", because `mark * (1 +/- pct)`
    /// carries full decimal precision and equity prices must land on the
    /// penny. Every equity bracket a bot placed was refused; nothing noticed
    /// because a failed submission is just a row.
    #[tokio::test]
    async fn an_equity_bracket_rounds_its_legs_to_the_penny() {
        let intent = Intent::Enter {
            symbol: "SOXS.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        // 46.454 * 1.06 = 49.24124, the shape Alpaca rejected.
        let action = intent_to_action(
            &intent,
            d("46.454"),
            d("100000"),
            Some(d("3")),
            Some(d("6")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter {
            stop_price,
            take_profit_price,
            ..
        } = action
        else {
            panic!("expected Enter")
        };
        assert_eq!(take_profit_price, Some(d("49.24")));
        assert_eq!(stop_price, d("45.06"));
    }

    /// D2: an ATR spec's entry carries the legs the interpreter resolved on
    /// this close, and the bracket the broker holds is priced from them — not
    /// from the spec's percents, which are only their outer bound. Otherwise
    /// the interpreter would evaluate one stop and the broker hold another.
    #[tokio::test]
    async fn an_atr_entry_prices_its_bracket_from_the_resolved_legs() {
        let intent = Intent::Enter {
            symbol: "SOXL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: spec_engine::ExitOverride {
                stop_loss_pct: Some(d("2")),
                take_profit_pct: Some(d("4")),
                trailing_stop_pct: None,
            },
        };
        let action = intent_to_action(
            &intent,
            d("50"),
            d("100000"),
            Some(d("5")),
            Some(d("10")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter {
            stop_price,
            take_profit_price,
            ..
        } = action
        else {
            panic!("expected Enter")
        };
        assert_eq!(stop_price, d("49.00"));
        assert_eq!(take_profit_price, Some(d("52.00")));
    }

    /// A short's resolved legs keep the short geometry: stop above, target
    /// below. A leg the entry did not resolve stays at the spec's percent.
    #[tokio::test]
    async fn an_atr_short_entry_keeps_the_short_geometry() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Short,
            target_fraction: d("0.25"),
            exit_override: spec_engine::ExitOverride {
                stop_loss_pct: Some(d("2")),
                ..Default::default()
            },
        };
        let action = intent_to_action(
            &intent,
            d("50"),
            d("100000"),
            Some(d("5")),
            Some(d("10")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter {
            stop_price,
            take_profit_price,
            ..
        } = action
        else {
            panic!("expected Enter")
        };
        assert_eq!(stop_price, d("51.00"));
        assert_eq!(take_profit_price, Some(d("45.00")));
    }

    /// Crypto is NOT rounded to the penny. Alpaca accepts fine precision on
    /// crypto and a sub-dollar pair would lose real resolution — the tick rule
    /// being fixed here is an equity rule, so it applies to the equity shape
    /// only.
    #[tokio::test]
    async fn a_crypto_entry_keeps_its_full_precision_level() {
        let intent = Intent::Enter {
            symbol: "BTC-USD.X".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("46.454"),
            d("100000"),
            Some(d("3")),
            None,
            Protection::PostFill,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter { stop_price, .. } = action else {
            panic!("expected Enter")
        };
        assert_eq!(stop_price, d("45.06038"));
    }

    #[tokio::test]
    async fn enter_with_no_take_profit_configured_omits_the_take_profit_leg() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        assert_eq!(
            action,
            OrderAction::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                qty: d("2083"),
                stop_price: d("11.4"),
                protection: Protection::Attached,
                take_profit_price: None,
            }
        );
    }

    #[tokio::test]
    async fn short_enter_carries_side_short_through_to_the_action() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Short,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        // Short geometry is inverted relative to long: stop sits ABOVE mark
        // (12 * 1.05 = 12.6), target sits BELOW mark (12 * 0.80 = 9.6) — see
        // spec-engine's exit.rs (`stop_adds = Side::Short`, `target_adds =
        // Side::Long`).
        assert_eq!(
            action,
            OrderAction::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Short,
                qty: d("2083"),
                stop_price: d("12.6"),
                protection: Protection::Attached,
                take_profit_price: Some(d("9.6")),
            }
        );
    }

    #[tokio::test]
    async fn short_enter_bracket_satisfies_core_api_risk_gate_take_profit_below_stop() {
        // Regression guard for the cross-slice seam: core-api's
        // `bracket_legs` (services/core-api/src/risk/validate.rs) rejects a
        // `sell` bracket unless take_profit < stop. If sink.rs ever
        // regresses to long geometry for a short Enter, this must fail.
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Short,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        match action {
            OrderAction::Enter {
                stop_price,
                take_profit_price,
                ..
            } => {
                let tp = take_profit_price.expect("short enter must carry a take-profit leg");
                assert!(
                    tp < stop_price,
                    "short bracket must have take_profit ({tp}) < stop ({stop_price}) to pass core-api's bracket_legs gate"
                );
            }
            other => panic!("expected OrderAction::Enter, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn long_enter_bracket_satisfies_core_api_risk_gate_take_profit_above_stop() {
        // Mirror guard for long: core-api's `bracket_legs` requires
        // take_profit > stop for a `buy` bracket.
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        match action {
            OrderAction::Enter {
                stop_price,
                take_profit_price,
                ..
            } => {
                let tp = take_profit_price.expect("long enter must carry a take-profit leg");
                assert!(
                    tp > stop_price,
                    "long bracket must have take_profit ({tp}) > stop ({stop_price}) to pass core-api's bracket_legs gate"
                );
            }
            other => panic!("expected OrderAction::Enter, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn buy_maps_to_a_plain_notional_buy() {
        let intent = Intent::Buy {
            symbol: "BTC-USD.X".to_string(),
            notional: d("100"),
        };
        let action = intent_to_action(
            &intent,
            d("50000"),
            d("100000"),
            None,
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        assert_eq!(
            action,
            OrderAction::Buy {
                symbol: "BTC-USD.X".to_string(),
                notional: d("100"),
            }
        );
    }

    #[tokio::test]
    async fn exit_maps_to_a_close_by_symbol() {
        let intent = Intent::Exit {
            symbol: "AAPL.US".to_string(),
            reason: ExitReason::StopLoss,
        };
        let action = intent_to_action(
            &intent,
            d("11.4"),
            d("100000"),
            Some(d("5")),
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        assert_eq!(
            action,
            OrderAction::Exit {
                symbol: "AAPL.US".to_string(),
                protection: Protection::Attached,
            }
        );
    }

    #[tokio::test]
    async fn halt_carries_its_reason() {
        let intent = Intent::Halt {
            reason: HaltReason::DailyLossKill,
        };
        let action = intent_to_action(
            &intent,
            d("100"),
            d("40000"),
            Some(d("5")),
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        assert_eq!(
            action,
            OrderAction::Halt {
                reason: HaltReason::DailyLossKill,
            }
        );
    }

    #[test]
    fn build_enter_body_with_take_profit_uses_bracket_class() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("2083"), // SHARES -- the dollars->shares conversion is
            d("11.4"), // `intent_to_action`'s job, not this builder's.
            Some(d("14.4")),
            Protection::Attached,
            "",
            None,
        );
        assert_eq!(body["order_class"], "bracket");
        assert_eq!(body["take_profit"]["limit_price"], "14.4");
        assert_eq!(body["stop_loss"]["stop_price"], "11.4");
        // Whole shares, not a dollar amount: a fractional order cannot carry
        // the bracket this very test asserts.
        assert_eq!(body["qty"], "2083");
        assert!(body.get("notional").is_none());
        assert_eq!(body["side"], "buy");
    }

    #[test]
    fn build_enter_body_without_take_profit_uses_oto_class_stop_only() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "",
            None,
        );
        assert_eq!(body["order_class"], "oto");
        assert!(body.get("take_profit").is_none());
        assert_eq!(body["stop_loss"]["stop_price"], "11.4");
    }

    #[test]
    fn build_enter_body_short_side_opens_with_a_sell() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Short,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "",
            None,
        );
        assert_eq!(body["side"], "sell");
    }

    #[test]
    fn build_enter_body_long_side_opens_with_a_buy() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "",
            None,
        );
        assert_eq!(body["side"], "buy");
    }

    #[test]
    fn build_enter_body_with_a_strategy_id_tags_the_body() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "btc-reversion-v1",
            None,
        );
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
    }

    #[test]
    fn build_enter_body_with_an_empty_strategy_id_omits_the_field() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "",
            None,
        );
        assert!(
            body.get("strategy_id").is_none(),
            "empty strategy_id must be omitted, not sent as \"\""
        );
    }

    /// Entries size in WHOLE shares, floored — not dollars.
    ///
    /// A notional order is fractional, and Alpaca refuses a bracket on a
    /// fractional order, so a dollar-sized entry could carry no broker-held
    /// stop at all (principle #6). Floored rather than rounded:
    /// `max_gross_exposure` is a cap, so overshooting the requested fraction is
    /// the one direction that is never safe.
    #[test]
    fn an_entry_sizes_in_whole_shares_floored_never_rounded_up() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
            exit_override: Default::default(),
        };
        // 0.25 * 100_000 = 25_000 dollars; at 12 a share that is 2083.33 shares.
        let action = intent_to_action(
            &intent,
            d("12"),
            d("100000"),
            Some(d("5")),
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        match action {
            OrderAction::Enter { qty, .. } => assert_eq!(
                qty,
                d("2083"),
                "2083.33 shares must floor to 2083, never round to 2084"
            ),
            other => panic!("expected Enter, got {other:?}"),
        }
    }

    /// A target fraction worth less than one whole share floors to zero. The
    /// SINK must skip it rather than send a zero-quantity order — and it must
    /// say so, because an entry the spec asked for silently not happening is
    /// the backtest/live divergence principle #8 exists to prevent.
    #[tokio::test]
    async fn an_entry_worth_less_than_one_share_is_skipped_not_sent() {
        use crate::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CapturingClient {
            captured: Arc<Mutex<Vec<serde_json::Value>>>,
        }
        impl CoreApiClient for CapturingClient {
            async fn get_working_orders(
                &self,
                _strategy_id: &str,
            ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
                Ok(Vec::new())
            }
            async fn cancel_working_order(
                &self,
                _strategy_id: &str,
                _client_order_id: &str,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(
                &self,
                _: &str,
                _cancel_resting: bool,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn cancel_orders(&self, _: &str) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
                Ok(vec![])
            }
            async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
                Ok(EquitySnapshot {
                    equity: d("0"),
                    last_equity: d("0"),
                })
            }
        }

        // A $100 account at 1% of a $600 share: 0.16 shares -> floors to 0.
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.01"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("600"),
            d("100"),
            Some(d("5")),
            None,
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        assert!(
            matches!(&action, OrderAction::Enter { qty, .. } if qty.is_zero()),
            "precondition: this sizing must floor to zero"
        );

        let client = CapturingClient::default();
        let captured = client.captured.clone();
        let mut sink = HttpOrderSink::new(client, "s".to_string(), Some(1));
        sink.submit(action).await;

        assert!(
            captured.lock().unwrap().is_empty(),
            "a zero-share entry must never reach the order path"
        );
    }

    /// R-BL8, found live: Alpaca refuses a notional with more than 2 decimal
    /// places, and `equity * target_fraction` produces one almost every time —
    /// a real account equity is not a round number. Before this, every bot
    /// entry was rejected at the broker with
    /// `42210000 "notional value must be limited to 2 decimal places"`.
    #[test]
    fn a_notional_is_truncated_to_two_decimals_for_the_wire() {
        // Entries no longer carry a notional at all -- they are whole-share
        // qty now -- so this rule lives on with DCA's `Buy`, which is a simple
        // order and therefore still sized in dollars. The value is the exact
        // shape that failed live: equity 103508.771929824 at 0.02%.
        let buy = build_buy_body_tagged(
            "BTC-USD.X",
            d("103508.771929824") * d("0.0002"),
            "s",
            Some(1),
        );
        assert_eq!(
            buy["notional"], "20.70",
            "more than 2 decimals is refused by the broker outright"
        );

        let buy2 = build_buy_body_tagged("BTC-USD.X", d("33.333333"), "s", Some(1));
        assert_eq!(buy2["notional"], "33.33");
    }

    /// TRUNCATED, never rounded up. Rounding would push the order marginally
    /// past the exposure `target_fraction` asked for; `max_gross_exposure` is a
    /// cap, so erring under it is the only safe direction.
    #[test]
    fn a_notional_is_truncated_not_rounded_up() {
        let buy = build_buy_body_tagged("X", d("10.999"), "s", None);
        assert_eq!(
            buy["notional"], "10.99",
            "10.999 must not become 11.00 -- that would over-spend the target fraction"
        );
    }

    /// An already-clean notional keeps its VALUE, and every notional leaves at
    /// exactly 2 decimal places — `25000` goes out as `25000.00`. That scale
    /// normalization is cosmetic on the wire (Alpaca's rule is "no MORE than 2
    /// decimals") and is asserted here so the shape change is deliberate rather
    /// than discovered later in a diff of broker payloads.
    #[test]
    fn an_exact_notional_keeps_its_value_and_leaves_at_two_decimal_places() {
        assert_eq!(notional_for_wire(d("25000")).to_string(), "25000.00");
        assert_eq!(notional_for_wire(d("20.70")).to_string(), "20.70");
        assert_eq!(notional_for_wire(d("25000")), d("25000"), "value unchanged");
    }

    /// R-BL5: a registry-mode bot tags BOTH id and version, so the leaderboard
    /// can tell two versions of one strategy apart.
    #[test]
    fn build_enter_body_with_a_version_tags_both_id_and_version() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "btc-reversion-v1",
            Some(3),
        );
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
        assert_eq!(body["strategy_version"], 3);
    }

    /// File mode carries the id ALONE. `(id, NULL)` is the legitimate
    /// "attributed to a strategy, version unrecorded" bucket, and it must never
    /// be filled in as version 1.
    #[test]
    fn build_enter_body_without_a_version_omits_it_entirely() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "btc-reversion-v1",
            None,
        );
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
        assert!(
            body.get("strategy_version").is_none(),
            "an unrecorded version must be absent, not defaulted"
        );
    }

    /// No id means no version either. core-api rejects a `strategy_version`
    /// with no `strategy_id` with 400, so emitting one would turn every order
    /// from a misconfigured bot into a boundary rejection.
    #[test]
    fn an_empty_strategy_id_suppresses_the_version_too() {
        let enter = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("25000"),
            d("11.4"),
            None,
            Protection::Attached,
            "",
            Some(3),
        );
        assert!(enter.get("strategy_id").is_none());
        assert!(
            enter.get("strategy_version").is_none(),
            "a version with no id is an orphan core-api rejects at the boundary"
        );

        let buy = build_buy_body_tagged("BTC-USD.X", d("100"), "", Some(3));
        assert!(buy.get("strategy_id").is_none());
        assert!(buy.get("strategy_version").is_none());
    }

    #[test]
    fn build_buy_body_with_a_version_tags_both_id_and_version() {
        let body = build_buy_body_tagged("BTC-USD.X", d("100"), "btc-reversion-v1", Some(7));
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
        assert_eq!(body["strategy_version"], 7);
    }

    #[test]
    fn build_buy_body_with_a_strategy_id_tags_the_body() {
        let body = build_buy_body_tagged("BTC-USD.X", d("100"), "btc-reversion-v1", None);
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
    }

    #[test]
    fn build_buy_body_with_an_empty_strategy_id_omits_the_field() {
        let body = build_buy_body_tagged("BTC-USD.X", d("100"), "", None);
        assert!(
            body.get("strategy_id").is_none(),
            "empty strategy_id must be omitted, not sent as \"\""
        );
    }

    #[tokio::test]
    async fn http_order_sink_tags_a_submitted_enter_with_its_configured_strategy_id() {
        use crate::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CapturingClient {
            captured: Arc<Mutex<Vec<serde_json::Value>>>,
        }

        #[allow(async_fn_in_trait)]
        impl CoreApiClient for CapturingClient {
            async fn get_working_orders(
                &self,
                _strategy_id: &str,
            ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
                Ok(Vec::new())
            }
            async fn cancel_working_order(
                &self,
                _strategy_id: &str,
                _client_order_id: &str,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(
                &self,
                _instrument_id: &str,
                _cancel_resting: bool,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
                Ok(vec![])
            }
            async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
                Ok(EquitySnapshot {
                    equity: d("0"),
                    last_equity: d("0"),
                })
            }
        }

        let client = CapturingClient::default();
        let captured = client.captured.clone();
        let mut sink = HttpOrderSink::new(client, "btc-reversion-v1".to_string(), Some(3));

        sink.submit(OrderAction::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            qty: d("2083"),
            stop_price: d("11.4"),
            protection: Protection::Attached,
            take_profit_price: None,
        })
        .await;

        let bodies = captured.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert_eq!(bodies[0]["strategy_id"], "btc-reversion-v1");
    }

    #[tokio::test]
    async fn http_order_sink_omits_strategy_id_when_configured_empty() {
        use crate::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
        use std::sync::{Arc, Mutex};

        #[derive(Clone, Default)]
        struct CapturingClient {
            captured: Arc<Mutex<Vec<serde_json::Value>>>,
        }

        #[allow(async_fn_in_trait)]
        impl CoreApiClient for CapturingClient {
            async fn get_working_orders(
                &self,
                _strategy_id: &str,
            ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
                Ok(Vec::new())
            }
            async fn cancel_working_order(
                &self,
                _strategy_id: &str,
                _client_order_id: &str,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(
                &self,
                _instrument_id: &str,
                _cancel_resting: bool,
            ) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn cancel_orders(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
                Ok(())
            }
            async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
                Ok(vec![])
            }
            async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
                Ok(EquitySnapshot {
                    equity: d("0"),
                    last_equity: d("0"),
                })
            }
        }

        let client = CapturingClient::default();
        let captured = client.captured.clone();
        let mut sink = HttpOrderSink::new(client, String::new(), None);

        sink.submit(OrderAction::Buy {
            symbol: "BTC-USD.X".to_string(),
            notional: d("100"),
        })
        .await;

        let bodies = captured.lock().unwrap();
        assert_eq!(bodies.len(), 1);
        assert!(
            bodies[0].get("strategy_id").is_none(),
            "empty strategy_id must be omitted, not sent as \"\""
        );
    }
}

#[cfg(test)]
mod crypto_tests {
    use super::*;
    use spec_engine::Side;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// A crypto entry keeps its FRACTION. Flooring to whole units — which is
    /// what the equity path must do — turns a 0.16 BTC entry into zero, and the
    /// sink would then skip every crypto trade the spec ever asked for. That
    /// failure is silent apart from one warn line, which is exactly why it is
    /// pinned here.
    #[test]
    fn a_crypto_entry_keeps_its_fractional_quantity() {
        let intent = Intent::Enter {
            symbol: "BTC-USD.X".to_string(),
            side: Side::Long,
            target_fraction: d("0.1"),
            exit_override: Default::default(),
        };
        // 100_000 * 0.1 / 60_000 = 0.1666...
        let action = intent_to_action(
            &intent,
            d("60000"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::PostFill,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter { qty, .. } = &action else {
            panic!("expected Enter");
        };
        assert_eq!(*qty, d("0.16666666"), "8dp, truncated (never rounded up)");
        assert!(
            *qty > Decimal::ZERO,
            "the equity path would floor this to 0"
        );
    }

    /// The same intent under the equity rule floors to whole shares, because a
    /// fractional order cannot carry a bracket. Both rules live in one function,
    /// so this pins that they stay distinguishable.
    #[test]
    fn the_same_sizing_floors_to_whole_shares_under_an_attached_bracket() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.1"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("60000"),
            d("100000"),
            Some(d("5")),
            Some(d("20")),
            Protection::Attached,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter { qty, .. } = &action else {
            panic!("expected Enter");
        };
        assert_eq!(
            *qty,
            Decimal::ZERO,
            "0.1666 shares floors to 0 and is skipped"
        );
    }

    /// The crypto body is a SIMPLE order carrying the stop as metadata. Every
    /// assertion here corresponds to a rejection measured against paper during
    /// R-BL8: an `order_class` is refused for crypto outright, a `stop_loss`
    /// leg promotes the order to one, and `day` is rejected on a crypto close.
    #[test]
    fn a_crypto_entry_body_is_simple_and_carries_the_stop_as_metadata() {
        let body = build_enter_body_tagged(
            "BTC-USD.X",
            Side::Long,
            d("0.16666666"),
            d("57000"),
            Some(d("72000")),
            Protection::PostFill,
            "btc-reversion-v1",
            Some(3),
        );

        assert_eq!(body["instrument_id"], "BTC-USD.X");
        assert_eq!(body["side"], "buy");
        assert_eq!(body["order_type"], "market");
        assert_eq!(body["qty"], "0.16666666");
        assert_eq!(
            body["time_in_force"], "gtc",
            "a crypto close is rejected with `day`"
        );
        assert_eq!(
            body["protective_stop_px"], "57000",
            "the level core-api turns into a stop_limit once this fills"
        );
        assert!(
            body.get("order_class").is_none(),
            "any order_class is refused for crypto (`not allowed for advanced order_class`)"
        );
        assert!(
            body.get("stop_loss").is_none(),
            "a stop_loss leg would promote this to an advanced order class"
        );
        assert!(
            body.get("take_profit").is_none(),
            "no OCO on crypto: a resting TP and a resting stop would not cancel each other"
        );
        // Attribution still travels, or the leaderboard loses the trade.
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
        assert_eq!(body["strategy_version"], 3);
    }

    /// The equity body is unchanged by all of this — the attached bracket is
    /// still the shape whenever the broker permits it.
    #[test]
    fn the_equity_body_still_carries_attached_bracket_legs() {
        let body = build_enter_body_tagged(
            "AAPL.US",
            Side::Long,
            d("2083"),
            d("11.4"),
            Some(d("14.4")),
            Protection::Attached,
            "",
            None,
        );
        assert_eq!(body["order_class"], "bracket");
        assert_eq!(body["stop_loss"]["stop_price"], "11.4");
        assert_eq!(body["take_profit"]["limit_price"], "14.4");
        assert_eq!(body["time_in_force"], "day");
        assert!(
            body.get("protective_stop_px").is_none(),
            "an attached bracket needs no post-fill placement"
        );
    }

    /// A SHORT crypto entry inverts the stop, and the level survives into the
    /// metadata unchanged. This pins the BODY bot-runtime builds, not an
    /// accepted order: crypto cannot be short, and core-api refuses
    /// `protective_stop_px` on any crypto sell with a 400 (F-18), so this
    /// entry never reaches the broker. agent-runner (#101) keeps crypto
    /// short specs from being authored in the first place.
    #[test]
    fn a_short_crypto_entry_carries_the_inverted_stop() {
        let intent = Intent::Enter {
            symbol: "BTC-USD.X".to_string(),
            side: Side::Short,
            target_fraction: d("0.1"),
            exit_override: Default::default(),
        };
        let action = intent_to_action(
            &intent,
            d("60000"),
            d("100000"),
            Some(d("5")),
            None,
            Protection::PostFill,
            REGULAR_TEST_BAR_NS,
        );
        let OrderAction::Enter { stop_price, .. } = &action else {
            panic!("expected Enter");
        };
        assert_eq!(*stop_price, d("63000.00"), "short stop sits ABOVE the mark");

        let body = build_enter_body_tagged(
            "BTC-USD.X",
            Side::Short,
            d("0.16666666"),
            *stop_price,
            None,
            Protection::PostFill,
            "s",
            None,
        );
        assert_eq!(body["side"], "sell");
        assert_eq!(body["protective_stop_px"], "63000.00");
    }
}

#[cfg(test)]
mod exit_order_tests {
    use super::*;
    use crate::core_api_client::{CoreApiClient, CoreApiError, EquitySnapshot};
    use std::sync::{Arc, Mutex};

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    /// Records the ORDER of the broker calls an exit makes, and can fail either
    /// one independently.
    #[derive(Clone)]
    struct CallLog {
        calls: Arc<Mutex<Vec<&'static str>>>,
        cancel_fails: bool,
    }

    impl CallLog {
        fn new(cancel_fails: bool) -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                cancel_fails,
            }
        }
        fn seen(&self) -> Vec<&'static str> {
            self.calls.lock().unwrap().clone()
        }
    }

    impl CoreApiClient for CallLog {
        async fn get_working_orders(
            &self,
            _strategy_id: &str,
        ) -> Result<Vec<crate::core_api_client::OwnWorkingOrder>, CoreApiError> {
            Ok(Vec::new())
        }
        async fn cancel_working_order(
            &self,
            strategy_id: &str,
            client_order_id: &str,
        ) -> Result<(), CoreApiError> {
            let call: &'static str = match (strategy_id, client_order_id) {
                ("s", "capy-a") => "cancel_working s capy-a",
                ("s", "capy-b") => "cancel_working s capy-b",
                _ => "cancel_working other",
            };
            self.calls.lock().unwrap().push(call);
            if self.cancel_fails {
                return Err(CoreApiError::Status(500, "boom".to_string()));
            }
            Ok(())
        }
        async fn submit_order(&self, _: &serde_json::Value) -> Result<(), CoreApiError> {
            self.calls.lock().unwrap().push("submit");
            Ok(())
        }
        async fn close_position(&self, _: &str, cancel_resting: bool) -> Result<(), CoreApiError> {
            self.calls.lock().unwrap().push(if cancel_resting {
                "close+cancel_resting"
            } else {
                "close"
            });
            // `cancel_fails` now models core-api REFUSING the close because
            // its own pre-close cancel failed (#168): the cancel and the close
            // are one request, so they can only fail together.
            if cancel_resting && self.cancel_fails {
                return Err(CoreApiError::Status(
                    502,
                    "pre-close cancel failed, position left protected".to_string(),
                ));
            }
            Ok(())
        }
        async fn cancel_orders(&self, _: &str) -> Result<(), CoreApiError> {
            self.calls.lock().unwrap().push("cancel");
            if self.cancel_fails {
                return Err(CoreApiError::Status(500, "boom".to_string()));
            }
            Ok(())
        }
        async fn get_positions(&self) -> Result<Vec<spec_engine::Position>, CoreApiError> {
            Ok(vec![])
        }
        async fn get_equity(&self) -> Result<EquitySnapshot, CoreApiError> {
            Ok(EquitySnapshot {
                equity: d("0"),
                last_equity: d("0"),
            })
        }
    }

    async fn exit_calls(protection: Protection, cancel_fails: bool) -> Vec<&'static str> {
        let client = CallLog::new(cancel_fails);
        let mut sink = HttpOrderSink::new(client.clone(), "s".to_string(), None);
        sink.submit(OrderAction::Exit {
            symbol: "BTC-USD.X".to_string(),
            protection,
        })
        .await;
        client.seen()
    }

    /// #154 review: a stale entry is cancelled by id, under this sink's own
    /// strategy id, one call per order -- and a failed cancel does not stop the
    /// next (the interpreter retries on the next bar the entry still works).
    #[tokio::test]
    async fn a_cancel_entry_cancels_each_own_order_by_id() {
        for fails in [false, true] {
            let client = CallLog::new(fails);
            let mut sink = HttpOrderSink::new(client.clone(), "s".to_string(), None);
            sink.submit(OrderAction::CancelEntry {
                symbol: "BTC-USD.X".to_string(),
                client_order_ids: vec!["capy-a".into(), "capy-b".into()],
            })
            .await;
            assert_eq!(
                client.seen(),
                ["cancel_working s capy-a", "cancel_working s capy-b"],
                "cancel_fails={fails}"
            );
        }
    }

    /// R-BL10 still holds -- a crypto exit MUST cancel before it closes,
    /// because a resting crypto stop_limit reserves the whole position
    /// (measured live 2026-08-04, `qty_available` drops to 0) so a close that
    /// sells `min(ledger, qty_available)` = 0 does nothing. What changed
    /// (#168) is WHERE that ordering is enforced.
    ///
    /// It used to be two calls from here. Only the second took the instrument
    /// lock, so between them the lock was free, the protection row had just
    /// been re-armed and the balance had just been released -- and the sweep
    /// took an epoch in that window on 2026-09-16 08:01 ET, tried to arm a
    /// position that was deliberately mid-close, and raised the run's only
    /// alarm over it. Worse than the false alarm: had the sweep won the race
    /// it would have RESTED a stop, re-reserving the balance so this close
    /// found nothing to sell.
    ///
    /// So the cancel moved server-side, inside the lock `close_position`
    /// already holds. One call, no window.
    #[tokio::test]
    async fn a_crypto_exit_is_one_locked_call_that_cancels_first() {
        assert_eq!(
            exit_calls(Protection::PostFill, false).await,
            ["close+cancel_resting"],
            "a separate cancel call re-opens the #168 window for the sweep"
        );
    }

    /// An equity exit issues the close and NOTHING ELSE.
    ///
    /// It used to cancel afterwards, on the belief that an attached bracket
    /// leaves the position unreserved and so needed sweeping up separately.
    /// Both halves of that were wrong: the resting sell legs take
    /// `qty_available` to 0 (measured live 2026-08-20 — `SOXL` qty 9,
    /// qty_available 0), `close_position` therefore cancels them itself, and
    /// the trailing cancel then RACED the close — killing it one second after
    /// submission, three times in one session, leaving the shares held and the
    /// stop gone.
    #[tokio::test]
    async fn an_equity_exit_closes_and_does_not_cancel_afterwards() {
        assert_eq!(
            exit_calls(Protection::Attached, false).await,
            ["close"],
            "a cancel after the close races it and can kill the exit"
        );
    }

    /// The "a failed cancel must not close" rule did not go away with #168 --
    /// it moved to the only place that can still enforce it. core-api refuses
    /// the whole request when its pre-close cancel fails, leaving the stop
    /// resting and the position protected, and the bot's job is simply not to
    /// improvise: ONE call, no fallback to the old two-call shape, and no
    /// retry (the next bar re-decides).
    ///
    /// The server side of this bargain is asserted in core-api's
    /// `submit_http_it.rs`; this is the half that lives here.
    #[tokio::test]
    async fn a_refused_crypto_exit_makes_exactly_one_call_and_does_not_improvise() {
        assert_eq!(
            exit_calls(Protection::PostFill, true).await,
            ["close+cancel_resting"],
            "a refused exit must not fall back to cancelling separately"
        );
    }

    /// A cancel failure cannot affect the equity path any more, because that
    /// path no longer issues one. Kept as a regression guard: reintroduce a
    /// trailing cancel and this fails.
    #[tokio::test]
    async fn an_equity_exit_makes_no_cancel_call_even_when_cancels_would_fail() {
        assert_eq!(exit_calls(Protection::Attached, true).await, ["close"]);
    }
}
