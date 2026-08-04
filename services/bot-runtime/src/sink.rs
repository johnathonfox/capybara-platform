//! Translate spec-engine's abstract `Intent`s into broker-side order actions
//! (principle #6: every directional `Enter` gets a broker-held bracket/oto —
//! never an in-memory "mental stop"). `OrderSink` is generic so a dry-run
//! `RecordingSink` (tests, the Task 9 parity test) and the live
//! `HttpOrderSink` share one call surface.

use rust_decimal::Decimal;
use serde_json::json;

use spec_engine::{HaltReason, Intent, Side};

use crate::core_api_client::CoreApiClient;

#[derive(Debug, Clone, PartialEq)]
pub enum OrderAction {
    Enter {
        symbol: String,
        side: Side,
        /// WHOLE shares, not a notional amount.
        ///
        /// Alpaca refuses a bracket on a fractional order (`fractional orders
        /// must be simple`), and a notional order is fractional by definition —
        /// so a notional entry can carry no broker-held protection, which
        /// principle #6 requires. Whole-share `qty` + an attached bracket is
        /// the one combination Alpaca accepts with both legs, verified against
        /// paper on 2026-08-04. Sizing therefore floors to whole shares; see
        /// [`intent_to_action`].
        qty: Decimal,
        stop_price: Decimal,
        take_profit_price: Option<Decimal>,
    },
    Buy {
        symbol: String,
        notional: Decimal,
    },
    Exit {
        symbol: String,
    },
    Halt {
        reason: HaltReason,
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
) -> OrderAction {
    match intent {
        Intent::Enter {
            symbol,
            side,
            target_fraction,
        } => {
            debug_assert!(
                stop_loss_pct.is_some(),
                "a signal_based Enter must carry a stop_loss_pct (principle #6); DCA never emits Enter"
            );
            // WHOLE shares. `equity * target_fraction` is a dollar amount, and
            // a dollar (notional) order is fractional, which Alpaca will not
            // let carry a bracket -- so the entry would have no broker-held
            // stop, which principle #6 forbids. Floored, never rounded up:
            // `max_gross_exposure` is a cap, so overshooting the requested
            // fraction is the one direction that is never safe.
            //
            // A fraction worth less than one share floors to zero; the sink
            // logs and skips that rather than sending a zero-quantity order.
            let qty = if mark.is_zero() {
                // Never divide by a zero mark. A bar cannot legitimately close
                // at zero, so this is a corrupt-input backstop, and zero shares
                // is the safe answer -- the sink skips it.
                Decimal::ZERO
            } else {
                (equity * *target_fraction / mark).floor()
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
            OrderAction::Enter {
                symbol: symbol.clone(),
                side: *side,
                qty,
                stop_price,
                take_profit_price,
            }
        }
        Intent::Buy { symbol, notional } => OrderAction::Buy {
            symbol: symbol.clone(),
            notional: *notional,
        },
        Intent::Exit { symbol, .. } => OrderAction::Exit {
            symbol: symbol.clone(),
        },
        Intent::Halt { reason } => OrderAction::Halt { reason: *reason },
    }
}

/// Internal trait: only this crate's own `driver.rs`/tests implement or
/// consume it, and it never crosses a crate boundary as a `dyn` object, so
/// the `async_fn_in_trait` lint's caller-specified auto-trait-bound concerns
/// don't apply here (same precedent as `CoreApiClient`).
#[allow(async_fn_in_trait)]
pub trait OrderSink {
    async fn submit(&mut self, action: OrderAction);
}

/// Dry-run sink: collects every submitted action instead of calling out.
/// Used by unit tests and the Task 9 parity test.
#[derive(Debug, Default)]
pub struct RecordingSink {
    pub actions: Vec<OrderAction>,
}

impl OrderSink for RecordingSink {
    async fn submit(&mut self, action: OrderAction) {
        self.actions.push(action);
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
        // WHOLE shares, not notional: Alpaca refuses a bracket on a fractional
        // order, so a notional entry could carry no broker-held stop.
        "qty": qty.to_string(),
        "time_in_force": "day",
        "stop_loss": { "stop_price": stop_price.to_string() },
    });
    match take_profit_price {
        Some(tp) => {
            body["order_class"] = json!("bracket");
            body["take_profit"] = json!({ "limit_price": tp.to_string() });
        }
        None => {
            body["order_class"] = json!("oto");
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
    async fn submit(&mut self, action: OrderAction) {
        match action {
            OrderAction::Enter {
                symbol,
                side,
                qty,
                stop_price,
                take_profit_price,
            } => {
                // A target fraction worth less than one whole share floors to
                // zero. Skip it loudly: a zero-quantity order is rejected by
                // the broker anyway, and silently dropping an entry the spec
                // asked for is precisely the kind of quiet divergence between
                // backtest and live that principle #8 exists to prevent.
                if qty <= Decimal::ZERO {
                    tracing::warn!(
                        symbol,
                        "entry skipped: target fraction is worth less than one whole share"
                    );
                    metrics::counter!("bot_entry_below_one_share_total").increment(1);
                    return;
                }
                let body = build_enter_body_tagged(
                    &symbol,
                    side,
                    qty,
                    stop_price,
                    take_profit_price,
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
            OrderAction::Exit { symbol } => {
                if let Err(e) = self.client.close_position(&symbol).await {
                    tracing::error!(error = %e, symbol, "exit close failed");
                    metrics::counter!("bot_order_close_errors_total").increment(1);
                }
                // Cancel ONLY this symbol's resting bracket, so its
                // protective legs don't later fire on a now-flat position —
                // symbol-scoped, never account-wide (coordinator-rejected
                // design would have canceled every other bot's/every manual
                // resting order on a shared paper account).
                if let Err(e) = self.client.cancel_orders(&symbol).await {
                    tracing::error!(error = %e, symbol, "post-exit cancel_orders failed");
                    metrics::counter!("bot_order_cancel_errors_total").increment(1);
                }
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

    #[tokio::test]
    async fn enter_maps_to_a_bracket_with_stop_and_take_profit() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
        };
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), Some(d("20")));
        let mut sink = RecordingSink::default();
        sink.submit(action.clone()).await;

        assert_eq!(
            action,
            OrderAction::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                qty: d("2083"),
                stop_price: d("11.4"),
                take_profit_price: Some(d("14.4")),
            }
        );
        assert_eq!(sink.actions, vec![action]);
    }

    #[tokio::test]
    async fn enter_with_no_take_profit_configured_omits_the_take_profit_leg() {
        let intent = Intent::Enter {
            symbol: "AAPL.US".to_string(),
            side: Side::Long,
            target_fraction: d("0.25"),
        };
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), None);
        assert_eq!(
            action,
            OrderAction::Enter {
                symbol: "AAPL.US".to_string(),
                side: Side::Long,
                qty: d("2083"),
                stop_price: d("11.4"),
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
        };
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), Some(d("20")));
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
        };
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), Some(d("20")));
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
        };
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), Some(d("20")));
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
        let action = intent_to_action(&intent, d("50000"), d("100000"), None, None);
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
        let action = intent_to_action(&intent, d("11.4"), d("100000"), Some(d("5")), None);
        assert_eq!(
            action,
            OrderAction::Exit {
                symbol: "AAPL.US".to_string(),
            }
        );
    }

    #[tokio::test]
    async fn halt_carries_its_reason() {
        let intent = Intent::Halt {
            reason: HaltReason::DailyLossKill,
        };
        let action = intent_to_action(&intent, d("100"), d("40000"), Some(d("5")), None);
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
        let body =
            build_enter_body_tagged("AAPL.US", Side::Long, d("25000"), d("11.4"), None, "", None);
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
            "",
            None,
        );
        assert_eq!(body["side"], "sell");
    }

    #[test]
    fn build_enter_body_long_side_opens_with_a_buy() {
        let body =
            build_enter_body_tagged("AAPL.US", Side::Long, d("25000"), d("11.4"), None, "", None);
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
            "btc-reversion-v1",
            None,
        );
        assert_eq!(body["strategy_id"], "btc-reversion-v1");
    }

    #[test]
    fn build_enter_body_with_an_empty_strategy_id_omits_the_field() {
        let body =
            build_enter_body_tagged("AAPL.US", Side::Long, d("25000"), d("11.4"), None, "", None);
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
        };
        // 0.25 * 100_000 = 25_000 dollars; at 12 a share that is 2083.33 shares.
        let action = intent_to_action(&intent, d("12"), d("100000"), Some(d("5")), None);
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
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(&self, _: &str) -> Result<(), CoreApiError> {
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
        };
        let action = intent_to_action(&intent, d("600"), d("100"), Some(d("5")), None);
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
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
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
            async fn submit_order(&self, order: &serde_json::Value) -> Result<(), CoreApiError> {
                self.captured.lock().unwrap().push(order.clone());
                Ok(())
            }
            async fn close_position(&self, _instrument_id: &str) -> Result<(), CoreApiError> {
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
