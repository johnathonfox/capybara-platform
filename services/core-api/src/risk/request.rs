//! The proposed order the risk engine validates. A serde DTO — order intake is
//! gateway → core-api over HTTP, not a Kafka topic — so money/qty arrive as
//! decimal strings (as from the web boundary) and are parsed into `rust_decimal`
//! inside the validators (never float).
//!
//! Every struct here is `deny_unknown_fields`. An order body is strict for the
//! same reason the strategy spec is (CLAUDE.md, legacy lessons): a misspelled
//! field must be a refusal, not a silent default. The case that made this
//! binding: a bot sending `protective_stop_price` (a typo for
//! `protective_stop_px`) was accepted as an entry with NO protection, and
//! because no level was recorded the protection sweep could never find the
//! position it left unguarded. The server-side-only flags (`skip_deserializing`
//! below) are unknown to the wire too, so a body naming one is refused rather
//! than ignored.

use serde::{Deserialize, Serialize};

/// A bracket take-profit leg: a `limit` order at the profit target.
///
/// `Serialize` exists for the audit record only (`submit::db::RequestEcho`) —
/// see [`StopLoss`].
#[derive(Debug, Clone, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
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
#[serde(deny_unknown_fields)]
pub struct StopLoss {
    pub stop_price: String,
    #[serde(default)]
    pub limit_price: Option<String>,
}

/// A proposed order. Exactly one of `qty` / `notional` is set. `order_class`
/// defaults to simple (`""`); bracket/oco/otoco carry `take_profit`/`stop_loss`.
#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields)]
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

    /// Whether THIS caller may open an equity outside `instruments.yaml`,
    /// and if not, why. `place` sets it from the principal and the flags:
    /// an authenticated human operator while `SUBMIT_DYNAMIC_EQUITIES` is on
    /// (DECISIONS 20, PLAN A3), or the service principal on a followed equity
    /// while `BOT_FOLLOWED_EQUITIES` is armed (DECISIONS 23). Server-side-only,
    /// like the two flags above.
    #[serde(default, skip_deserializing)]
    pub synthetic_open: SyntheticOpen,
}

/// The opening rule for an equity outside `instruments.yaml`, decided from
/// the caller before the risk engine runs (it is blind to who sent an order).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticOpen {
    Allowed,
    Refused(SyntheticRefusal),
}

impl SyntheticOpen {
    pub fn is_allowed(self) -> bool {
        self == SyntheticOpen::Allowed
    }
}

/// Every construction that does not decide (a wire body, a close, a test)
/// is refused, with decision 20's reason: only an operator opens one.
impl Default for SyntheticOpen {
    fn default() -> Self {
        SyntheticOpen::Refused(SyntheticRefusal::OperatorOnly)
    }
}

/// Why a caller may not open an equity outside `instruments.yaml`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SyntheticRefusal {
    /// Not the service principal, and not an operator with
    /// `SUBMIT_DYNAMIC_EQUITIES` on (DECISIONS 20).
    OperatorOnly,
    /// The service principal where `BOT_FOLLOWED_EQUITIES` is not armed.
    BotNotArmed,
    /// The service principal, armed, on an equity nobody follows.
    BotNotFollowed,
    /// The service principal, armed, and the followed set could not be
    /// read: fails closed.
    BotFollowedUnreadable,
}

