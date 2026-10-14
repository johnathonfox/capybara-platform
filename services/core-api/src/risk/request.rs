//! The proposed order the risk engine validates. A serde DTO — order intake is
//! gateway → core-api over HTTP, not a Kafka topic — so money/qty arrive as
//! decimal strings (as from the web boundary) and are parsed into `rust_decimal`
//! inside the validators (never float).

use serde::{Deserialize, Serialize};

/// A bracket take-profit leg: a `limit` order at the profit target.
///
/// `Serialize` exists for the audit record only (`submit::db::RequestEcho`) —
/// see [`StopLoss`].
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct TakeProfit {
    pub limit_price: String,
}

/// A bracket stop-loss leg. `limit_price` is **optional**: `None` is a valid
/// plain-stop leg — a null here once crashed every plain-stop bracket
/// (LESSONS §2, f60e356), so it must never be a rejection or a panic.
///
/// `Serialize` exists for the audit record only (`submit::db::RequestEcho`):
/// the level a bracket's stop leg holds must be written down at submission,
/// because nothing else records it and it cannot be recovered later (F-7).
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
pub struct StopLoss {
    pub stop_price: String,
    #[serde(default)]
    pub limit_price: Option<String>,
}

/// A proposed order. Exactly one of `qty` / `notional` is set. `order_class`
/// defaults to simple (`""`); bracket/oco/otoco carry `take_profit`/`stop_loss`.
#[derive(Debug, Clone, Default, Deserialize)]
pub struct OrderRequest {
    pub instrument_id: String,
    pub side: String,
    pub order_type: String,
    #[serde(default)]
    pub order_class: String,
    #[serde(default)]
    pub qty: Option<String>,
    #[serde(default)]
    pub notional: Option<String>,
    #[serde(default)]
    pub limit_price: Option<String>,
    #[serde(default)]
    pub stop_price: Option<String>,
    #[serde(default)]
    pub take_profit: Option<TakeProfit>,
    #[serde(default)]
    pub stop_loss: Option<StopLoss>,
    #[serde(default)]
    pub time_in_force: String,
    /// Route this order to the pre-market / after-hours session.
    ///
    /// **Operator-requested, per order** (operator decision, 2026-08-16), and
    /// off unless explicitly set: extended-hours books are thin, so this is a
    /// deliberate act each time rather than a mode left switched on. Bots
    /// never set it — `submit::http` rejects it from a service principal,
    /// because the risk engine deliberately cannot see the caller.
    ///
    /// The broker constrains it: `limit` type with a limit price, and a
    /// `time_in_force` of `day` or `gtc`. `risk::validate` enforces those so a
    /// mistake names its own rule instead of arriving as a broker error.
    #[serde(default)]
    pub extended_hours: bool,
    /// Attribution: the strategy that produced this order (bot-runtime sets it
    /// to its configured id; manual orders omit it). Wire-settable metadata —
    /// it is persisted for the leaderboard's realized-P&L attribution and MUST
    /// NOT influence risk evaluation, sizing, or the order sent to the broker.
    #[serde(default)]
    pub strategy_id: Option<String>,
    /// The registry version of `strategy_id` that produced this order — R-BL5's
    /// active pointer supplies it. Nullable: rows predating this, and a
    /// file-mode bot boot, record `None`, and `(strategy_id, NULL)` is a
    /// legitimate attribution bucket meaning "attributed to a strategy, version
    /// unrecorded" — never silently folded into version 1. Wire-settable
    /// metadata: like `strategy_id` it MUST NOT influence risk evaluation,
    /// sizing, or the order sent to the broker. A `strategy_version` with no
    /// `strategy_id` is a caller bug — rejected at the boundary rather than
    /// stored as an orphan no attribution key could ever name.
    #[serde(default)]
    pub strategy_version: Option<i32>,
    /// The trade idea this order was loaded from (PLAN B8, DECISIONS 21), if
    /// any. Metadata like `strategy_id`: it MUST NOT influence risk
    /// evaluation, sizing, or the order sent to the broker. A malformed id is
    /// rejected at the boundary; a well-formed one is recorded, and the idea
    /// is marked `submitted` once the broker accepts the order.
    #[serde(default)]
    pub idea_id: Option<String>,
    /// The stop level this order wants protected AFTER it fills, as a decimal
    /// string (R-BL9). **Metadata, not an order leg** — deliberately not
    /// forwarded to the broker with the entry.
    ///
    /// It exists because Alpaca will not attach a bracket to a crypto order at
    /// all, and refuses a plain `stop` for crypto: the only broker-held crypto
    /// stop is a standalone `stop_limit` placed once the position exists. So the
    /// entry records the level, and core-api places the real order when the fill
    /// arrives.
    ///
    /// Manual orders set it too since PR #217: the ticket's "post-fill stop"
    /// sends it on a buy (or an equity sell, which protects a short), and
    /// `submit::http::protective_stop_refusal` refuses the shapes the fill
    /// trigger would act on wrongly (F-18). An EQUITY bot entry in regular hours
    /// leaves it unset (out of hours it cannot carry a bracket and uses this) —
    /// it carries a genuine attached bracket, which is strictly better because
    /// it is atomic with the entry and leaves no unprotected window. Core-api
    /// nonetheless RECORDS a level for those, read out of the bracket's own
    /// `stop_loss` leg (`submit::db::derive_protection`), because a position
    /// whose legs are later cancelled must still be findable by the sweep
    /// (`F-7`). That is a server-side derivation; nothing about the order sent
    /// to the broker changes.
    ///
    /// Wire-settable metadata: like `strategy_id` it MUST NOT influence risk
    /// evaluation, sizing, or the order sent to the broker.
    #[serde(default)]
    pub protective_stop_px: Option<String>,
    /// Caller-supplied idempotency key (optional). When present and
    /// well-formed it becomes this order's `client_order_id`, so a replayed
    /// submission is a no-op that returns `200 {"duplicate": true}` instead
    /// of placing a second live order. Validated in
    /// `submit::client_id::validate` — a malformed value is rejected, never
    /// normalized. Wire-settable metadata: like `strategy_id` it MUST NOT
    /// influence risk evaluation, sizing, or any economic field of the order
    /// sent to the broker. It is carried through as the broker's own
    /// `client_order_id`, which is the point — that is what makes a replay
    /// idempotent.
    #[serde(default)]
    pub client_order_id: Option<String>,
    /// Set by the caller when validating a generated bracket child leg; such
    /// legs bypass marketability/freshness (LESSONS §2). Server-side-only:
    /// never wire-settable — `skip_deserializing` means a `POST /orders` body
    /// can never set this to `true`, only server-constructed `OrderRequest`
    /// values (struct literals) can.
    #[serde(default, skip_deserializing)]
    pub is_bracket_child: bool,
    /// Set by the flatten-all admin handler when it synthesizes an emergency
    /// close — never meaningful on the public order-ticket path (both this and
    /// `is_bracket_child` are server-side-only bypass flags). When true,
    /// `evaluate` skips marketability/freshness/size caps; shape validation
    /// (`well_formed`/`bracket_legs`) still runs. Server-side-only: never
    /// wire-settable — `skip_deserializing` means a `POST /orders` body can
    /// never set this to `true`, only server-constructed `OrderRequest`
    /// values (struct literals) can.
    #[serde(default, skip_deserializing)]
    pub is_emergency: bool,
    /// Set only by `POST /positions/{id}/close` (operator Close button and
    /// bot-runtime exits), on a request core-api builds itself and sizes with
    /// `close::closeable_side_qty` — so it can only reduce a position the
    /// ledger and broker both show, never open or flip one.
    ///
    /// When true, `evaluate` skips the ENTRY gates — marketability, freshness
    /// and size caps — exactly as it does for `is_emergency`. Without it an
    /// exit was refused when it was most needed: a close over
    /// `SUBMIT_MAX_NOTIONAL`, or a market close while the quote cache was
    /// empty (`UnpricedSize`). The legacy system exempted reduce-only exits
    /// from its caps for the same reason (LESSONS, "reduce-only exits").
    /// Shape validation (`well_formed`, `extended_hours`, `bracket_legs`,
    /// `shortability`) still runs.
    ///
    /// Kept apart from `is_emergency` so logs and audits can tell an ordinary
    /// close from a panic/flatten. Server-side-only: `skip_deserializing`
    /// means no `POST /orders` body can set it.
    #[serde(default, skip_deserializing)]
    pub is_reduce_only_close: bool,