impl SyntheticRefusal {
    pub fn reason(self) -> &'static str {
        match self {
            SyntheticRefusal::OperatorOnly => {
                "not in the instrument registry; opening it needs an operator order \
                 with SUBMIT_DYNAMIC_EQUITIES on"
            }
            SyntheticRefusal::BotNotArmed => {
                "not in the instrument registry; a bot may open it only where \
                 BOT_FOLLOWED_EQUITIES is armed (DECISIONS 23)"
            }
            SyntheticRefusal::BotNotFollowed => {
                "not in the instrument registry and not followed; a bot may open \
                 only registry instruments and followed equities (DECISIONS 23)"
            }
            SyntheticRefusal::BotFollowedUnreadable => {
                "whether it is followed could not be read; a bot's open fails closed"
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::OrderRequest;

    /// A `POST /orders` wire body can never flip the risk bypass flags. They
    /// are `skip_deserializing`, so to the wire they are unknown fields, and
    /// the struct denies unknown fields: a body naming one is REFUSED, not
    /// accepted with the flag ignored. These flags are only ever set by
    /// server-side struct construction (flatten handler, bracket-child
    /// validation), never from untrusted input.
    #[test]
    fn wire_body_cannot_set_bypass_flags() {
        for flag in [
            "is_emergency",
            "is_bracket_child",
            "is_reduce_only_close",
            "synthetic_open",
        ] {
            let body = format!(
                r#"{{"instrument_id":"AAPL.US","side":"buy","order_type":"market","qty":"1","{flag}":true}}"#
            );
            let err = serde_json::from_str::<OrderRequest>(&body)
                .err()
                .unwrap_or_else(|| panic!("a body naming `{flag}` must be refused"));
            assert!(
                err.to_string().contains("unknown field"),
                "{flag}: refused for the right reason, got: {err}"
            );
        }
        // And a body that names none of them has them all false.
        let req: OrderRequest = serde_json::from_str(
            r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market","qty":"1"}"#,
        )
        .unwrap();
        assert!(!req.is_emergency);
        assert!(!req.is_bracket_child);
        assert!(!req.is_reduce_only_close);
        assert!(!req.synthetic_open.is_allowed());
    }

    /// The defect that made the struct strict: a misspelled
    /// `protective_stop_px` used to be dropped, and the entry went out with
    /// no protection and no recorded level for the sweep to find. Now it is
    /// a 422 at the boundary, for the entry and for a bracket leg alike.
    #[test]
    fn a_misspelled_field_is_refused_not_dropped() {
        let typo = r#"{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
                       "qty":"0.01","time_in_force":"gtc","protective_stop_price":"95000"}"#;
        let err = serde_json::from_str::<OrderRequest>(typo).unwrap_err();
        assert!(err.to_string().contains("protective_stop_price"), "{err}");

        let leg_typo = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market",
                           "qty":"1","order_class":"bracket",
                           "take_profit":{"limit_price":"200"},
                           "stop_loss":{"stop_px":"180"}}"#;
        let err = serde_json::from_str::<OrderRequest>(leg_typo).unwrap_err();
        assert!(err.to_string().contains("stop_px"), "{err}");
    }

    /// The two real callers' bodies, as they send them today, still parse:
    /// web-ui's ticket (`web-ui/src/order/request.rs`, every field it can
    /// emit) and bot-runtime's sink (`bot-runtime/src/sink.rs`, the attached
    /// and post-fill entry shapes and the DCA buy).
    #[test]
    fn every_shape_the_real_callers_send_still_parses() {
        let ticket = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"limit",
            "order_class":"bracket","qty":"10","limit_price":"190.00",
            "take_profit":{"limit_price":"200.00"},
            "stop_loss":{"stop_price":"185.00","limit_price":"184.50"},
            "time_in_force":"day","extended_hours":true,
            "client_order_id":"capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427",
            "idea_id":"idea_0123456789abcdef0123456789abcdef",
            "protective_stop_px":"185.00"}"#;
        serde_json::from_str::<OrderRequest>(ticket).expect("ticket body");

        let bot_attached = r#"{"instrument_id":"AAPL.US","side":"buy","order_type":"market",
            "qty":"3","time_in_force":"day","stop_loss":{"stop_price":"180"},
            "order_class":"bracket","take_profit":{"limit_price":"210"},
            "strategy_id":"soxl-us-c48c","strategy_version":2}"#;
        serde_json::from_str::<OrderRequest>(bot_attached).expect("bot bracket entry");

        let bot_oto = r#"{"instrument_id":"AAPL.US","side":"sell","order_type":"market",
            "qty":"3","time_in_force":"day","stop_loss":{"stop_price":"220"},
            "order_class":"oto","strategy_id":"s"}"#;
        serde_json::from_str::<OrderRequest>(bot_oto).expect("bot oto entry");

        let bot_post_fill = r#"{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
            "qty":"0.01","time_in_force":"gtc","protective_stop_px":"57000",
            "strategy_id":"btc-reversion-v1","strategy_version":7}"#;
        serde_json::from_str::<OrderRequest>(bot_post_fill).expect("bot post-fill entry");

        let dca_buy = r#"{"instrument_id":"BTC-USD.X","side":"buy","order_type":"market",
            "notional":"100.00","time_in_force":"day","strategy_id":"dca-btc-v1"}"#;
        serde_json::from_str::<OrderRequest>(dca_buy).expect("dca buy");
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