    /// Whether THIS caller may open an equity outside `instruments.yaml`
    /// (DECISIONS 20, PLAN A3): set by `place` only for an authenticated
    /// human operator while `SUBMIT_DYNAMIC_EQUITIES` is on. Never for a bot
    /// or service principal. Server-side-only, like the two flags above.
    #[serde(default, skip_deserializing)]
    pub synthetic_open_allowed: bool,
}

#[cfg(test)]
mod tests {
    use super::OrderRequest;

    /// A `POST /orders` wire body can never flip the risk bypass flags — even
    /// if a caller includes `is_emergency`/`is_bracket_child` in the JSON, they
    /// must deserialize to `false`. These flags are only ever set by
    /// server-side struct construction (flatten handler, bracket-child
    /// validation), never from untrusted input.
    #[test]
    fn wire_body_cannot_set_bypass_flags() {
        let body = r#"{
            "instrument_id": "AAPL.US",
            "side": "buy",
            "order_type": "market",
            "qty": "1",
            "is_emergency": true,
            "is_bracket_child": true,
            "is_reduce_only_close": true,
            "synthetic_open_allowed": true
        }"#;

        let req: OrderRequest = serde_json::from_str(body).expect("valid JSON body");

        assert!(!req.is_emergency, "is_emergency must not be wire-settable");
        assert!(
            !req.is_reduce_only_close,
            "is_reduce_only_close must not be wire-settable"
        );
        assert!(
            !req.synthetic_open_allowed,
            "synthetic_open_allowed must not be wire-settable"
        );
        assert!(
            !req.is_bracket_child,
            "is_bracket_child must not be wire-settable"
        );
    }

    /// `strategy_id` is legitimately caller-set (unlike the bypass flags
    /// above): manual orders that omit it deserialize to `None`, and
    /// bot-runtime orders that include it deserialize to `Some`.
    #[test]
    fn strategy_id_defaults_to_none_and_is_wire_settable() {
        let manual: OrderRequest = serde_json::from_str(
            r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#,
        )
        .unwrap();
        assert_eq!(manual.strategy_id, None);
        let bot: OrderRequest = serde_json::from_str(
            r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market","strategy_id":"btc-reversion-v1"}"#,
        )
        .unwrap();
        assert_eq!(bot.strategy_id.as_deref(), Some("btc-reversion-v1"));
    }

    /// `strategy_version` is caller-set metadata like `strategy_id`: absent on
    /// manual orders, present on bot orders once R-BL5's active pointer supplies
    /// it. Nullable on purpose — every row that predates this stays readable,
    /// and `(strategy_id, NULL)` is a legitimate bucket meaning "attributed to a
    /// strategy, version unrecorded", never silently folded into version 1.
    #[test]
    fn strategy_version_defaults_to_none_and_is_wire_settable() {
        let manual: OrderRequest = serde_json::from_str(
            r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#,
        )
        .unwrap();
        assert_eq!(manual.strategy_version, None);

        let bot: OrderRequest = serde_json::from_str(
            r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market","strategy_id":"btc-reversion-v1","strategy_version":3}"#,
        )
        .unwrap();
        assert_eq!(bot.strategy_version, Some(3));
    }

    #[test]
    fn client_order_id_defaults_to_none_when_absent() {
        let body = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market"}"#;
        let req: OrderRequest = serde_json::from_str(body).expect("deserializes");
        assert_eq!(req.client_order_id, None);
    }

    #[test]
    fn client_order_id_deserializes_when_present() {
        let body = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market",
                       "client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427"}"#;
        let req: OrderRequest = serde_json::from_str(body).expect("deserializes");
        assert_eq!(
            req.client_order_id.as_deref(),
            Some("capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427")
        );
    }
}
