//! Planning the post-fill protective stop (R-BL9) — the pure half: what order
//! protects a filled entry, and when it is safe to place one. No I/O; the
//! shell lives in [`super`] and [`super::db`].
//!
//! Alpaca will not attach a bracket to a crypto order at all
//! (`crypto orders not allowed for advanced order_class: otoco`) and refuses a
//! plain `stop` for crypto (`invalid order type for crypto order`). The only
//! broker-held crypto stop is a standalone `stop_limit` placed once the
//! position exists — so the entry records its intended level
//! (`order_submissions.protective_stop_px`) and this module turns that, plus
//! the actual filled quantity, into the order that protects it.
//!
//! **Why a `stop_limit` is a real compromise, stated plainly.** A stop-limit
//! priced too tightly does not fill in a fast move — the exact crash it exists
//! for. There is no way to get a plain market stop on crypto, so the limit is
//! placed a configurable distance THROUGH the stop
//! (`PROTECTIVE_STOP_SLIP_BPS`, default 50) to buy fill probability at the cost
//! of a worse price. Widening it trades slippage for certainty; narrowing it
//! does the reverse and can leave the position unprotected in precisely the
//! scenario that matters.

use alpaca_rs_client::trading::enums::{OrderSide, OrderType, PositionIntent, TimeInForce};
use alpaca_rs_client::trading::requests::OrderRequest as AlpacaOrder;
use contracts::proto::orders::Status;
use contracts::registry::AssetClass;
use rust_decimal::Decimal;

use crate::oms::status::is_terminal;

/// Basis points the protective limit sits THROUGH the stop, so the order still
/// fills when price is moving fast. Env-overridable; see the module doc for the
/// trade-off this number encodes.
pub const DEFAULT_SLIP_BPS: i64 = 50;

pub fn slip_bps_from_env() -> Decimal {
    let raw = std::env::var("PROTECTIVE_STOP_SLIP_BPS")
        .ok()
        .and_then(|s| s.parse::<i64>().ok())
        .unwrap_or(DEFAULT_SLIP_BPS);
    // A negative offset would put the limit on the wrong side of the stop and
    // guarantee it never fills -- worse than no stop, because it would LOOK
    // protected. Clamp rather than trust the environment.
    Decimal::from(raw.max(0))
}

/// The protective order to place for a filled entry.
#[derive(Debug, Clone, PartialEq)]
pub struct ProtectiveStop {
    pub side: String,
    pub qty: Decimal,
    pub stop_price: Decimal,
    pub limit_price: Decimal,
}

/// Plan the protective stop for an entry that filled.
///
/// `entry_side` is the side that OPENED the position (`"buy"` = long,
/// `"sell"` = short); the protective order is always the opposite. `None` when
/// there is nothing to protect — a zero/negative fill, or a non-positive stop
/// level, neither of which can produce a sane order.
pub fn plan(
    entry_side: &str,
    filled_qty: Decimal,
    stop_price: Decimal,
    slip_bps: Decimal,
) -> Option<ProtectiveStop> {
    if filled_qty <= Decimal::ZERO || stop_price <= Decimal::ZERO {
        return None;
    }
    let long = match entry_side {
        "buy" => true,
        "sell" => false,
        // An unrecognized side is not guessable, and guessing would place an
        // order on the wrong side of the book -- DOUBLING the position instead
        // of closing it. Refuse; the sweep reports it as unprotected.
        _ => return None,
    };

    let bps = Decimal::from(10_000);
    let ratio = slip_bps / bps;
    // The limit sits THROUGH the stop, in the direction the exit trades:
    // protecting a LONG means selling, so the limit goes BELOW the stop;
    // protecting a SHORT means buying, so it goes ABOVE. Reversing this is the
    // sign error that makes the order unfillable.
    let limit_price = if long {
        stop_price * (Decimal::ONE - ratio)
    } else {
        stop_price * (Decimal::ONE + ratio)
    };

    Some(ProtectiveStop {
        side: if long { "sell" } else { "buy" }.to_string(),
        qty: filled_qty,
        stop_price,
        limit_price,
    })
}

/// Render a planned stop as an Alpaca order body.
///
/// `venue_symbol` is the broker's own symbol (crypto order streams use
/// slashless ids — LESSONS), so the caller resolves it through the registry
/// rather than passing an instrument id. `time_in_force` is `gtc`: a crypto
/// close is rejected with `day` (LESSONS), and a protective stop that expired
/// at the end of the session would silently stop protecting.
///
/// **The order type depends on the asset class, and only for a vendor reason.**
/// Alpaca refuses a plain `stop` for crypto, so crypto gets a `stop_limit` and
/// accepts its compromise: the limit can be stepped over by a fast move, which
/// is the exact scenario a stop exists for. An equity has no such restriction,
/// so re-arming one emits a plain `stop` — the same thing its attached bracket
/// leg was. Emitting `stop_limit` for equities too would import a crypto-only
/// concession into the path that does not need it.
pub fn to_alpaca_body(
    stop: &ProtectiveStop,
    venue_symbol: &str,
    client_order_id: &str,
    asset_class: AssetClass,
) -> AlpacaOrder {
    // GTC unconditionally: a crypto close is REJECTED as DAY, and an equity
    // protective stop must outlive the session that placed it.
    let mut order = AlpacaOrder {
        symbol: venue_symbol.to_string(),
        side: match stop.side.as_str() {
            "buy" => OrderSide::Buy,
            _ => OrderSide::Sell,
        },
        // Overwritten per asset class below; `stop` is the equity shape.
        order_type: OrderType::Stop,
        time_in_force: TimeInForce::Gtc,
        qty: Some(stop.qty),
        notional: None,
        limit_price: None,
        stop_price: Some(stop.stop_price),
        trail_percent: None,
        trail_price: None,
        extended_hours: None,
        client_order_id: Some(client_order_id.to_string()),
        order_class: None,
        take_profit: None,
        stop_loss: None,
        position_intent: None,
        legs: None,
    };
    match asset_class {
        // Crypto has no plain stop at Alpaca: it must be stop_limit, and the
        // limit is what makes the close actually marketable.
        AssetClass::Crypto => {
            order.order_type = OrderType::StopLimit;
            order.limit_price = Some(stop.limit_price);
        }
        AssetClass::UsEquity => {
            order.order_type = OrderType::Stop;
            // #79 at the broker: a stop that says it CLOSES is refused if there
            // is nothing to close (measured live 2026-09-16: `422 position
            // intent mismatch`), where one without an intent is accepted as
            // `sell_to_open` and would open a short on a flat account. This is
            // the backstop for closers that do not take the instrument lock.
            order.position_intent = Some(match order.side {
                OrderSide::Buy => PositionIntent::BuyToClose,
                _ => PositionIntent::SellToClose,
            });
        }
    }
    order
}

/// The idempotency key for a submission's protective order, for one attempt.
///
/// Derived from the entry's own `client_order_id`, so concurrent placers — the
/// fill trigger and the sweep racing each other — derive the same key and the
/// broker dedups them. Without that, a duplicated fill event would place two
/// stops, and the second would rest on after the first fills, selling a
/// position that no longer exists.
///
/// **Why `attempt` is part of it.** Alpaca enforces `client_order_id`
/// uniqueness against the account's entire order history, cancelled orders
/// included — so a key derived once is single-use. Observed live on 2026-08-04:
/// after the exit cancelled a stop and the row was re-armed, the sweep's
/// re-placement was refused as a duplicate and the recovery path resolved the
/// *cancelled* order, recording it as live protection. The ledger read
/// "protected" while nothing rested at the broker.
///
/// The attempt number resolves both halves: racers within one attempt still
/// collide onto one key, while a deliberate cancel bumps the counter and frees
/// a fresh one.
pub fn protective_client_order_id(entry_client_order_id: &str, attempt: i32) -> String {
    format!("{entry_client_order_id}-prot-{attempt}")
}

/// `order_submissions.side` (1 = buy, 2 = sell) as the string [`plan`] reads.
///
/// An unrecognized code maps to `""`, which `plan` refuses. The column is
/// written by `submit::db::side_code`, which itself maps an unknown side to 0 —
/// so this carries "we do not know which way this position faces" all the way
/// through to the refusal instead of inventing a direction along the way.
pub fn side_str(code: i16) -> &'static str {
    match code {
        1 => "buy",
        2 => "sell",
        _ => "",
    }
}

/// How many units the protective order may actually sell (or buy back).
///
/// `min(what we think filled, what the broker says is available)`, on the
/// broker's magnitude so a short position's negative quantity compares
/// correctly.
///
/// **Why this is not just `filled_qty`.** Alpaca fee-shaves a crypto buy: a
/// `0.0002` BTC fill leaves `0.0001995` available, and a stop for the full
/// `0.0002` is rejected outright — `403 40310000 insufficient balance for BTC
/// (requested: 0.0002, available: 0.0001995)`. Measured live on 2026-08-04,
/// where it left a real position unprotected. LESSONS has carried this rule for
/// the close path since the legacy system; the protective stop is a close in
/// waiting and obeys it identically.
///
/// Taking the MINIMUM, never the broker figure alone: if our ledger says less
/// filled than the broker has available — a partial view, another order's
/// position in the same instrument — protecting the larger amount would sell
/// units this entry never bought.
pub fn protective_qty(filled_qty: Decimal, broker_available: Decimal) -> Decimal {
    filled_qty.min(broker_available.abs())
}

/// Is this entry settled enough to protect?
///
/// Only a TERMINAL entry gets a stop. Terminal is absorbing in the OMS state
/// machine (`oms::status::advances`), so `filled_qty` can never change again —
/// which is precisely what makes a one-shot, idempotently-keyed order the right
/// size permanently.
///
/// Placing on a *partial* fill instead would pin the stop to a quantity the
/// entry then grows past, and because every attempt reuses the same
/// `client_order_id` ([`protective_client_order_id`]) the broker would dedup
/// the resize away — leaving the position under-protected while LOOKING
/// protected, which is worse than leaving it visibly unprotected.
///
/// The honest cost: between a partial fill and the terminal event the position
/// is live and unprotected. Bot entries are market orders, where that window is
/// milliseconds. The sweep deliberately does not close it either, because there
/// is nothing correct it could place — a stop sized to a moving quantity is the
/// same trap. Stated here rather than hidden.
pub fn should_protect(status: Status, filled_qty: Decimal) -> bool {
    is_terminal(status) && filled_qty > Decimal::ZERO
}

/// `F-26`. Whether the fill trigger must judge an ATTACHED (bracket/OTO)
/// entry from the broker instead of trusting its legs: it settled with
/// shares filled ([`should_protect`]) but did not fill completely, because
/// it was cancelled or expired part way. Alpaca cancels a bracket's legs
/// with its parent (paper, 2026-10-15: the legs 2 ms after it), so nothing
/// rests for the shares it did fill.
pub fn attached_entry_ended_part_filled(status: Status, filled_qty: Decimal) -> bool {
    should_protect(status, filled_qty) && status != Status::Filled
}

/// `F-37`. Whether an order with no protection row of its own ended without
/// filling: cancelled or expired. Such an order may have been guarding a
/// position (a bracket's leg), so the fill trigger sweeps its instrument.
pub fn ended_unfilled(status: Status) -> bool {
    matches!(status, Status::Canceled | Status::Expired)
}

/// `F-26`. How the broker's order list shows the order `client_order_id`:
/// `Some(true)` live, `Some(false)` ended, `None` not on the page.
///
/// The list lags the broker's own trade stream. On paper (2026-10-15, run
/// 38750008791) it still showed a bracket entry `partially_filled`, legs
/// `held`, 0.9 s after the stream had reported it `canceled`. A sweep judged
/// on that read leaves the filled shares to legs that are already gone.
pub fn listed_live(
    page: &[Box<serde_json::value::RawValue>],
    client_order_id: &str,
) -> Option<bool> {
    #[derive(serde::Deserialize)]
    struct Listed {
        #[serde(default)]
        client_order_id: Option<String>,
        #[serde(default)]
        status: Option<String>,
    }
    page.iter()
        .filter_map(|raw| serde_json::from_str::<Listed>(raw.get()).ok())
        .find(|o| o.client_order_id.as_deref() == Some(client_order_id))
        .map(|o| crate::submit::alpaca::is_live_order_status(o.status.as_deref()))
}

/// Whether the broker itself currently guards this position.
///
/// This is the predicate `F-7` turned on. The sweep used to ask our OWN
/// submission metadata "did this entry request a post-fill stop?", which is
/// answerable only for the crypto shape -- an equity bracket records nothing,
/// so an equity position that lost its legs was structurally invisible, and a
/// crypto row whose position had closed stayed a candidate forever. Asking the
/// broker answers both.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProtectionState {
    /// A live broker order would reduce this position if price reached it.
    Protected,
    /// The position is live and NOTHING at the broker guards it.
    Unprotected,
    /// The broker holds no position. There is no exposure to guard.
    NoPosition,
}

/// The `GET /v2/orders` fields that decide whether an order is protective.
/// Lenient (`#[serde(default)]`, extra vendor fields ignored) and every field
/// optional, following `cancel_scope::OpenOrderRef`: a malformed element is
/// skipped, never fatal.
#[derive(serde::Deserialize)]
struct OpenOrderShape {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    side: String,
    /// Decimal strings on the wire (Alpaca quotes quantities), parsed exactly.
    #[serde(default)]
    qty: Option<String>,
    #[serde(default)]
    filled_qty: Option<String>,
    /// The trigger level, for display only (gap #1). Never read by a
    /// coverage decision.
    #[serde(default)]
    stop_price: Option<String>,
    /// `bracket`, `oto` or `otoco` for the parent or a leg of an advanced
    /// order; `""` for a plain one (the captured wire value). Read only to
    /// find the dormant legs of an entry that has not completely filled
    /// (`F-20`, [`coverage`]).
    #[serde(default)]
    order_class: Option<String>,
    /// What pairs an advanced order's parent with its legs: the `status=all`
    /// list carries them as unlinked top-level orders, and every captured
    /// group (`tests/fixtures/alpaca_orders.json`) shares one byte-identical
    /// `created_at`.
    #[serde(default)]
    created_at: Option<String>,
}

impl OpenOrderShape {
    /// `qty`, parsed exactly. `None` when it cannot be read. No `.trim()`:
    /// a malformed quantity must stay unreadable, so a stop carrying one
    /// guards nothing (fail toward `Unprotected`).
    fn qty(&self) -> Option<Decimal> {
        self.qty
            .as_deref()
            .and_then(|q| Decimal::from_str_exact(q).ok())
    }

    /// `filled_qty`, parsed exactly; zero when absent or unreadable.
    fn filled(&self) -> Decimal {
        self.filled_qty
            .as_deref()
            .and_then(|q| Decimal::from_str_exact(q).ok())
            .unwrap_or(Decimal::ZERO)
    }

    /// The quantity this order still has to act on: `qty - filled_qty`. Zero
    /// when `qty` cannot be read -- an unknown amount guards nothing.
    fn remaining_qty(&self) -> Decimal {
        match self.qty() {
            Some(q) => (q - self.filled()).max(Decimal::ZERO),
            None => Decimal::ZERO,
        }
    }

    fn is_live(&self) -> bool {
        crate::submit::alpaca::is_live_order_status(self.status.as_deref())
    }

    /// The structural protection predicate [`live_stops`] applies: live,
    /// stop-shaped, on the side that reduces the position.
    fn is_reducing_stop(&self, reducing_side: &str) -> bool {
        self.is_live() && is_stop_shaped(&self.r#type) && self.side == reducing_side
    }

    /// One order of an advanced (multi-leg) order. `oco` is not one: an OCO
    /// is a pair of exits on a position that already exists, both active.
    fn is_multi_leg(&self) -> bool {
        matches!(
            self.order_class.as_deref(),
            Some("bracket" | "oto" | "otoco")
        )
    }

    /// The advanced order this one belongs to, as its `created_at` in
    /// nanoseconds. `None` when absent or unreadable: the order is judged
    /// unpaired.
    fn group_key(&self) -> Option<i64> {
        self.created_at
            .as_deref()
            .and_then(|t| marketdata::time::rfc3339_to_unix_ns(t).ok())
    }

    /// A live advanced ENTRY on `entry_side` -- one whose legs are held
    /// dormant until it fills completely. `held` is excluded: that is a leg's
    /// status (an opposite-side advanced order's legs), never a parent's.
    fn is_live_parent(&self, entry_side: &str) -> bool {
        self.side == entry_side && self.is_live() && self.status.as_deref() != Some("held")
    }

    /// An advanced ENTRY on `entry_side` that ended without filling
    /// completely and never will: cancelled or expired (`F-26`).
    fn is_dead_parent(&self, entry_side: &str) -> bool {
        self.side == entry_side && matches!(self.status.as_deref(), Some("canceled" | "expired"))
    }
}

/// The side whose orders reduce a position opened by `entry_side`.
fn reducing_side(entry_side: &str) -> Option<&'static str> {
    match entry_side {
        "buy" => Some("sell"),
        "sell" => Some("buy"),
        _ => None,
    }
}

/// Default for [`coverage_tolerance_pct_from_env`]: how far below the position
/// live stops may fall and still count as covering it. Crypto buys are
/// fee-shaved (~0.25%), so a stop sized against `qty_available` can sit a hair
/// under the position; 1% absorbs that while a whole share short of an equity
/// position is never absorbed.
pub const DEFAULT_COVERAGE_TOLERANCE_PCT: u32 = 1;

/// `PROTECTION_COVERAGE_TOLERANCE_PCT`, see [`DEFAULT_COVERAGE_TOLERANCE_PCT`].
pub fn coverage_tolerance_pct_from_env() -> Decimal {
    Decimal::from(common::config::env_parse(
        "PROTECTION_COVERAGE_TOLERANCE_PCT",
        DEFAULT_COVERAGE_TOLERANCE_PCT,
    ))
}

/// Order types that can act as a stop. `trailing_stop` counts: it is broker-held
/// protection even though this module never places one.
pub(crate) fn is_stop_shaped(order_type: &str) -> bool {
    matches!(order_type, "stop" | "stop_limit" | "trailing_stop")
}

/// Do live broker orders guard `position_qty`?
///
/// `entry_side` is the side that OPENED the position; protection is the
/// opposite. Recognition is STRUCTURAL -- live, stop-shaped orders on the
/// reducing side -- not a match on our derived `-prot-N` key, because an
/// attached bracket's stop leg is created by Alpaca with its own id.
///
/// And it is QUANTITATIVE (#94): their unfilled quantity must cover the
/// position to within `tolerance_pct`. Any one stop used to count as full
/// protection, so a second entry whose stop failed stayed naked behind the
/// first entry's stop with nothing reporting it.
///
/// Only ACTIVE coverage counts (`F-20`, [`coverage`]): a bracket or OTO
/// entry's stop leg is dormant until its parent fills completely, so it does
/// not guard the position yet. Shares an entry has already filled, whose leg
/// will cover them once it completes, are not counted either: until then
/// nothing would trigger for them.
///
/// Fails toward `Unprotected`: an unparseable or unrecognised order does not
/// count as protection. The asymmetry is deliberate and matches
/// [`crate::submit::alpaca::is_live_order_status`] -- reading a live stop as
/// dead costs one duplicate placement the idempotency key already absorbs,
/// while reading a dead stop as live loses the guard entirely.
pub fn protection_state(
    open_orders: &[Box<serde_json::value::RawValue>],
    position_qty: Decimal,
    entry_side: &str,
    tolerance_pct: Decimal,
) -> ProtectionState {
    // No exposure, nothing to guard. Checked FIRST: a position that closed and
    // one that is still settling look identical here, so the caller -- not this
    // predicate -- decides whether absence is durable enough to retire a row.
    if position_qty.is_zero() {
        return ProtectionState::NoPosition;
    }
    let Some(covered) = covered_qty(open_orders, entry_side) else {
        return ProtectionState::Unprotected;
    };
    if covers(covered, position_qty, tolerance_pct) {
        ProtectionState::Protected
    } else {
        ProtectionState::Unprotected
    }
}

/// Whether `covered` stop quantity guards `position_qty` to within
/// `tolerance_pct` -- the quantitative half of [`protection_state`] (#94).
pub fn covers(covered: Decimal, position_qty: Decimal, tolerance_pct: Decimal) -> bool {
    let needed = position_qty.abs() * (Decimal::ONE_HUNDRED - tolerance_pct) / Decimal::ONE_HUNDRED;
    covered > Decimal::ZERO && covered >= needed
}

/// One live broker stop on a position's reducing side (gap #1's display),
/// from the same predicate [`coverage`] sums. A dormant bracket leg is listed
/// too: it rests at the broker, it just does not count yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LiveStop {
    pub id: Option<String>,
    pub stop_price: Option<Decimal>,
    pub remaining_qty: Decimal,
    pub order_type: String,
    pub status: Option<String>,
}

/// Live, stop-shaped broker orders on the side that REDUCES a position
/// opened by `entry_side`, dormant bracket/OTO legs included (what counts is
/// [`coverage`]'s `active`). `None` for an unrecognised entry side.
pub fn live_stops(
    open_orders: &[Box<serde_json::value::RawValue>],
    entry_side: &str,
) -> Option<Vec<LiveStop>> {
    let reducing = reducing_side(entry_side)?;
    Some(
        open_orders
            .iter()
            .filter_map(|raw| serde_json::from_str::<OpenOrderShape>(raw.get()).ok())
            .filter(|o| o.is_reducing_stop(reducing))
            .map(|o| LiveStop {
                remaining_qty: o.remaining_qty(),
                stop_price: o
                    .stop_price
                    .as_deref()
                    .and_then(|p| Decimal::from_str_exact(p).ok()),
                id: o.id,
                order_type: o.r#type,
                status: o.status,
            })
            .collect(),
    )
}

/// How much of a position's live stop quantity actually guards it (`F-20`).
/// One definition, shared by the protective sweep and `GET
/// /positions/protection`, so the two can never disagree on what counts.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Coverage {
    /// Live reducing stops that would trigger now: what [`protection_state`]
    /// judges and [`uncovered_qty`] subtracts. `active + dormant` is every
    /// [`live_stops`] remaining quantity.
    pub active: Decimal,
    /// Stop legs of advanced entries (bracket, OTO) that have not completely
    /// filled. Alpaca keeps them inactive until the parent fills, so they
    /// guard nothing yet. Also legs still all `held` under an entry that was
    /// cancelled or expired, which never will (`F-26`).
    pub dormant: Decimal,
    /// Of the position, what those entries have ALREADY filled and their legs
    /// will cover once the entry completes. Arming it too would leave more
    /// stop than position on completion ([`armable_qty`]).
    pub pending_fill: Decimal,
    /// Live advanced entries whose legs could not be paired by `created_at`,
    /// judged by the unpaired bound instead (see [`coverage`]).
    pub unpaired_parents: u32,
}

impl Coverage {
    /// [`uncovered_qty`] from this coverage.
    pub fn uncovered(&self, position_qty: Decimal, entry_side: &str) -> Decimal {
        let same_side = match entry_side {
            "buy" => position_qty.is_sign_positive(),
            "sell" => position_qty.is_sign_negative(),
            _ => false,
        };
        if position_qty.is_zero() || !same_side {
            return Decimal::ZERO;
        }
        (position_qty.abs() - self.active).max(Decimal::ZERO)
    }

    /// [`armable_qty`] from this coverage.
    pub fn armable(&self, position_qty: Decimal, entry_side: &str) -> Decimal {
        (self.uncovered(position_qty, entry_side) - self.pending_fill).max(Decimal::ZERO)
    }
}

/// Split a position's live reducing stops into active and dormant (`F-20`).
/// `None` for an unrecognised entry side, like [`live_stops`].
///
/// **Why.** Alpaca holds both legs of a bracket or OTO entry inactive until the
/// parent fills completely, and reads them `held` both before and after that
/// fill -- so a leg's own status cannot say which. The `status=all` list the
/// sweep reads carries parents and legs as unlinked top-level orders. Counting
/// a resting entry's full-size leg as protection let a settled position on the
/// same symbol read `BrokerHolds` and go un-re-armed.
///
/// **Pairing.** Advanced orders (`order_class` `bracket`, `oto`, `otoco`) are
/// grouped by `created_at`, which Alpaca stamps byte-identically on a parent
/// and its legs. A group with a member on each side is paired:
/// - a live parent on `entry_side` (not `held`, which is a leg's status) makes
///   every live stop-shaped member on the reducing side dormant, WHATEVER the
///   leg's own status: `dormant += min(Σ legs remaining, Σ parents' qty)`, and
///   `pending_fill += min(Σ parents' filled, that dormant)`;
/// - a filled parent leaves its legs active;
/// - a cancelled or expired parent (`F-26`) leaves them active only once one
///   has moved past `held`. An active bracket reads take-profit `new`, stop
///   `held` (the OCO pair), and an active OTO's stop reads `new`, both
///   captured (`tests/fixtures/F20_ORDERS_PROVENANCE.md`). Live legs that
///   are ALL `held` were never activated, and a dead parent will not fill
///   again, so they guard nothing: `dormant += Σ their stop legs`, with
///   nothing pending. On paper (2026-10-15, `F26_ORDERS_PROVENANCE.md`),
///   Alpaca cancelled a partly filled bracket's legs 2 ms after its parent,
///   so this shape is that instant, or an expiry nobody has measured.
///   Counted active, it read a position covered while nothing guarded it.
///
/// **Unpaired fallback.** Every other advanced order -- no readable
/// `created_at`, or no mate on the other side (a parent missing from the page,
/// or a pairing that does not hold) -- keeps the display route's earlier
/// bound: `dormant += min(Σ held stop legs, Σ live parents' qty)`, and
/// `pending_fill += min(Σ their filled, that dormant)`. `unpaired_parents`
/// counts those live parents, so a pairing that does not hold is visible.
///
/// A parent whose quantity cannot be read bounds nothing: all its legs are
/// dormant (fail toward `Unprotected`).
pub fn coverage(
    open_orders: &[Box<serde_json::value::RawValue>],
    entry_side: &str,
) -> Option<Coverage> {
    let reducing = reducing_side(entry_side)?;
    let orders: Vec<OpenOrderShape> = open_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderShape>(raw.get()).ok())
        .collect();
    let live_total: Decimal = orders
        .iter()
        .filter(|o| o.is_reducing_stop(reducing))
        .map(OpenOrderShape::remaining_qty)
        .sum();

    let mut groups: std::collections::BTreeMap<i64, Vec<&OpenOrderShape>> =
        std::collections::BTreeMap::new();
    let mut unpaired: Vec<&OpenOrderShape> = Vec::new();
    for o in orders.iter().filter(|o| o.is_multi_leg()) {
        match o.group_key() {
            Some(key) => groups.entry(key).or_default().push(o),
            None => unpaired.push(o),
        }
    }

    // `Σ qty` of live parents, `None` if one cannot be read (bounds nothing).
    let parents_qty = |parents: &[&OpenOrderShape]| -> Option<Decimal> {
        parents.iter().map(|p| p.qty()).sum::<Option<Decimal>>()
    };
    let mut cov = Coverage::default();
    for members in groups.values() {
        let paired = members.iter().any(|o| o.side == entry_side)
            && members.iter().any(|o| o.side == reducing);
        if !paired {
            unpaired.extend(members.iter().copied());
            continue;
        }
        let parents: Vec<&OpenOrderShape> = members
            .iter()
            .copied()
            .filter(|o| o.is_live_parent(entry_side))
            .collect();
        if parents.is_empty() {
            let dead_parent = members.iter().any(|o| o.is_dead_parent(entry_side));
            let never_activated = members
                .iter()
                .filter(|o| o.side == reducing && o.is_live())
                .all(|o| o.status.as_deref() == Some("held"));
            if dead_parent && never_activated {
                cov.dormant += members
                    .iter()
                    .filter(|o| o.is_reducing_stop(reducing))
                    .map(|o| o.remaining_qty())
                    .sum::<Decimal>();
            }
            continue;
        }
        let legs: Decimal = members
            .iter()
            .filter(|o| o.is_reducing_stop(reducing))
            .map(|o| o.remaining_qty())
            .sum();
        let dormant = parents_qty(&parents).map_or(legs, |q| legs.min(q));
        let filled: Decimal = parents.iter().map(|p| p.filled()).sum();
        cov.dormant += dormant;
        cov.pending_fill += filled.min(dormant);
    }

    let parents: Vec<&OpenOrderShape> = unpaired
        .iter()
        .copied()
        .filter(|o| o.is_live_parent(entry_side))
        .collect();
    if !parents.is_empty() {
        let held_legs: Decimal = unpaired
            .iter()
            .filter(|o| o.is_reducing_stop(reducing) && o.status.as_deref() == Some("held"))
            .map(|o| o.remaining_qty())
            .sum();
        let dormant = parents_qty(&parents).map_or(held_legs, |q| held_legs.min(q));
        let filled: Decimal = parents.iter().map(|p| p.filled()).sum();
        cov.dormant += dormant;
        cov.pending_fill += filled.min(dormant);
        cov.unpaired_parents = u32::try_from(parents.len()).unwrap_or(u32::MAX);
    }
    cov.active = (live_total - cov.dormant).max(Decimal::ZERO);
    Some(cov)
}

/// The quantity of live broker stops that ACTIVELY guards a position opened
/// by `entry_side` -- [`coverage`]'s `active`, what [`protection_state`]
/// judges. A dormant bracket/OTO leg is not in it (`F-20`). `None` for an
/// unrecognised entry side.
pub fn covered_qty(
    open_orders: &[Box<serde_json::value::RawValue>],
    entry_side: &str,
) -> Option<Decimal> {
    coverage(open_orders, entry_side).map(|c| c.active)
}

/// How much of the position NO active broker stop covers (#162): the
/// position's magnitude minus [`covered_qty`], never below zero. A dormant
/// bracket/OTO leg does not reduce it (`F-20`).
///
/// Zero when the position is on the OTHER side of `entry_side` (#80) or the
/// side is unrecognised: there is no exposure this entry could protect, and
/// sizing a stop from `abs(qty)` there is what doubled a short.
///
/// This is the cap that keeps protection from ever exceeding the position.
/// `qty_available` alone does not: a resting SELL reserves a long's balance, so
/// it shrinks as stops rest, but a BUY stop reserves no shares, so a short's
/// `qty_available` stays at the full position however much is already covered.
pub fn uncovered_qty(
    open_orders: &[Box<serde_json::value::RawValue>],
    position_qty: Decimal,
    entry_side: &str,
) -> Decimal {
    coverage(open_orders, entry_side)
        .map_or(Decimal::ZERO, |c| c.uncovered(position_qty, entry_side))
}

/// What the sweep may arm on a position (`F-20`): [`uncovered_qty`] less
/// [`Coverage::pending_fill`], never below zero.
///
/// The shares a still-filling bracket/OTO entry has already filled are
/// uncovered today, but its legs activate for the parent's FULL quantity the
/// moment it completes. Arming them as well would leave more stop than
/// position then -- on a short, enough to flip it long when they trigger.
pub fn armable_qty(
    open_orders: &[Box<serde_json::value::RawValue>],
    position_qty: Decimal,
    entry_side: &str,
) -> Decimal {
    coverage(open_orders, entry_side).map_or(Decimal::ZERO, |c| c.armable(position_qty, entry_side))
}

/// `page` plus every `found` order whose id is not already in it: what a
/// coverage judgement may credit after recorded stops missing from the
/// symbol's page were found live by id (`F-20`). An order with no readable id
/// is credited only from `page`.
pub fn with_found_live(
    page: &[Box<serde_json::value::RawValue>],
    found: &[Box<serde_json::value::RawValue>],
) -> Vec<Box<serde_json::value::RawValue>> {
    let mut out: Vec<Box<serde_json::value::RawValue>> = page.to_vec();
    let mut seen = listed_ids(page);
    for raw in found {
        if let Some(id) = order_id(raw) {
            if seen.insert(id) {
                out.push(raw.clone());
            }
        }
    }
    out
}

/// The ids of the orders on `page`, read exactly as [`recorded_stop_in`]
/// reads them: an id is in this set if and only if `recorded_stop_in` finds
/// it. Lets the sweep ask "is this recorded stop on the page?" for every row
/// without re-parsing the page per row (`F-20`).
pub fn listed_ids(page: &[Box<serde_json::value::RawValue>]) -> std::collections::HashSet<String> {
    page.iter().filter_map(|raw| order_id(raw)).collect()
}

/// Drop from `carried` every order `page` lists, in any status: an order the
/// broker's own newer read lists is judged from that read alone. A stop
/// carried as live and then listed canceled or filled must not come back as
/// live once newer orders push it off a later page (`F-20`).
pub fn drop_listed(
    carried: &mut Vec<Box<serde_json::value::RawValue>>,
    page: &[Box<serde_json::value::RawValue>],
) {
    let on_page = listed_ids(page);
    carried.retain(|raw| order_id(raw).is_none_or(|id| !on_page.contains(&id)));
}

/// The orders on `page` whose id is in `ids` and that are LIVE, as
/// [`recorded_stop_in`] classifies them: the recorded stops a read listed
/// resting. The sweep carries them into later reads in the same pass, whose
/// page newer orders can push them off (`F-20`).
pub fn live_with_ids(
    page: &[Box<serde_json::value::RawValue>],
    ids: &std::collections::HashSet<&str>,
) -> Vec<Box<serde_json::value::RawValue>> {
    page.iter()
        .filter(|raw| {
            serde_json::from_str::<OpenOrderShape>(raw.get())
                .ok()
                .is_some_and(|o| {
                    o.id.as_deref().is_some_and(|id| ids.contains(id))
                        && recorded_stop_from_status(o.status.as_deref(), o.filled_qty.as_deref())
                            == RecordedStop::Live
                })
        })
        .cloned()
        .collect()
}

fn order_id(raw: &serde_json::value::RawValue) -> Option<String> {
    serde_json::from_str::<OpenOrderShape>(raw.get())
        .ok()
        .and_then(|o| o.id)
}

/// The quantity the sweep may arm for one row (#162):
/// `min(filled_qty, |qty_available|, uncovered)`.
///
/// * `filled_qty` -- a row's stop never sells more than its own entry bought,
///   so every row keeps sole ownership of the stop on its key, and the
///   "its stop filled, the trade is over" check stays measured against it.
/// * `qty_available` -- the broker refuses more ([`protective_qty`]).
/// * `uncovered` -- never more stop than exposure. The sweep passes
///   [`armable_qty`]: [`uncovered_qty`] less what a still-filling
///   bracket/OTO entry's legs will cover when it completes (`F-20`).
pub fn arm_qty(filled_qty: Decimal, broker_available: Decimal, uncovered: Decimal) -> Decimal {
    protective_qty(filled_qty, broker_available).min(uncovered)
}

/// Whether a protective stop's level is already THROUGH the market (#165).
///
/// **What the broker does with one, measured on Alpaca paper 2026-09-17
/// (ETH/USD, not in Alpaca's docs, which describe only equity stops electing
/// on consolidated-tape trades within the NBBO):**
/// - A crypto stop elects against the QUOTE, at submission, with no trade: a
///   sell `stop_limit` at 2600 (bid ~2445, limit 2000) filled 1ms after it was
///   submitted while the ETH tape printed nothing in that window.
/// - It elects on the BID: a sell stop at 2441.19, strictly between bid 2440.864
///   and ask 2441.52, filled at once on an unchanged quote.
/// - With the limit this module prices (`PROTECTIVE_STOP_SLIP_BPS` through the
///   stop), the elected order is a sell LIMIT above the market: stop 2600, limit
///   2587, bid 2462 rested `new` and unfilled for minutes while reserving the
///   whole balance. Nothing guards the position, yet [`protection_state`] reads
///   a live reducing stop covering it as protected.
///
/// So a through stop is fake protection, and the comparison is against the
/// touch -- bid for a long's sell, ask for a short's buy -- not the last trade,
/// which on Alpaca's crypto tape was measured 110-140s old and above the ask.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Marketability {
    /// The level is on the protective side of a fresh touch: place the stop.
    NotThrough,
    /// A long's stop is at or above the bid (a short's at or below the ask).
    /// `by` is how far past the touch, `limit` the sanity band it was judged
    /// against, and `within_band` whether `by <= limit`.
    Through {
        by: Decimal,
        limit: Decimal,
        within_band: bool,
    },
    /// No fresh, usable quote to judge by. Never acted on: the stop is placed
    /// exactly as before this check existed.
    Unchecked(UncheckedReason),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UncheckedReason {
    NoQuote,
    StaleQuote,
    /// Non-positive, crossed, future-stamped, or an entry side we cannot read.
    UnusableQuote,
    /// Wider than [`ThroughBand::max_spread_bps`]: a stub side, not a book
    /// (BACKLOG `F-33`).
    WideQuote,
}

impl UncheckedReason {
    pub fn label(self) -> &'static str {
        match self {
            UncheckedReason::NoQuote => "no_quote",
            UncheckedReason::StaleQuote => "stale_quote",
            UncheckedReason::UnusableQuote => "unusable_quote",
            UncheckedReason::WideQuote => "wide_quote",
        }
    }
}

/// How far past the touch a through stop may be and still be CLOSED.
///
/// A level modestly through the market is ordinary: price moved past the stop
/// between the entry decision and the placement (a sweep retry is up to a
/// reconcile interval later). A level FAR through it is more likely a bad
/// input -- a mistyped `protective_stop_px`, a wrong-instrument price -- and
/// liquidating a position on a typo is worse than leaving it loudly unprotected.
/// So beyond the band nothing is sent at all (the operator decided this,
/// 2026-09-17).
///
/// The band is `max(spread_mult × spread, pct% of the touch price)`:
/// - `pct` scales with price and is the working limit on liquid books.
///   **Crypto 2%**: a one-minute move of more than 2% in BTC/ETH is rare, and a
///   stop that far through after one sweep interval is suspect. **Equities 1%**:
///   a through equity stop is only ever closed in the regular session, where a
///   liquid name moving more than 1% inside a minute is rarer still.
/// - `spread_mult × spread` (default **3**) keeps a thin, wide-spread book from
///   refusing a stop that is only a spread or two through, which on such a book
///   is a normal fill distance rather than evidence of a bad level.
///
/// That spread term grows with the book, so a book with a stub side would
/// widen the band to swallow any stop. `max_spread_bps` bounds how wide a book
/// may be and still be judged at all (`F-33`): a wider touch is not evidence
/// of the market, and the stop is placed unchecked, as for a missing quote.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ThroughBand {
    pub spread_mult: Decimal,
    pub pct: Decimal,
    /// The widest touch, in bps of its higher side, that a stop is judged
    /// against (`close::touch_spread_bps`).
    pub max_spread_bps: Decimal,
}

pub const DEFAULT_THROUGH_BAND_SPREAD_MULT: Decimal = Decimal::from_parts(3, 0, 0, false, 0);
pub const DEFAULT_THROUGH_BAND_PCT_CRYPTO: Decimal = Decimal::from_parts(2, 0, 0, false, 0);
pub const DEFAULT_THROUGH_BAND_PCT_EQUITY: Decimal = Decimal::from_parts(1, 0, 0, false, 0);

/// The widest touch a protective stop is judged against (BACKLOG `F-33`), the
/// same figure `F-31` chose for extended closes and for the same reason: IEX's
/// AAPL book answered a `0.01` bid against a `335.99` ask
/// (`tests/fixtures/alpaca_latest_quote_aapl_iex.json`), about 10,000 bps,
/// while a real book on what this platform trades is a few to tens of bps. Its
/// own setting, `PROTECTIVE_MAX_SPREAD_BPS`: the two bounds guard different
/// actions and may need to move apart.
pub const DEFAULT_PROTECTIVE_MAX_SPREAD_BPS: i64 = 500;

/// `PROTECTIVE_THROUGH_BAND_SPREAD_MULT`, and `PROTECTIVE_THROUGH_BAND_PCT_CRYPTO`
/// or `PROTECTIVE_THROUGH_BAND_PCT_EQUITY` for the asset class. Each is a
/// decimal string; an unparseable or negative value falls back to its default
/// rather than to zero, because a zero band refuses every through stop and a
/// silently widened one liquidates on typos. `PROTECTIVE_MAX_SPREAD_BPS` is
/// clamped to `[1, 2_000]` like `F-31`'s bound (`close::clamp_max_spread`), so
/// no setting can switch it off.
pub fn through_band_from_env(asset_class: AssetClass) -> ThroughBand {
    let read = |key: &str, default: Decimal| -> Decimal {
        std::env::var(key)
            .ok()
            .and_then(|raw| Decimal::from_str_exact(raw.trim()).ok())
            .filter(|v| !v.is_sign_negative())
            .unwrap_or(default)
    };
    let pct = match asset_class {
        AssetClass::Crypto => read(
            "PROTECTIVE_THROUGH_BAND_PCT_CRYPTO",
            DEFAULT_THROUGH_BAND_PCT_CRYPTO,
        ),
        AssetClass::UsEquity => read(
            "PROTECTIVE_THROUGH_BAND_PCT_EQUITY",
            DEFAULT_THROUGH_BAND_PCT_EQUITY,
        ),
    };
    ThroughBand {
        spread_mult: read(
            "PROTECTIVE_THROUGH_BAND_SPREAD_MULT",
            DEFAULT_THROUGH_BAND_SPREAD_MULT,
        ),
        pct,
        max_spread_bps: crate::submit::close::clamp_max_spread(common::config::env_parse(
            "PROTECTIVE_MAX_SPREAD_BPS",
            DEFAULT_PROTECTIVE_MAX_SPREAD_BPS,
        )),
    }
}

/// Judge `stop_price` for a position opened by `entry_side` against `touch`.
///
/// A long is protected by a SELL, which elects and fills on the bid, so its
/// stop is through once it is at or above the bid; a short's BUY stop meets the
/// ask. Freshness uses the same bound as the order path's gate
/// (`SUBMIT_MAX_QUOTE_AGE_NS`), so the two never disagree about what counts as
/// a current market. A touch wider than `band.max_spread_bps` is not judged
/// either (`F-33`). `now_ns` must be read AFTER the quote was fetched, or a
/// fresh quote reads as future-stamped.
pub fn stop_marketability(
    entry_side: &str,
    stop_price: Decimal,
    touch: Option<crate::risk::context::Touch>,
    now_ns: i64,
    max_age_ns: i64,
    band: ThroughBand,
) -> Marketability {
    let Some(t) = touch else {
        return Marketability::Unchecked(UncheckedReason::NoQuote);
    };
    let unusable =
        t.bid <= Decimal::ZERO || t.ask <= Decimal::ZERO || t.bid > t.ask || t.ts_ns > now_ns;
    if unusable {
        return Marketability::Unchecked(UncheckedReason::UnusableQuote);
    }
    if now_ns.saturating_sub(t.ts_ns) > max_age_ns {
        return Marketability::Unchecked(UncheckedReason::StaleQuote);
    }
    // `F-33`: a stub side reads every stop as through, and its spread widens
    // the band to match, so the sweep closed at market on a book that was not
    // one. Too wide to judge is not evidence: place the stop unchecked.
    if crate::submit::close::touch_spread_bps(t.bid, t.ask)
        .is_none_or(|bps| bps > band.max_spread_bps)
    {
        return Marketability::Unchecked(UncheckedReason::WideQuote);
    }
    let (by, reference) = match entry_side {
        "buy" => (stop_price - t.bid, t.bid),
        "sell" => (t.ask - stop_price, t.ask),
        _ => return Marketability::Unchecked(UncheckedReason::UnusableQuote),
    };
    if by.is_sign_negative() {
        return Marketability::NotThrough;
    }
    let limit =
        (band.spread_mult * (t.ask - t.bid)).max(band.pct * reference / Decimal::ONE_HUNDRED);
    Marketability::Through {
        by,
        limit,
        within_band: by <= limit,
    }
}

/// `SUBMIT_MAX_QUOTE_AGE_NS`, read with the order path's own default, so the
/// protective check and the risk gate share one definition of "fresh".
pub fn max_quote_age_ns_from_env() -> i64 {
    common::config::env_parse("SUBMIT_MAX_QUOTE_AGE_NS", 30_000_000_000i64)
}

/// What to do with a stop that is through the market.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ThroughAction {
    /// Close the protected quantity now: the stop's own intent.
    Close,
    /// Place nothing and keep the row flagged until the regular session.
    Defer,
    /// Place nothing and close nothing: the level is too far through the
    /// market to trust. The row stays flagged, and loud, every pass.
    RefuseFarThrough,
}

impl ThroughAction {
    pub fn label(self) -> &'static str {
        match self {
            ThroughAction::Close => "closed",
            ThroughAction::Defer => "deferred",
            ThroughAction::RefuseFarThrough => "refused_far_through",
        }
    }
}

/// The band is judged first and in every session: a level too far through to
/// trust is refused whether or not a close could be sent right now.
///
/// Within it, crypto trades around the clock and closes whenever the stop is
/// found through. An equity closes only in the regular session: its stops elect
/// on regular-session prints only, and a market close outside it queues for the
/// open or is refused -- so deferring does what a working stop would have done
/// out there, without resting an order that only LOOKS protective. `phase` is
/// read only for equities; an unknown phase is not the regular session.
pub fn through_action(
    asset_class: AssetClass,
    phase: Option<common::session::UsSessionPhase>,
    within_band: bool,
) -> ThroughAction {
    use common::session::UsSessionPhase;
    if !within_band {
        return ThroughAction::RefuseFarThrough;
    }
    match asset_class {
        AssetClass::Crypto => ThroughAction::Close,
        AssetClass::UsEquity => match phase {
            Some(UsSessionPhase::Regular) => ThroughAction::Close,
            Some(UsSessionPhase::PreMarket)
            | Some(UsSessionPhase::AfterHours)
            | Some(UsSessionPhase::Closed)
            | None => ThroughAction::Defer,
        },
    }
}

/// The market order that closes `stop.qty` in place of a through stop.
///
/// Same side, quantity and `client_order_id` as the stop it replaces, so the
/// ledger books its fill exactly as it would the stop's, and the sweep's
/// recorded-order logic ("its protective order filled, the trade is over")
/// retires the row. Shaped like the operator Close: `gtc` for crypto (a crypto
/// close is refused as `day`), `day` plus a closing `position_intent` for an
/// equity, so it can never open a position on the other side.
pub fn to_alpaca_close_body(
    stop: &ProtectiveStop,
    venue_symbol: &str,
    client_order_id: &str,
    asset_class: AssetClass,
) -> AlpacaOrder {
    let mut order = to_alpaca_body(stop, venue_symbol, client_order_id, asset_class);
    order.order_type = OrderType::Market;
    order.stop_price = None;
    order.limit_price = None;
    match asset_class {
        AssetClass::Crypto => {}
        AssetClass::UsEquity => order.time_in_force = TimeInForce::Day,
    }
    order
}

/// What the sweep does with one protection row, decided purely from broker
/// truth: the position's signed quantity, the symbol's recent orders
/// (`list_live_orders_for_symbol` reads `status=all`, so terminal orders are
/// in it too), and where this row's recorded protective order stands.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SweepVerdict {
    /// A live broker order guards the position.
    BrokerHolds,
    /// This row's trade is over; discharge the obligation.
    Retire(&'static str),
    /// Unprotected: place a stop. `clear_dead` names a recorded protective
    /// order the broker no longer holds live, which must be un-recorded (and
    /// the key attempt bumped) before a new one can be placed (#76).
    Arm { clear_dead: Option<String> },
}

/// For rows in sweep order (oldest first), whether a NEWER row that has
/// actually FILLED wants protection for the same instrument and entry side.
/// Each row is `(instrument_id, side, filled)`, where `filled` is
/// [`should_protect`] for that row.
///
/// A superseded row's own stop LEVEL is stale (#80): if its trade is over and a
/// new one is open, the newest filled entry carries the current intent. Only a
/// FILLED newer row counts: an entry that is still resting, or that expired
/// unfilled, opened nothing, and letting it supersede would leave the older
/// row's live position unguarded for as long as it lingers.
///
/// Superseded no longer means "never arms" (#162). That rule left a superseded
/// fill's QUANTITY with no stop for good whenever its own placement had failed,
/// because the newest row arms only for its own fill. A superseded row now arms
/// for the exposure nothing covers ([`uncovered_qty`]) at the NEWEST row's level
/// ([`superseding_row`]), after the newest row has armed -- so a row whose trade
/// really is over finds the position covered and arms nothing.
pub fn superseded(rows: &[(&str, i16, bool)]) -> Vec<bool> {
    superseding_row(rows).iter().map(Option::is_some).collect()
}

/// For rows in sweep order (oldest first), the index of the NEWEST row after
/// each one that has filled on the same instrument and entry side -- the row
/// whose stop level a superseded row arms at. `None`: not superseded.
pub fn superseding_row(rows: &[(&str, i16, bool)]) -> Vec<Option<usize>> {
    rows.iter()
        .enumerate()
        .map(|(i, (inst, side, _))| {
            (i + 1..rows.len())
                .rev()
                .find(|&j| rows[j].2 && rows[j].0 == *inst && rows[j].1 == *side)
        })
        .collect()
}

/// Where a recorded protective order stands at the broker.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecordedStop {
    Live,
    /// `filled_qty` as the broker reports it, `None` if unreadable.
    Filled {
        filled_qty: Option<Decimal>,
    },
    /// Cancelled, expired, rejected, or unknown to the broker.
    Dead,
}

/// Classify a broker order status for a recorded protective order.
pub fn recorded_stop_from_status(status: Option<&str>, filled_qty: Option<&str>) -> RecordedStop {
    if crate::submit::alpaca::is_live_order_status(status) {
        RecordedStop::Live
    } else if status == Some("filled") {
        RecordedStop::Filled {
            filled_qty: filled_qty.and_then(|q| Decimal::from_str_exact(q).ok()),
        }
    } else {
        RecordedStop::Dead
    }
}

/// The recorded order's state if the symbol's recent orders include it.
/// `None` means it is NOT in the list -- which on a busy symbol can be an old
/// order that is still live, so the caller must look it up by id rather than
/// call it dead.
pub fn recorded_stop_in(
    open_orders: &[Box<serde_json::value::RawValue>],
    broker_order_id: &str,
) -> Option<RecordedStop> {
    open_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<OpenOrderShape>(raw.get()).ok())
        .find(|o| o.id.as_deref() == Some(broker_order_id))
        .map(|o| recorded_stop_from_status(o.status.as_deref(), o.filled_qty.as_deref()))
}

/// Whether the broker position faces the other way from the entry that is
/// asking to be protected: a `buy` entry over a short, or a `sell` entry over
/// a long. A protective order for such an entry takes the position's own
/// side and would ADD to it rather than guard it. On a crypto sell, which
/// always reduces a long (crypto cannot be short), that is a buy of what was
/// just sold (BACKLOG F-18).
pub fn opposite_side(position_qty: Decimal, entry_side: &str) -> bool {
    match entry_side {
        "buy" => position_qty.is_sign_negative() && !position_qty.is_zero(),
        "sell" => position_qty.is_sign_positive() && !position_qty.is_zero(),
        _ => false,
    }
}

/// Decide one sweep row. See [`SweepVerdict`].
///
/// `recorded` is this row's recorded protective order and its RESOLVED state
/// (from the symbol's orders, or a by-id lookup when it was not listed).
///
/// The order of the checks is the design:
/// 1. no position, or a position on the OTHER side of this entry (#80) --
///    this trade is over, whatever else is resting;
/// 2. the recorded stop FILLED for this entry's quantity -- the trade ended at
///    its stop, so a position that exists now is a later trade's and must not
///    inherit this row's price and size. A stop that filled for LESS (it was
///    sized against a partly reserved balance) ended only part of the trade:
///    the remainder is still this row's, so the filled stop is treated as dead
///    and the remainder re-armed;
/// 3. only then ask whether anything guards the position.
pub fn sweep_verdict(
    open_orders: &[Box<serde_json::value::RawValue>],
    position_qty: Decimal,
    entry_side: &str,
    recorded: Option<(&str, RecordedStop)>,
    entry_filled_qty: Decimal,
    tolerance_pct: Decimal,
) -> SweepVerdict {
    if position_qty.is_zero() {
        return SweepVerdict::Retire("position quantity is zero");
    }
    if opposite_side(position_qty, entry_side) {
        return SweepVerdict::Retire("broker position is on the opposite side of this entry");
    }
    let recorded = match recorded {
        Some((id, RecordedStop::Filled { filled_qty })) => {
            let ended_the_trade = filled_qty.is_none_or(|q| {
                q >= entry_filled_qty * (Decimal::ONE_HUNDRED - tolerance_pct)
                    / Decimal::ONE_HUNDRED
            });
            if ended_the_trade {
                return SweepVerdict::Retire("its protective stop filled");
            }
            Some((id, RecordedStop::Dead))
        }
        other => other,
    };
    // This row's own stop rests: it has done its part. A coverage gap on the
    // position belongs to another row (#94), and re-placing on this row's key
    // would only be refused as a duplicate.
    if let Some((_, RecordedStop::Live)) = recorded {
        return SweepVerdict::BrokerHolds;
    }
    match protection_state(open_orders, position_qty, entry_side, tolerance_pct) {
        ProtectionState::Protected => SweepVerdict::BrokerHolds,
        ProtectionState::NoPosition => SweepVerdict::Retire("position quantity is zero"),
        ProtectionState::Unprotected => SweepVerdict::Arm {
            clear_dead: match recorded {
                Some((id, RecordedStop::Dead)) => Some(id.to_string()),
                _ => None,
            },
        },
    }
}

/// The `GET /v2/orders` fields that identify an extended-hours order whose
/// lifetime matters — shared by the exit reclaim ([`stale_extended_exit`]) and
/// the account-wide expiry ([`expired_extended_orders`]), so the two can never
/// drift on what an extended order looks like on the wire.
///
/// Lenient for the same reason as [`OpenOrderShape`]: a malformed element is
/// skipped, never fatal.
#[derive(serde::Deserialize)]
struct ExtendedOrderShape {
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    client_order_id: Option<String>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    r#type: String,
    #[serde(default)]
    side: String,
    #[serde(default)]
    extended_hours: bool,
    #[serde(default)]
    submitted_at: Option<String>,
}

impl ExtendedOrderShape {
    /// Is this a live extended-hours limit order at all? The floor both
    /// callers stand on: anything else is not something either may cancel.
    fn is_live_extended_limit(&self) -> bool {
        crate::submit::alpaca::is_live_order_status(self.status.as_deref())
            && self.extended_hours
            && self.r#type == "limit"
    }

    fn submitted_ns(&self) -> Option<i64> {
        self.submitted_at
            .as_deref()
            .and_then(|t| marketdata::time::rfc3339_to_unix_ns(t).ok())
    }
}

/// How long an extended-hours exit may hold a position's balance before the
/// sweep reclaims it. Env: `EXTENDED_EXIT_MAX_AGE_SECS`.
///
/// Not zero, and not unbounded. An exit needs a fair chance to fill — cancelling
/// it on the next sweep would break exits outright, since the sweep runs far
/// more often than a bar closes. But while it rests it reserves the whole
/// position, `qty_available` reads 0, and the sweep cannot re-arm: the position
/// is unprotected for exactly as long as this order lives.
pub const DEFAULT_EXTENDED_EXIT_MAX_AGE_SECS: i64 = 300;

pub fn extended_exit_max_age_ns() -> i64 {
    common::config::env_parse(
        "EXTENDED_EXIT_MAX_AGE_SECS",
        DEFAULT_EXTENDED_EXIT_MAX_AGE_SECS,
    )
    .max(0)
        * 1_000_000_000
}

/// The id of a stale extended-hours EXIT that is blocking its own position's
/// re-arm, if there is one.
///
/// Reached only when the position is [`ProtectionState::Unprotected`] AND the
/// broker says nothing is available — which together mean a live order is
/// holding the entire balance while no stop guards it. An extended-hours exit
/// is the one shape that reaches that state and stays there: it may never fill
/// (a thin book is the premise), and until it is cancelled `qty_available`
/// stays 0 and every sweep logs "nothing available to protect" over a live
/// unprotected position.
///
/// **Four conditions, and each one is a refusal to cancel the wrong thing:**
///
/// - `extended_hours` — only an out-of-hours order can produce this deadlock.
///   A regular-session exit is a market order that fills in seconds.
/// - `type == "limit"` — never stop-shaped. A stop IS the protection; cancelling
///   one here would destroy the thing the sweep exists to preserve. Belt and
///   braces: Alpaca refuses `extended_hours` on a stop anyway.
/// - `side` reduces the position — an exit, never an entry.
/// - older than `max_age_ns` — a fair fill window first. Without this the sweep
///   would kill every exit before the bar that placed it could work.
///
/// An unparseable `submitted_at` is treated as NOT stale: a timestamp we cannot
/// read is not evidence of age, and the failure that costs least is leaving the
/// order alone for another pass.
pub fn stale_extended_exit(
    live_orders: &[Box<serde_json::value::RawValue>],
    entry_side: &str,
    now_ns: i64,
    max_age_ns: i64,
) -> Option<String> {
    let reducing_side = match entry_side {
        "buy" => "sell",
        "sell" => "buy",
        _ => return None,
    };
    live_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<ExtendedOrderShape>(raw.get()).ok())
        .find(|o| {
            o.is_live_extended_limit()
                && o.side == reducing_side
                && o.submitted_ns()
                    .is_some_and(|ts| now_ns.saturating_sub(ts) > max_age_ns)
        })
        .and_then(|o| o.id)
}

/// Why an extended-hours order's lifetime has run out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ExpiryReason {
    /// It has rested longer than a marketable limit ever should.
    Stale,
    /// The trading phase it was placed in has ended.
    SessionEnded,
}

/// An extended-hours order that should no longer be resting, and why.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ExpiredExtended {
    pub order_id: String,
    pub client_order_id: String,
    pub reason: ExpiryReason,
}

/// Every live extended-hours order whose lifetime has run out.
///
/// **The hole this closes.** An extended-hours order must be a `limit`, and
/// Alpaca accepts only `day` or `gtc` for it. Neither is bounded by the
/// SESSION: a `day` order placed at 05:00 that does not fill is — as far as
/// anyone has been able to establish — still resting when the regular session
/// opens at 09:30, whereupon it can fill at a price the strategy never
/// evaluated, on a decision four and a half hours stale. That is the
/// stale-decision failure `F-8` already cost us once.
///
/// **Why the platform owns this deadline rather than the venue.** Alpaca's
/// documentation does not say what happens to an unfilled pre-market order at
/// the open, and this account's order history contains no naturally-expired
/// extended order to read the answer off. An unverifiable venue behaviour is
/// not a guarantee, so correctness here does not depend on which way it goes:
/// if the broker does cancel at 09:30, this finds nothing and costs one list
/// call; if it does not, this is the only thing standing between a stale
/// decision and a fill.
///
/// Two bounds, because neither alone is enough:
///
/// - [`ExpiryReason::Stale`] carries elapsed time. It is the bound that
///   catches an order resting for hours WITHIN one long phase (pre-market is
///   five and a half of them).
/// - [`ExpiryReason::SessionEnded`] catches a boundary crossed sooner than
///   that age — an order placed at 09:28 is only two minutes old at the open,
///   so the age bound would not fire for another three.
///
/// Deliberately says nothing about WHOSE order this is. A human may rest an
/// extended-hours limit all session and would not thank us for cancelling it;
/// the caller applies that ownership filter, because it needs a database and
/// this does not.
pub fn expired_extended_orders(
    live_orders: &[Box<serde_json::value::RawValue>],
    now_ns: i64,
    max_age_ns: i64,
) -> Vec<ExpiredExtended> {
    let now_phase = common::session::us_session_phase(now_ns);
    live_orders
        .iter()
        .filter_map(|raw| serde_json::from_str::<ExtendedOrderShape>(raw.get()).ok())
        .filter(|o| o.is_live_extended_limit())
        .filter_map(|o| {
            // An order we cannot place in time is one we cannot judge. Left
            // alone rather than cancelled on a guess -- the sweep sees it again
            // next pass, and cancelling a live order on unparseable input is a
            // strictly worse failure than leaving it.
            let submitted_ns = o.submitted_ns()?;
            let reason = if now_ns.saturating_sub(submitted_ns) > max_age_ns {
                ExpiryReason::Stale
            } else if common::session::us_session_phase(submitted_ns) != now_phase {
                ExpiryReason::SessionEnded
            } else {
                return None;
            };
            Some(ExpiredExtended {
                order_id: o.id?,
                client_order_id: o.client_order_id?,
                reason,
            })
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_protective_order_never_adds_to_the_position_it_faces() {
        // F-18: a crypto sell that trimmed a long must not get a buy "stop".
        assert!(opposite_side(Decimal::from(1), "sell"));
        assert!(opposite_side(Decimal::from(-1), "buy"));
        assert!(!opposite_side(Decimal::from(1), "buy"));
        assert!(!opposite_side(Decimal::from(-1), "sell"));
        assert!(!opposite_side(Decimal::ZERO, "sell"));
        assert!(!opposite_side(Decimal::ZERO, "buy"));
    }

    /// The default dust tolerance, 1%.
    const TOL: Decimal = Decimal::ONE;

    fn d(s: &str) -> Decimal {
        s.parse().unwrap()
    }

    // --- stale_extended_exit: reclaiming a balance an exit is sitting on ---

    fn raw_json(v: serde_json::Value) -> Box<serde_json::value::RawValue> {
        serde_json::value::RawValue::from_string(v.to_string()).unwrap()
    }

    const NOW: i64 = 1_787_000_000_000_000_000;
    const MAX_AGE: i64 = 300 * 1_000_000_000;

    fn exit_order(extra: serde_json::Value) -> Box<serde_json::value::RawValue> {
        let mut v = serde_json::json!({
            "id": "ord-1",
            "client_order_id": "capy-00000000-0000-4000-8000-000000000001",
            "status": "new",
            "type": "limit",
            "side": "sell",
            "extended_hours": true,
            // 10 minutes before NOW (2026-08-17T20:53:20Z).
            "submitted_at": "2026-08-17T20:43:20Z",
        });
        for (k, val) in extra.as_object().unwrap() {
            v[k] = val.clone();
        }
        raw_json(v)
    }

    /// The deadlock the function exists to break: a long's extended exit has
    /// rested past its fill window, holds the whole balance, and no stop guards
    /// the position. Reclaim it so the next sweep can re-arm.
    #[test]
    fn a_long_s_stale_extended_exit_is_reclaimed() {
        let orders = vec![exit_order(serde_json::json!({}))];
        assert_eq!(
            stale_extended_exit(&orders, "buy", NOW, MAX_AGE),
            Some("ord-1".to_string())
        );
    }

    /// A SHORT's exit is a buy. The reducing side inverts with the entry side,
    /// exactly as `protection_state` does.
    #[test]
    fn a_short_s_exit_is_a_buy_and_is_matched_on_that_side() {
        let orders = vec![exit_order(serde_json::json!({"side": "buy"}))];
        assert_eq!(
            stale_extended_exit(&orders, "sell", NOW, MAX_AGE),
            Some("ord-1".to_string())
        );
        // ...and the same order is NOT a long's exit.
        assert_eq!(stale_extended_exit(&orders, "buy", NOW, MAX_AGE), None);
    }

    /// The fill window. Cancelling before it elapses would break exits
    /// outright — the sweep runs many times per bar.
    #[test]
    fn an_exit_inside_its_fill_window_is_left_alone() {
        let orders = vec![exit_order(serde_json::json!({}))];
        let hour = 3600 * 1_000_000_000;
        assert_eq!(stale_extended_exit(&orders, "buy", NOW, hour), None);
    }

    /// **A stop is never cancelled here.** It is the protection the sweep
    /// exists to preserve, and this function runs at the exact moment the
    /// position looks unguarded — the worst possible moment to destroy one.
    #[test]
    fn a_stop_shaped_order_is_never_reclaimed() {
        for t in ["stop", "stop_limit", "trailing_stop"] {
            let orders = vec![exit_order(serde_json::json!({"type": t}))];
            assert_eq!(
                stale_extended_exit(&orders, "buy", NOW, MAX_AGE),
                None,
                "{t} must never be reclaimed"
            );
        }
    }

    /// A REGULAR-session order is not this deadlock and is not touched. Only an
    /// extended-hours order can rest unfilled long enough to cause it.
    #[test]
    fn a_regular_session_order_is_not_reclaimed() {
        let orders = vec![exit_order(serde_json::json!({"extended_hours": false}))];
        assert_eq!(stale_extended_exit(&orders, "buy", NOW, MAX_AGE), None);
    }

    /// A dead order reserves nothing, so cancelling it would be noise against
    /// the broker for no gain.
    #[test]
    fn a_terminal_order_is_not_reclaimed() {
        for st in ["filled", "canceled", "expired", "rejected"] {
            let orders = vec![exit_order(serde_json::json!({"status": st}))];
            assert_eq!(
                stale_extended_exit(&orders, "buy", NOW, MAX_AGE),
                None,
                "{st} must not be reclaimed"
            );
        }
    }

    /// An unreadable timestamp is not evidence of age. Leave it for another
    /// pass rather than cancel on a guess.
    #[test]
    fn an_unparseable_submitted_at_is_not_treated_as_stale() {
        for t in [serde_json::json!("not-a-time"), serde_json::json!(null)] {
            let orders = vec![exit_order(serde_json::json!({"submitted_at": t}))];
            assert_eq!(stale_extended_exit(&orders, "buy", NOW, MAX_AGE), None);
        }
    }

    /// A malformed element is skipped, never fatal — and must not hide a real
    /// stale exit sitting behind it in the list.
    #[test]
    fn a_malformed_order_is_skipped_and_does_not_mask_a_later_one() {
        let orders = vec![
            raw_json(serde_json::json!({"status": 12345})),
            exit_order(serde_json::json!({})),
        ];
        assert_eq!(
            stale_extended_exit(&orders, "buy", NOW, MAX_AGE),
            Some("ord-1".to_string())
        );
    }

    /// An unrecognised entry side cancels nothing, matching
    /// `protection_state`'s refusal to guess a reducing side.
    #[test]
    fn an_unknown_entry_side_reclaims_nothing() {
        let orders = vec![exit_order(serde_json::json!({}))];
        assert_eq!(stale_extended_exit(&orders, "hold", NOW, MAX_AGE), None);
    }

    /// A REAL extended-hours order, captured off the wire from Alpaca paper on
    /// 2026-08-21 (placed on `SPY` 20% below the touch so it could not fill,
    /// read back, cancelled). Not hand-written — LESSONS: the fabricated
    /// fixtures in the legacy system stayed green while real frames failed, and
    /// the `held`-leg bug of 2026-08-21 survived a unit test fed an order shape
    /// the vendor never emits.
    ///
    /// It pins the four field names and types the predicate depends on:
    /// `extended_hours` really is a JSON bool, `type` really is `"limit"`
    /// (alongside a separate `order_type`), `submitted_at` really carries
    /// NANOSECOND precision, and `order_class` is `""` rather than absent.
    const REAL_EXTENDED_ORDER: &str = r#"{"id":"6aac2c04-e790-4a45-9553-7a91d0fcc452","client_order_id":"d39edde5-efcb-4c16-b53a-79cc95e4a5f2","created_at":"2026-08-21T19:35:37.437682815Z","updated_at":"2026-08-21T19:35:37.442915703Z","submitted_at":"2026-08-21T19:35:37.441967982Z","filled_at":null,"expired_at":null,"canceled_at":null,"failed_at":null,"replaced_at":null,"replaced_by":null,"replaces":null,"asset_id":"b28f4066-5c6d-479b-a2af-85dc1a8f16fb","symbol":"SPY","asset_class":"us_equity","notional":null,"qty":"1","filled_qty":"0","filled_avg_price":null,"order_class":"","order_type":"limit","type":"limit","side":"buy","position_intent":"buy_to_open","time_in_force":"day","limit_price":"612.94","stop_price":null,"status":"new","extended_hours":true,"legs":null,"trail_percent":null,"trail_price":null,"hwm":null,"subtag":null,"source":null,"expires_at":"2026-08-22T00:00:00Z"}"#;

    #[test]
    fn a_real_captured_extended_order_is_recognised_as_a_stale_exit() {
        let orders =
            vec![
                serde_json::value::RawValue::from_string(REAL_EXTENDED_ORDER.to_string()).unwrap(),
            ];
        // Submitted 2026-08-21T19:35:37Z; ask an hour later.
        let now = 1_787_344_537_000_000_000;
        // A `sell` entry reduces with a `buy`, which is what this order is.
        assert_eq!(
            stale_extended_exit(&orders, "sell", now, 60 * 1_000_000_000),
            Some("6aac2c04-e790-4a45-9553-7a91d0fcc452".to_string())
        );
    }

    /// The same real frame, inside its fill window, is left alone — so the test
    /// above is passing on the age rule and not by accident.
    #[test]
    fn the_same_real_order_inside_its_window_is_left_alone() {
        let orders =
            vec![
                serde_json::value::RawValue::from_string(REAL_EXTENDED_ORDER.to_string()).unwrap(),
            ];
        let now = 1_787_344_537_000_000_000;
        assert_eq!(
            stale_extended_exit(&orders, "sell", now, 24 * 3600 * 1_000_000_000),
            None
        );
    }

    // --- expired_extended_orders: bounding a marketable limit's lifetime ---

    /// A second REAL captured frame, taken off the paper account 2026-08-21 at
    /// 19:10 ET — inside the after-hours session, which the other golden
    /// (placed 15:35 ET) is not. Captured, never hand-written: LESSONS.
    ///
    /// It pins the fact this whole module exists for. `time_in_force` is
    /// `day`, and Alpaca stamped **`expires_at: 2026-08-22T00:00:00Z`** — 20:00
    /// ET, the end of the EXTENDED session. A `day` order placed at 19:10 is
    /// therefore not bounded by the after-hours phase it was decided in, and
    /// the regular-hours golden above (submitted 15:35 ET) carries the SAME
    /// 20:00 ET expiry, so it too was minted to outlive the phase it was placed
    /// in and survive the 16:00 boundary. Boundary-crossing is not a hypothesis
    /// about this venue; it is stamped on the order.
    const REAL_AFTER_HOURS_ORDER: &str = r#"{"id":"abafc8c3-ab57-4d7c-806a-2503338f829b","client_order_id":"capy-11111111-2222-4333-8444-555555555555","created_at":"2026-08-21T23:10:31.653750481Z","updated_at":"2026-08-21T23:10:31.697575711Z","submitted_at":"2026-08-21T23:10:31.696021294Z","filled_at":null,"expired_at":null,"canceled_at":null,"failed_at":null,"replaced_at":null,"replaced_by":null,"replaces":null,"asset_id":"b0b6dd9d-8b9b-48a9-ba46-b9d54906e415","symbol":"AAPL","asset_class":"us_equity","notional":null,"qty":"1","filled_qty":"0","filled_avg_price":null,"order_class":"","order_type":"limit","type":"limit","side":"buy","position_intent":"buy_to_open","time_in_force":"day","limit_price":"250","stop_price":null,"status":"new","extended_hours":true,"legs":null,"trail_percent":null,"trail_price":null,"hwm":null,"subtag":null,"source":null,"expires_at":"2026-08-22T00:00:00Z"}"#;

    /// The captured after-hours order, asked at 20:05 ET — five minutes past
    /// the close of the phase it was placed in, and well inside a day-long age
    /// window so age cannot be what fires.
    #[test]
    fn a_real_after_hours_order_is_expired_once_its_phase_closes() {
        let orders =
            vec![
                serde_json::value::RawValue::from_string(REAL_AFTER_HOURS_ORDER.to_string())
                    .unwrap(),
            ];
        let got = expired_extended_orders(
            &orders,
            1_787_357_100_000_000_000,
            24 * 3600 * 1_000_000_000,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].reason, ExpiryReason::SessionEnded);
        assert_eq!(got[0].order_id, "abafc8c3-ab57-4d7c-806a-2503338f829b");
        assert_eq!(
            got[0].client_order_id,
            "capy-11111111-2222-4333-8444-555555555555"
        );
    }

    /// The same real frame two minutes after it was placed, still inside its
    /// own phase, is left alone — so the test above turns on the phase rule.
    #[test]
    fn the_same_after_hours_order_inside_its_phase_is_left_alone() {
        let orders =
            vec![
                serde_json::value::RawValue::from_string(REAL_AFTER_HOURS_ORDER.to_string())
                    .unwrap(),
            ];
        assert!(expired_extended_orders(
            &orders,
            1_787_353_920_000_000_000,
            24 * 3600 * 1_000_000_000
        )
        .is_empty());
    }

    fn golden_order() -> Vec<Box<serde_json::value::RawValue>> {
        vec![serde_json::value::RawValue::from_string(REAL_EXTENDED_ORDER.to_string()).unwrap()]
    }

    /// The age bound, on the captured frame. Submitted 15:35 ET; asked an hour
    /// later against a one-minute window.
    #[test]
    fn an_order_past_its_age_bound_is_expired_as_stale() {
        let got =
            expired_extended_orders(&golden_order(), 1_787_344_537_000_000_000, 60_000_000_000);
        assert_eq!(
            got,
            vec![ExpiredExtended {
                order_id: "6aac2c04-e790-4a45-9553-7a91d0fcc452".to_string(),
                client_order_id: "d39edde5-efcb-4c16-b53a-79cc95e4a5f2".to_string(),
                reason: ExpiryReason::Stale,
            }]
        );
    }

    /// The session bound, on the same captured frame: submitted 15:35 ET
    /// (Regular), asked at 16:35 ET (AfterHours) with a **day-long** age
    /// window, so age cannot be what fires. Without this bound the order would
    /// rest into a phase its price was never chosen for.
    #[test]
    fn an_order_whose_phase_ended_is_expired_inside_its_age_window() {
        let got = expired_extended_orders(
            &golden_order(),
            1_787_344_537_000_000_000,
            24 * 3600 * 1_000_000_000,
        );
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].reason, ExpiryReason::SessionEnded);
    }

    /// Inside BOTH bounds, nothing happens — so the two tests above are
    /// passing on their rules rather than on the fixture always matching.
    #[test]
    fn an_order_inside_both_bounds_is_left_alone() {
        // Ten seconds after submission, same phase, day-long window.
        let now = 1_787_340_947_000_000_000;
        assert!(
            expired_extended_orders(&golden_order(), now, 24 * 3600 * 1_000_000_000).is_empty()
        );
    }

    /// **The exact bug.** A pre-market entry placed at 09:29 ET is two minutes
    /// old at the 09:30 open — well inside the five-minute age bound — and a
    /// `day` order is not bounded by the session. Only the phase rule catches
    /// this one, and it is the window in which a stale decision fills.
    #[test]
    fn a_pre_market_order_is_expired_the_moment_the_regular_session_opens() {
        // Submitted 09:29 ET; now 09:31 ET, two minutes later.
        let orders = vec![exit_order(
            serde_json::json!({"submitted_at": "2026-08-17T13:29:00Z"}),
        )];
        let got = expired_extended_orders(&orders, 1_786_973_460_000_000_000, MAX_AGE);
        assert_eq!(got.len(), 1, "{got:?}");
        assert_eq!(got[0].reason, ExpiryReason::SessionEnded);
        // ...and a minute BEFORE the open it is still the bot's own order to
        // work, untouched.
        assert!(expired_extended_orders(&orders, 1_786_973_340_000_000_000, MAX_AGE).is_empty());
    }

    /// The floor: only live extended-hours LIMITS are candidates. A filled
    /// order, a regular-hours order, and a stop are each left alone — none is
    /// a thing this may cancel.
    #[test]
    fn only_live_extended_limits_are_candidates() {
        for disqualifying in [
            serde_json::json!({"status": "filled"}),
            serde_json::json!({"status": "canceled"}),
            serde_json::json!({"extended_hours": false}),
            serde_json::json!({"type": "stop"}),
        ] {
            let orders = vec![exit_order(disqualifying.clone())];
            assert!(
                expired_extended_orders(&orders, NOW, MAX_AGE).is_empty(),
                "{disqualifying} should not be a candidate"
            );
        }
        // The same helper WITHOUT any disqualifier is expired, so the loop
        // above is not passing because the fixture never matches.
        assert_eq!(
            expired_extended_orders(&[exit_order(serde_json::json!({}))], NOW, MAX_AGE).len(),
            1
        );
    }

    /// An unreadable `submitted_at` is left alone rather than cancelled on a
    /// guess: neither bound can be evaluated, and cancelling a live order on
    /// unparseable input is worse than leaving it for the next pass.
    #[test]
    fn an_unparseable_submitted_at_is_left_alone() {
        let orders = vec![exit_order(
            serde_json::json!({"submitted_at": "not a time"}),
        )];
        assert!(expired_extended_orders(&orders, NOW, MAX_AGE).is_empty());
    }

    /// Protecting a LONG sells, with the limit BELOW the stop so the order can
    /// still fill while price is falling through it.
    #[test]
    fn a_long_is_protected_by_a_sell_with_the_limit_below_the_stop() {
        let p = plan("buy", d("0.5"), d("60000"), Decimal::from(50)).unwrap();
        assert_eq!(p.side, "sell");
        assert_eq!(p.qty, d("0.5"));
        assert_eq!(p.stop_price, d("60000"));
        assert_eq!(p.limit_price, d("59700.0"), "60000 * (1 - 0.005)");
        assert!(
            p.limit_price < p.stop_price,
            "a sell limit above the stop could not fill in a fall"
        );
    }

    /// Protecting a SHORT buys, with the limit ABOVE the stop. This is where
    /// the sign errors live -- B4-C1 is the standing reminder that the short
    /// path gets less exercise than the long one.
    #[test]
    fn a_short_is_protected_by_a_buy_with_the_limit_above_the_stop() {
        let p = plan("sell", d("2"), d("100"), Decimal::from(50)).unwrap();
        assert_eq!(p.side, "buy");
        assert_eq!(p.limit_price, d("100.500"), "100 * (1 + 0.005)");
        assert!(
            p.limit_price > p.stop_price,
            "a buy limit below the stop could not fill in a rise"
        );
    }

    /// Nothing to protect: no order, rather than a zero-quantity one the broker
    /// would reject anyway.
    #[test]
    fn nothing_is_planned_when_there_is_nothing_to_protect() {
        assert!(plan("buy", Decimal::ZERO, d("100"), Decimal::from(50)).is_none());
        assert!(plan("buy", d("-1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("buy", d("1"), Decimal::ZERO, Decimal::from(50)).is_none());
        assert!(plan("buy", d("1"), d("-5"), Decimal::from(50)).is_none());
    }

    /// An unrecognized side is refused rather than guessed. Guessing wrong
    /// would place an order that DOUBLES the position instead of closing it.
    #[test]
    fn an_unknown_entry_side_is_refused_not_guessed() {
        assert!(plan("", d("1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("BUY", d("1"), d("100"), Decimal::from(50)).is_none());
        assert!(plan("short", d("1"), d("100"), Decimal::from(50)).is_none());
    }

    /// A zero offset is legal and means "limit exactly at the stop" — the
    /// tightest, least fillable setting. It must not be silently rewritten.
    #[test]
    fn a_zero_offset_puts_the_limit_exactly_at_the_stop() {
        let p = plan("buy", d("1"), d("100"), Decimal::ZERO).unwrap();
        assert_eq!(p.limit_price, d("100"));
    }

    #[test]
    fn the_body_is_a_standalone_stop_limit_gtc_with_decimal_strings() {
        let p = plan("buy", d("0.5"), d("60000"), Decimal::from(50)).unwrap();
        let body = to_alpaca_body(&p, "BTCUSD", "capy-x-prot-0", AssetClass::Crypto);
        // Assert the WIRE body — what the broker receives — not the struct.
        let body = serde_json::to_value(&body).expect("protective order serializes");

        assert_eq!(body["symbol"], "BTCUSD");
        assert_eq!(
            body["type"], "stop_limit",
            "a plain `stop` is refused for crypto"
        );
        assert_eq!(
            body["time_in_force"], "gtc",
            "a crypto close is rejected with `day`, and an expiring stop stops protecting"
        );
        assert_eq!(body["side"], "sell");
        assert_eq!(body["qty"], "0.5");
        assert_eq!(body["stop_price"], "60000");
        // Scale is preserved verbatim, trailing zeros and all -- the wire
        // carries the Decimal's own string form, never a reformatted float.
        assert_eq!(body["limit_price"], "59700.000");
        assert!(
            body.get("order_class").is_none(),
            "standalone, never an advanced order class -- that is what crypto refuses"
        );
    }

    /// The stop is sized to what the BROKER will let us sell. Alpaca fee-shaves
    /// a crypto buy, so a stop for the full filled quantity is rejected with
    /// `insufficient balance` and the position is left unprotected -- observed
    /// live on 2026-08-04, not hypothesised.
    #[test]
    fn the_protective_quantity_is_clamped_to_what_the_broker_holds() {
        // The live case: 0.0002 filled, 0.0001995 available after fees.
        assert_eq!(
            protective_qty(d("0.0002"), d("0.0001995")),
            d("0.0001995"),
            "a stop for the full fill is rejected outright"
        );
        // A short position reports a NEGATIVE available; magnitude is what counts.
        assert_eq!(protective_qty(d("5"), d("-5")), d("5"));
        assert_eq!(protective_qty(d("5"), d("-4.5")), d("4.5"));
        // Never the broker figure alone: protecting more than this entry bought
        // would sell units belonging to something else.
        assert_eq!(
            protective_qty(d("3"), d("10")),
            d("3"),
            "the ledger caps it from above"
        );
        // Nothing available: nothing to protect, and `plan` refuses a zero qty.
        assert_eq!(protective_qty(d("5"), Decimal::ZERO), Decimal::ZERO);
    }

    /// The side codes round-trip, and an unknown code stays unknown all the way
    /// into `plan`'s refusal rather than defaulting to a direction.
    #[test]
    fn side_codes_map_back_and_an_unknown_code_is_refused() {
        assert_eq!(side_str(1), "buy");
        assert_eq!(side_str(2), "sell");
        for unknown in [0i16, 3, -1] {
            assert_eq!(side_str(unknown), "");
            assert!(
                plan(side_str(unknown), d("1"), d("100"), Decimal::ZERO).is_none(),
                "code {unknown} must reach a refusal, not a guessed side"
            );
        }
    }

    /// Only a terminal entry is protected. A partial fill is a live, unprotected
    /// position -- but protecting it would size the one-shot stop to a quantity
    /// the entry is still growing past, and the shared key means it could never
    /// be resized. Under-protected-but-looking-protected is the worse failure.
    #[test]
    fn only_a_terminal_entry_with_a_real_fill_is_protected() {
        assert!(should_protect(Status::Filled, d("0.5")));
        // Partially filled then canceled/expired: terminal, real position, protect.
        assert!(should_protect(Status::Canceled, d("3")));
        assert!(should_protect(Status::Expired, d("3")));

        assert!(
            !should_protect(Status::PartiallyFilled, d("3")),
            "still growing -- a one-shot stop would be pinned to the wrong size"
        );
        assert!(!should_protect(Status::Accepted, d("0")));
        assert!(!should_protect(Status::New, d("0")));
        assert!(!should_protect(Status::Unspecified, d("1")));

        // Terminal but nothing filled: no position exists, so nothing to protect.
        assert!(!should_protect(Status::Canceled, Decimal::ZERO));
        assert!(!should_protect(Status::Rejected, Decimal::ZERO));
        assert!(!should_protect(Status::Filled, Decimal::ZERO));
    }

    /// The protective order's key is derived from the entry's, so every retry
    /// path -- the fill trigger firing twice, or the sweep racing it -- lands on
    /// the same key and the broker dedups it.
    #[test]
    fn the_protective_key_is_derived_from_the_entry_key_and_the_attempt() {
        assert_eq!(protective_client_order_id("capy-abc", 0), "capy-abc-prot-0");
        assert_eq!(
            protective_client_order_id("capy-abc", 0),
            protective_client_order_id("capy-abc", 0),
            "stable within an attempt -- this is what dedups two concurrent placers"
        );
        // ...and DIFFERENT across attempts. Alpaca reserves a client_order_id
        // even after its order is cancelled, so reusing attempt 0's key after a
        // cancel is refused as a duplicate -- and the recovery path then
        // resolved the CANCELLED order and recorded it as live protection
        // (observed live 2026-08-04). Without this, a re-armed position could
        // never actually be re-protected.
        assert_ne!(
            protective_client_order_id("capy-abc", 0),
            protective_client_order_id("capy-abc", 1),
            "a re-armed position must be able to get a NEW broker order"
        );
        assert_eq!(protective_client_order_id("capy-abc", 2), "capy-abc-prot-2");
    }

    fn raw(json_text: &str) -> Box<serde_json::value::RawValue> {
        serde_json::value::RawValue::from_string(json_text.to_string()).unwrap()
    }

    /// An ATTACHED bracket's stop leg is created by Alpaca and carries its own
    /// `client_order_id`, never our derived `-prot-N` key. So protection is
    /// recognised STRUCTURALLY -- a live, stop-shaped order on the side that
    /// reduces the position -- because matching on our key would see an equity
    /// bracket as unprotected and place a second stop on top of it.
    #[test]
    fn a_live_bracket_stop_leg_protects_a_long() {
        let orders = vec![raw(
            r#"{"id":"alpaca-made-this","status":"new","type":"stop","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Protected
        );
    }

    /// The ghost-row half of `F-7`. Two BTC entries from 2026-08-17 sat in
    /// `ProtectStats { wanted: 2, not_settled: 2 }` indefinitely because a
    /// closed position looks identical to a settling one through the old
    /// metadata-only predicate. No position means no exposure -- and the
    /// sweep must be able to RETIRE the row, not re-examine it forever.
    #[test]
    fn a_closed_position_has_nothing_to_protect() {
        assert_eq!(
            protection_state(&[], Decimal::ZERO, "buy", TOL),
            ProtectionState::NoPosition
        );
    }

    /// A bracket has TWO legs and only one of them protects. `close_position`
    /// cancels legs, and a take-profit that outlives its stop leaves the
    /// position naked -- so a resting `limit` must never read as protection.
    #[test]
    fn a_surviving_take_profit_leg_is_not_protection() {
        let orders = vec![raw(
            r#"{"id":"tp","status":"new","type":"limit","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// Alpaca reserves a `client_order_id` after cancellation and keeps
    /// answering for the dead order (2026-08-04). A cancelled stop is not a
    /// stop.
    #[test]
    fn a_cancelled_stop_does_not_protect() {
        let orders = vec![raw(
            r#"{"id":"dead","status":"canceled","type":"stop","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// A SHORT is guarded by a BUY. Getting this backwards would read a short's
    /// real stop as absent and stack a second one onto it.
    #[test]
    fn a_short_is_protected_by_a_live_buy_stop() {
        let orders = vec![raw(
            r#"{"id":"s","status":"new","type":"stop","side":"buy","qty":"9"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("-9"), "sell", TOL),
            ProtectionState::Protected
        );
        // ...and the same order does NOT protect a long: an entry-side stop is
        // someone else's order, not this position's guard.
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// A malformed element is skipped, never fatal -- and never counted as
    /// protection (`cancel_scope` sets the same precedent).
    #[test]
    fn a_malformed_order_is_skipped_and_never_counts_as_protection() {
        let orders = vec![raw(r#""not an object""#)];
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// Re-arming an EQUITY must not inherit crypto's compromise. `stop_limit`
    /// exists here only because Alpaca refuses a plain `stop` for crypto, and
    /// its limit can miss a gap-down entirely -- the one scenario a stop is
    /// for. Equities take a plain `stop`, which is exactly what an attached
    /// bracket leg already is.
    #[test]
    fn an_equity_protective_stop_is_a_plain_stop_with_no_limit() {
        let p = plan("buy", d("9"), d("116.40"), Decimal::from(50)).unwrap();
        let body = to_alpaca_body(&p, "SOXL", "capy-x-prot-1", AssetClass::UsEquity);
        // Assert the WIRE body — what the broker receives — not the struct.
        let body = serde_json::to_value(&body).expect("protective order serializes");
        assert_eq!(body["type"], "stop", "a gap must not be able to skip it");
        assert_eq!(body["time_in_force"], "gtc");
        assert_eq!(body["stop_price"], "116.40");
        assert!(
            body.get("limit_price").is_none(),
            "a limit price is what lets a fast move step over the stop"
        );
    }

    /// #79, closed at the broker. Measured live 2026-09-16 on a flat AAPL
    /// account: a `sell stop` WITHOUT an intent was accepted and labelled
    /// `sell_to_open` -- the stray short-opening stop -- while the same order
    /// with `position_intent: sell_to_close` was refused `422 42210000 position
    /// intent mismatch`. So an equity protective stop says it closes, and the
    /// broker refuses it if there is nothing left to close.
    #[test]
    fn an_equity_protective_stop_declares_that_it_closes() {
        let long = plan("buy", d("9"), d("116.40"), Decimal::from(50)).unwrap();
        let body = serde_json::to_value(to_alpaca_body(
            &long,
            "AAPL",
            "capy-x-prot-0",
            AssetClass::UsEquity,
        ))
        .unwrap();
        assert_eq!(body["position_intent"], "sell_to_close");

        let short = plan("sell", d("9"), d("116.40"), Decimal::from(50)).unwrap();
        let body = serde_json::to_value(to_alpaca_body(
            &short,
            "AAPL",
            "capy-x-prot-0",
            AssetClass::UsEquity,
        ))
        .unwrap();
        assert_eq!(body["position_intent"], "buy_to_close");
    }

    /// Crypto cannot be shorted, and the intent was only measured on equities:
    /// the crypto stop body is left exactly as it was proven live.
    #[test]
    fn a_crypto_protective_stop_carries_no_intent() {
        let long = plan("buy", d("0.04"), d("73000"), Decimal::from(50)).unwrap();
        let body = serde_json::to_value(to_alpaca_body(
            &long,
            "BTC/USD",
            "capy-x-prot-0",
            AssetClass::Crypto,
        ))
        .unwrap();
        assert!(body.get("position_intent").is_none(), "{body}");
    }
    /// A bracket's stop leg is `held` while its take-profit is `new`. `held` is
    /// in `is_live_order_status`'s allow-list, so the PREDICATE was always
    /// right -- the bug was the query that fed it (`status=open` drops `held`).
    /// This pins the predicate half so a future query change cannot quietly
    /// re-break it. Measured live 2026-08-21 on a real SOXL bracket.
    #[test]
    fn a_held_bracket_stop_leg_protects_the_position() {
        let orders = vec![
            raw(r#"{"id":"tp","status":"new","type":"limit","side":"sell","qty":"2"}"#),
            raw(r#"{"id":"sl","status":"held","type":"stop","side":"sell","qty":"2"}"#),
        ];
        assert_eq!(
            protection_state(&orders, d("2"), "buy", TOL),
            ProtectionState::Protected
        );
        // And the take-profit ALONE is still not protection -- if the stop leg
        // is gone, a resting limit above the market guards nothing.
        assert_eq!(
            protection_state(&orders[..1], d("2"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    // --- #94: protection must cover the QUANTITY, not merely exist ---

    /// #94. Two PostFill entries on BTC; entry 2's stop never got placed. Entry
    /// 1's stop covers only entry 1's quantity, but a quantity-blind check read
    /// the position as guarded, zeroed `protective_stops_pending`, and left entry
    /// 2's quantity naked with no warning.
    #[test]
    fn a_stop_covering_part_of_the_position_does_not_protect_it() {
        let orders = vec![raw(
            r#"{"id":"s1","status":"new","type":"stop_limit","side":"sell","qty":"0.02"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("0.05"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// Crypto buys are fee-shaved, so a stop sized against `qty_available` can
    /// sit a hair under the position. That is protection, not a gap to arm
    /// forever with sub-minimum dust orders.
    #[test]
    fn a_stop_within_the_dust_tolerance_protects_the_position() {
        let orders = vec![raw(
            r#"{"id":"s1","status":"new","type":"stop_limit","side":"sell","qty":"0.0399"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("0.04"), "buy", TOL),
            ProtectionState::Protected
        );
    }

    /// A whole share short is never dust.
    #[test]
    fn an_equity_stop_one_share_short_does_not_protect() {
        let orders = vec![raw(
            r#"{"id":"s1","status":"new","type":"stop","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("10"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// Stops add up, and only their UNFILLED remainder guards anything.
    #[test]
    fn coverage_is_the_sum_of_unfilled_stop_quantity() {
        let two = vec![
            raw(r#"{"id":"a","status":"new","type":"stop","side":"sell","qty":"4"}"#),
            raw(r#"{"id":"b","status":"held","type":"stop","side":"sell","qty":"6"}"#),
        ];
        assert_eq!(
            protection_state(&two, d("10"), "buy", TOL),
            ProtectionState::Protected
        );
        let partly_filled = vec![raw(
            r#"{"id":"a","status":"partially_filled","type":"stop","side":"sell","qty":"10","filled_qty":"6"}"#,
        )];
        assert_eq!(
            protection_state(&partly_filled, d("10"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// A stop whose quantity cannot be read guards an unknown amount: it counts
    /// for nothing (fail toward Unprotected, as everywhere in this module).
    #[test]
    fn a_stop_without_a_readable_qty_counts_for_nothing() {
        let orders = vec![raw(
            r#"{"id":"s","status":"new","type":"stop","side":"sell"}"#,
        )];
        assert_eq!(
            protection_state(&orders, d("9"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// A row whose OWN recorded stop is live has done its part: the coverage gap
    /// belongs to another row, and re-placing on this row's key would only be
    /// refused as a duplicate.
    #[test]
    fn a_row_with_its_own_live_stop_holds_even_if_coverage_is_short() {
        let orders = vec![raw(
            r#"{"id":"prot-0","status":"new","type":"stop_limit","side":"sell","qty":"0.02"}"#,
        )];
        assert_eq!(
            sweep_verdict(
                &orders,
                d("0.05"),
                "buy",
                Some(("prot-0", Live)),
                d("9"),
                TOL
            ),
            SweepVerdict::BrokerHolds
        );
    }

    // --- sweep_verdict: what the sweep does with one row (#76, #79, #80) ---

    use RecordedStop::{Dead, Filled, Live};

    /// Deferred from the #119 review. The recorded stop was sized below the
    /// entry (part of the balance was reserved when it was placed) and filled.
    /// Only part of the trade ended: retiring the row left the remainder naked
    /// with no row left to protect it.
    #[test]
    fn a_stop_that_filled_for_part_of_the_entry_re_arms_the_remainder() {
        assert_eq!(
            sweep_verdict(
                &[],
                d("4"),
                "buy",
                Some((
                    "prot-0",
                    Filled {
                        filled_qty: Some(d("6"))
                    }
                )),
                d("10"),
                TOL
            ),
            SweepVerdict::Arm {
                clear_dead: Some("prot-0".to_string())
            }
        );
    }

    /// Crypto fee-shave: the stop was sized against the shaved balance, a hair
    /// under the ledger's filled quantity. That filled stop ended the trade.
    #[test]
    fn a_stop_that_filled_within_the_dust_tolerance_retires_the_row() {
        assert!(matches!(
            sweep_verdict(
                &[],
                d("0.0001"),
                "buy",
                Some((
                    "prot-0",
                    Filled {
                        filled_qty: Some(d("0.0399"))
                    }
                )),
                d("0.04"),
                TOL
            ),
            SweepVerdict::Retire(_)
        ));
    }

    /// #80. A buy-entry row facing a SHORT broker position: that long trade is
    /// over, and the short belongs to something else. Sizing a sell stop from
    /// `abs(qty)` would add to the short when it triggered.
    #[test]
    fn a_long_entry_row_facing_a_short_position_is_retired() {
        assert!(matches!(
            sweep_verdict(&[], d("-9"), "buy", None, d("9"), TOL),
            SweepVerdict::Retire(_)
        ));
    }

    #[test]
    fn a_short_entry_row_facing_a_long_position_is_retired() {
        assert!(matches!(
            sweep_verdict(&[], d("9"), "sell", None, d("9"), TOL),
            SweepVerdict::Retire(_)
        ));
    }

    #[test]
    fn a_flat_position_is_retired() {
        assert!(matches!(
            sweep_verdict(&[], Decimal::ZERO, "buy", None, d("9"), TOL),
            SweepVerdict::Retire(_)
        ));
    }

    /// A resting market close is not protection. The sweep reads orders BEFORE
    /// the position, so a close that is still resting has already reserved the
    /// quantity (`qty_available` 0, nothing placed) and one that filled in
    /// between reads flat (retired) -- the verdict itself stays `Arm`.
    #[test]
    fn a_resting_market_close_is_not_protection() {
        let orders = vec![raw(
            r#"{"id":"close","status":"new","type":"market","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            sweep_verdict(&orders, d("9"), "buy", None, d("9"), TOL),
            SweepVerdict::Arm { clear_dead: None }
        );
    }

    /// #76. The recorded stop was cancelled by something other than Close
    /// (panic, cancel-all, the broker). The record must be cleared so a new key
    /// can be placed -- otherwise the row is invisible forever.
    #[test]
    fn a_dead_recorded_stop_is_cleared_and_re_armed() {
        assert_eq!(
            sweep_verdict(&[], d("0.04"), "buy", Some(("prot-0", Dead)), d("9"), TOL),
            SweepVerdict::Arm {
                clear_dead: Some("prot-0".to_string())
            }
        );
    }

    #[test]
    fn a_live_recorded_stop_holds() {
        let orders = vec![raw(
            r#"{"id":"prot-0","status":"new","type":"stop","side":"sell","qty":"9"}"#,
        )];
        assert_eq!(
            sweep_verdict(&orders, d("9"), "buy", Some(("prot-0", Live)), d("9"), TOL),
            SweepVerdict::BrokerHolds
        );
    }

    /// Live by a by-id lookup (e.g. fallen out of the newest-orders page) even
    /// though it is not in the list: never clear a record the broker says is
    /// live -- the row holds (#94: its own stop has done its part).
    #[test]
    fn a_live_recorded_stop_is_never_cleared() {
        assert_eq!(
            sweep_verdict(&[], d("9"), "buy", Some(("prot-0", Live)), d("9"), TOL),
            SweepVerdict::BrokerHolds
        );
    }

    /// The recorded stop FILLED: this entry's trade ended at its stop. A
    /// position that exists now belongs to a later trade, and re-arming this
    /// row would guard it at a stale price and size.
    #[test]
    fn a_filled_recorded_stop_retires_the_row_even_if_a_position_exists() {
        assert!(matches!(
            sweep_verdict(
                &[],
                d("5"),
                "buy",
                Some((
                    "prot-0",
                    Filled {
                        filled_qty: Some(d("5"))
                    }
                )),
                d("5"),
                TOL
            ),
            SweepVerdict::Retire(_)
        ));
    }

    #[test]
    fn a_recorded_stop_is_classified_from_the_symbols_orders() {
        let orders = vec![
            raw(r#"{"id":"a","status":"held","type":"stop","side":"sell"}"#),
            raw(r#"{"id":"b","status":"filled","type":"stop","side":"sell","filled_qty":"9"}"#),
            raw(r#"{"id":"c","status":"canceled","type":"stop","side":"sell"}"#),
            raw(r#"{"id":"d","status":"expired","type":"stop","side":"sell"}"#),
        ];
        assert_eq!(recorded_stop_in(&orders, "a"), Some(Live));
        assert_eq!(
            recorded_stop_in(&orders, "b"),
            Some(Filled {
                filled_qty: Some(d("9"))
            })
        );
        assert_eq!(recorded_stop_in(&orders, "c"), Some(Dead));
        assert_eq!(recorded_stop_in(&orders, "d"), Some(Dead));
        // Not listed is NOT dead: an old live GTC stop can fall out of the
        // newest-500 page on a busy symbol. The caller looks it up by id.
        assert_eq!(recorded_stop_in(&orders, "zzz"), None);
    }

    /// Including recorded rows in the sweep exposes GHOST rows: an entry whose
    /// stop was cancelled outside Close and whose trade later closed without a
    /// sweep seeing it flat. If a NEW position opens on that instrument, the
    /// ghost must not arm it at its own stale stop. Rows arrive oldest first.
    #[test]
    fn an_older_row_is_superseded_by_a_newer_filled_entry_on_the_same_instrument_and_side() {
        let rows = [
            ("SOXS.US", 1, true), // 09-04 ghost
            ("SOXL.US", 1, true),
            ("SOXS.US", 1, true), // today's filled entry
            ("SOXS.US", 2, true), // a short entry is a different intent
        ];
        assert_eq!(superseded(&rows), vec![true, false, false, false]);
    }

    /// Review finding: an UNFILLED newer entry (resting, or expired with zero
    /// fill) opened nothing. Letting it supersede would leave the older row's
    /// live position unguarded for as long as that row lingers.
    #[test]
    fn an_unfilled_newer_entry_does_not_supersede() {
        let rows = [("AAPL.US", 1, true), ("AAPL.US", 1, false)];
        assert_eq!(superseded(&rows), vec![false, false]);
    }

    #[test]
    fn nothing_is_superseded_without_a_newer_same_side_entry() {
        assert_eq!(superseded(&[("AAPL.US", 1, true)]), vec![false]);
        assert!(superseded(&[]).is_empty());
    }

    /// #162: a superseded row arms at the NEWEST filled same-side row's level,
    /// not merely the next one's.
    #[test]
    fn the_superseding_row_is_the_newest_filled_one_on_the_same_side() {
        let rows = [
            ("BTC-USD.X", 1, true),
            ("BTC-USD.X", 1, true),
            ("BTC-USD.X", 2, true),
            ("BTC-USD.X", 1, true),
            ("BTC-USD.X", 1, false), // resting: not the current intent
        ];
        assert_eq!(
            superseding_row(&rows),
            vec![Some(3), Some(3), None, None, None]
        );
    }

    fn stop_order(
        side: &str,
        qty: &str,
        filled: &str,
        status: &str,
    ) -> Box<serde_json::value::RawValue> {
        raw_json(serde_json::json!({
            "id": format!("{side}-{qty}"), "type": "stop_limit", "side": side,
            "qty": qty, "filled_qty": filled, "status": status
        }))
    }

    #[test]
    fn uncovered_is_the_position_less_live_reducing_stops() {
        let orders = [
            stop_order("sell", "0.004", "0", "new"),
            stop_order("sell", "0.01", "0.004", "partially_filled"),
            stop_order("sell", "5", "0", "canceled"), // dead: covers nothing
            stop_order("buy", "5", "0", "new"),       // wrong side for a long
        ];
        assert_eq!(uncovered_qty(&orders, d("0.02"), "buy"), d("0.010"));
    }

    #[test]
    fn a_short_is_uncovered_by_its_live_buy_stops_only() {
        let orders = [
            stop_order("buy", "1.5", "0", "held"),
            stop_order("sell", "9", "0", "new"),
        ];
        assert_eq!(uncovered_qty(&orders, d("-2"), "sell"), d("0.5"));
    }

    #[test]
    fn nothing_is_uncovered_on_a_flat_or_opposite_position() {
        assert_eq!(uncovered_qty(&[], Decimal::ZERO, "buy"), Decimal::ZERO);
        // #80: a long entry facing a SHORT position protects nothing.
        assert_eq!(uncovered_qty(&[], d("-3"), "buy"), Decimal::ZERO);
        assert_eq!(uncovered_qty(&[], d("3"), "sell"), Decimal::ZERO);
        assert_eq!(uncovered_qty(&[], d("3"), "hold"), Decimal::ZERO);
    }

    #[test]
    fn over_coverage_leaves_nothing_uncovered_rather_than_a_negative() {
        let orders = [stop_order("sell", "3", "0", "new")];
        assert_eq!(uncovered_qty(&orders, d("2"), "buy"), Decimal::ZERO);
    }

    #[test]
    fn the_arm_quantity_is_the_least_of_fill_balance_and_exposure() {
        // A short's balance does not shrink as buy stops rest (#162).
        assert_eq!(arm_qty(d("1"), d("-2"), d("0.5")), d("0.5"));
        // A fee-shaved crypto balance.
        assert_eq!(
            arm_qty(d("0.0004"), d("0.000399"), d("0.000399")),
            d("0.000399")
        );
        // A row never covers more than its own fill.
        assert_eq!(arm_qty(d("0.01"), d("0.016"), d("0.016")), d("0.01"));
        assert_eq!(arm_qty(d("1"), d("1"), Decimal::ZERO), Decimal::ZERO);
    }

    // --- F-20: a still-filling bracket/OTO entry's stop leg is dormant ---

    /// The captured `status=all` frames of one advanced-order group in
    /// `tests/fixtures/alpaca_orders.json`, keyed by its `created_at`, as
    /// `[parent, take_profit, stop_loss]`. Every captured group's three
    /// members share that `created_at` byte for byte -- the pairing key.
    fn captured_group(created_at: &str) -> [serde_json::Value; 3] {
        let all: Vec<serde_json::Value> =
            serde_json::from_str(include_str!("../../../tests/fixtures/alpaca_orders.json"))
                .unwrap();
        let members: Vec<serde_json::Value> = all
            .into_iter()
            .filter(|o| o["created_at"] == created_at)
            .collect();
        assert_eq!(members.len(), 3, "{created_at}: parent and both legs");
        let pick = |side: &str, ty: &str| {
            members
                .iter()
                .find(|o| o["side"] == side && o["type"] == ty)
                .cloned()
                .unwrap()
        };
        let parent = pick("buy", "limit");
        let tp = pick("sell", "limit");
        let sl = pick("sell", "stop");
        for o in [&parent, &tp, &sl] {
            assert_eq!(o["order_class"], "bracket");
        }
        [parent, tp, sl]
    }

    const TQQQ: &str = "2026-06-25T02:39:12.423592Z";
    const AAPL_1: &str = "2026-06-25T01:16:24.76502Z";
    const AAPL_2: &str = "2026-06-25T01:19:02.285326Z";
    const NVDA: &str = "2026-06-25T02:58:22.796066Z";

    /// Re-key a captured frame in the fields a scenario needs and no others:
    /// status, quantity, filled quantity, symbol.
    fn rekey(mut o: serde_json::Value, status: &str, qty: &str, filled: &str) -> serde_json::Value {
        o["status"] = serde_json::json!(status);
        o["qty"] = serde_json::json!(qty);
        o["filled_qty"] = serde_json::json!(filled);
        o["symbol"] = serde_json::json!("AAPL");
        o
    }

    /// A captured group re-keyed: the parent's status, quantity and fill, and
    /// each leg's status (legs carry the parent's quantity, unfilled).
    fn bracket(
        created_at: &str,
        parent: (&str, &str, &str),
        tp_status: &str,
        sl_status: &str,
    ) -> Vec<serde_json::Value> {
        let [p, tp, sl] = captured_group(created_at);
        let (status, qty, filled) = parent;
        vec![
            rekey(p, status, qty, filled),
            rekey(tp, tp_status, qty, "0"),
            rekey(sl, sl_status, qty, "0"),
        ]
    }

    /// The short mirror of a captured frame: its side and position intent
    /// flipped. No short bracket has been captured, so the short cases use
    /// this; every other field is the captured frame's.
    fn mirrored(mut o: serde_json::Value) -> serde_json::Value {
        let flip = |v: &str| {
            match v {
                "buy" => "sell",
                "sell" => "buy",
                "buy_to_open" => "sell_to_open",
                "sell_to_open" => "buy_to_open",
                "sell_to_close" => "buy_to_close",
                "buy_to_close" => "sell_to_close",
                other => other,
            }
            .to_string()
        };
        for k in ["side", "position_intent"] {
            if let Some(v) = o[k].as_str().map(flip) {
                o[k] = serde_json::json!(v);
            }
        }
        o
    }

    fn without_created_at(mut o: serde_json::Value) -> serde_json::Value {
        o.as_object_mut().unwrap().remove("created_at");
        o
    }

    fn page(orders: &[serde_json::Value]) -> Vec<Box<serde_json::value::RawValue>> {
        orders.iter().cloned().map(raw_json).collect()
    }

    /// The bug. A bracket BUY LIMIT rests (parent `new`, both legs `held`):
    /// its full-size stop leg is listed, but it will not trigger until the
    /// parent fills, so it guards nothing. The sweep read it as covering.
    #[test]
    fn a_resting_bracket_s_stop_leg_is_dormant_not_protection() {
        let orders = page(&bracket(TQQQ, ("new", "13", "0"), "held", "held"));
        assert_eq!(
            coverage(&orders, "buy"),
            Some(Coverage {
                active: Decimal::ZERO,
                dormant: d("13"),
                pending_fill: Decimal::ZERO,
                unpaired_parents: 0,
            })
        );
        assert_eq!(
            protection_state(&orders, d("13"), "buy", TOL),
            ProtectionState::Unprotected
        );
        // Still listed: the display shows it, it just does not count.
        assert_eq!(live_stops(&orders, "buy").unwrap().len(), 1);
        // A settled position on the same symbol is armable in full.
        assert_eq!(uncovered_qty(&orders, d("2"), "buy"), d("2"));
        assert_eq!(armable_qty(&orders, d("2"), "buy"), d("2"));
    }

    /// The sweep's own verdict on it: a row whose recorded stop is dead
    /// beside a resting bracket arms, clearing the dead record. Before
    /// `F-20` the dormant leg read as `BrokerHolds` and nothing was placed.
    #[test]
    fn a_resting_bracket_does_not_mask_a_dead_recorded_stop() {
        let orders = page(&bracket(AAPL_1, ("new", "2", "0"), "held", "held"));
        assert_eq!(
            sweep_verdict(&orders, d("2"), "buy", Some(("x-stop", Dead)), d("2"), TOL),
            SweepVerdict::Arm {
                clear_dead: Some("x-stop".to_string())
            }
        );
    }

    /// A partly filled parent: its leg is still dormant, and the shares it has
    /// already filled are PENDING -- uncovered now, covered by the leg the
    /// moment the entry completes. They are not armable.
    #[test]
    fn a_partly_filled_parent_s_fill_is_pending_not_armable() {
        let orders = page(&bracket(
            TQQQ,
            ("partially_filled", "13", "5"),
            "held",
            "held",
        ));
        let cov = coverage(&orders, "buy").unwrap();
        assert_eq!(
            (cov.active, cov.dormant, cov.pending_fill),
            (d("0"), d("13"), d("5"))
        );
        assert_eq!(
            protection_state(&orders, d("5"), "buy", TOL),
            ProtectionState::Unprotected,
            "a pending fill is never read as protected"
        );
        assert_eq!(uncovered_qty(&orders, d("5"), "buy"), d("5"));
        assert_eq!(armable_qty(&orders, d("5"), "buy"), Decimal::ZERO);
        // Two more shares from another entry: only those are armable.
        assert_eq!(armable_qty(&orders, d("7"), "buy"), d("2"));
    }

    /// A filled bracket, exactly as captured live on 2026-08-21: take-profit
    /// `new`, stop leg `held`. The leg is active and protects the position --
    /// on every captured group.
    #[test]
    fn a_filled_bracket_s_held_stop_leg_protects() {
        for (group, qty) in [(TQQQ, "13"), (AAPL_1, "3"), (AAPL_2, "3"), (NVDA, "4")] {
            let orders = page(&bracket(group, ("filled", qty, qty), "new", "held"));
            let cov = coverage(&orders, "buy").unwrap();
            assert_eq!(
                (cov.active, cov.dormant),
                (d(qty), Decimal::ZERO),
                "{group}"
            );
            assert_eq!(
                protection_state(&orders, d(qty), "buy", TOL),
                ProtectionState::Protected,
                "{group}"
            );
        }
    }

    /// One filled group beside one resting group: only the resting one's leg
    /// is discounted.
    #[test]
    fn only_the_resting_group_s_leg_is_discounted() {
        let mut orders = bracket(AAPL_1, ("filled", "3", "3"), "new", "held");
        orders.extend(bracket(AAPL_2, ("new", "3", "0"), "held", "held"));
        let cov = coverage(&page(&orders), "buy").unwrap();
        assert_eq!((cov.active, cov.dormant), (d("3"), d("3")));
        assert_eq!(
            protection_state(&page(&orders), d("3"), "buy", TOL),
            ProtectionState::Protected
        );
    }

    /// Where pairing beats the unpaired bound: the resting group's stop leg is
    /// not on the page, so nothing of it is dormant and the filled group's leg
    /// protects. Without `created_at` the bound would discount the FILLED
    /// group's held leg against the resting parent.
    #[test]
    fn pairing_never_discounts_another_group_s_active_leg() {
        let mut orders = bracket(AAPL_1, ("filled", "3", "3"), "new", "held");
        let [p, tp, _sl] = captured_group(AAPL_2);
        orders.push(rekey(p, "new", "3", "0"));
        orders.push(rekey(tp, "held", "3", "0"));
        assert_eq!(
            protection_state(&page(&orders), d("3"), "buy", TOL),
            ProtectionState::Protected
        );
        let unpaired: Vec<_> = orders.into_iter().map(without_created_at).collect();
        assert_eq!(
            protection_state(&page(&unpaired), d("3"), "buy", TOL),
            ProtectionState::Unprotected
        );
    }

    /// Alpaca reads `held` both before and after a parent fills, and an OTO
    /// leg's status has never been captured: only the parent says whether a
    /// leg is dormant. A leg re-keyed `new` under a live parent still is.
    #[test]
    fn a_leg_under_a_live_parent_is_dormant_whatever_its_status() {
        for sl_status in ["new", "accepted", "held"] {
            let orders = page(&bracket(TQQQ, ("new", "13", "0"), "held", sl_status));
            let cov = coverage(&orders, "buy").unwrap();
            assert_eq!((cov.active, cov.dormant), (d("0"), d("13")), "{sl_status}");
        }
    }

    /// No `created_at` (or an unreadable one): every advanced order is
    /// unpaired and judged by the display route's earlier bound -- the held
    /// reducing stop legs, at most the live parents' quantity -- and counted
    /// as unpaired.
    #[test]
    fn without_created_at_the_unpaired_bound_applies() {
        let mut orders = bracket(TQQQ, ("new", "13", "0"), "held", "held");
        orders.extend(bracket(
            NVDA,
            ("partially_filled", "4", "1"),
            "held",
            "held",
        ));
        orders.extend(bracket(AAPL_1, ("filled", "3", "3"), "new", "held"));
        let unpaired: Vec<_> = orders.iter().cloned().map(without_created_at).collect();
        // Held legs 13 + 4 + 3 = 20, live parents 13 + 4 = 17.
        assert_eq!(
            coverage(&page(&unpaired), "buy"),
            Some(Coverage {
                active: d("3"),
                dormant: d("17"),
                pending_fill: d("1"),
                unpaired_parents: 2,
            })
        );
        // Paired, the same page is exact: the filled group's leg is active.
        assert_eq!(
            coverage(&page(&orders), "buy"),
            Some(Coverage {
                active: d("3"),
                dormant: d("17"),
                pending_fill: d("1"),
                unpaired_parents: 0,
            })
        );
        // The bound counts only `held` legs; pairing counts any live leg.
        let new_leg = page(&[without_created_at(
            bracket(TQQQ, ("new", "13", "0"), "held", "new")[2].clone(),
        )]);
        assert_eq!(coverage(&new_leg, "buy").unwrap().active, d("13"));
        // An unreadable `created_at` is unpaired too.
        let garbled: Vec<_> = bracket(TQQQ, ("new", "13", "0"), "held", "held")
            .into_iter()
            .map(|mut o| {
                o["created_at"] = serde_json::json!("not a time");
                o
            })
            .collect();
        assert_eq!(
            coverage(&page(&garbled), "buy").unwrap().unpaired_parents,
            1
        );
    }

    /// The manual-reduce case. Entry X filled 2 and lost its stop; a 4-share
    /// bracket entry has filled 1. Its leg covers 4 the moment it completes,
    /// when the position grows by the 3 still to fill. At P = X.filled +
    /// pending = 3 the sweep arms X's 2; after a manual reduce to P = 2 it
    /// arms 1, where the discount alone would arm 2 and leave 6 of stop on a
    /// 5-share position at completion.
    #[test]
    fn armable_after_a_manual_reduce_leaves_the_pending_fill_to_the_leg() {
        let long = bracket(TQQQ, ("partially_filled", "4", "1"), "held", "held");
        let short: Vec<_> = long.iter().cloned().map(mirrored).collect();
        for (orders, side, sign) in [(long, "buy", 1), (short, "sell", -1)] {
            let orders = page(&orders);
            let pos = |q: i64| Decimal::from(q * sign);
            let cov = coverage(&orders, side).unwrap();
            assert_eq!((cov.dormant, cov.pending_fill), (d("4"), d("1")), "{side}");
            assert_eq!(armable_qty(&orders, pos(3), side), d("2"), "{side}");
            assert_eq!(arm_qty(d("2"), pos(3), d("2")), d("2"), "{side}");
            assert_eq!(armable_qty(&orders, pos(2), side), d("1"), "{side}");
            assert_eq!(
                arm_qty(d("2"), pos(2), armable_qty(&orders, pos(2), side)),
                d("1"),
                "{side}"
            );
            // The discount alone would arm the whole uncovered 2.
            assert_eq!(uncovered_qty(&orders, pos(2), side), d("2"), "{side}");
        }
    }

    // --- F-26: legs left under a cancelled or expired entry ---

    /// The shape between a partly filled parent's cancel and its legs' (2 ms
    /// on paper, 2026-10-15), and the unmeasured expiry: the parent is dead
    /// with 3 of 5 filled, both legs still `held`. They were never activated
    /// and never will be, so they guard nothing and nothing is pending: the
    /// 3 filled shares are armable. Before `F-26` the stop leg counted as
    /// active and the position read covered while nothing guarded it.
    #[test]
    fn a_dead_parent_s_held_legs_guard_nothing() {
        for dead in ["canceled", "expired"] {
            let long = bracket(TQQQ, (dead, "5", "3"), "held", "held");
            let short: Vec<_> = long.iter().cloned().map(mirrored).collect();
            for (orders, side, pos) in [(long, "buy", d("3")), (short, "sell", d("-3"))] {
                let orders = page(&orders);
                let cov = coverage(&orders, side).unwrap();
                assert_eq!(
                    (cov.active, cov.dormant, cov.pending_fill),
                    (d("0"), d("5"), d("0")),
                    "{dead} {side}"
                );
                assert_eq!(
                    protection_state(&orders, pos, side, TOL),
                    ProtectionState::Unprotected,
                    "{dead} {side}"
                );
                assert_eq!(armable_qty(&orders, pos, side), d("3"), "{dead} {side}");
            }
        }
    }

    /// The same for an OTO's lone stop leg (the group without its
    /// take-profit), which `coverage` pairs the same way.
    #[test]
    fn a_dead_parent_s_held_oto_leg_guards_nothing() {
        let [p, _tp, sl] = captured_group(TQQQ);
        let orders = page(&[rekey(p, "canceled", "5", "3"), rekey(sl, "held", "5", "0")]);
        let cov = coverage(&orders, "buy").unwrap();
        assert_eq!((cov.active, cov.dormant), (d("0"), d("5")));
        assert_eq!(armable_qty(&orders, d("3"), "buy"), d("3"));
    }

    /// The controls. Legs that moved past `held` under a dead parent are the
    /// active shapes captured live: a bracket's take-profit `new` beside its
    /// `held` stop (the OCO pair), an OTO's stop `new`. Both still guard, so
    /// had Alpaca activated them for the filled shares, nothing is doubled.
    /// A FILLED parent's `held`/`held` legs are untouched by `F-26`.
    #[test]
    fn a_dead_parent_s_activated_legs_still_guard() {
        let orders = page(&bracket(TQQQ, ("canceled", "5", "3"), "new", "held"));
        assert_eq!(coverage(&orders, "buy").unwrap().active, d("5"));
        assert_eq!(armable_qty(&orders, d("3"), "buy"), Decimal::ZERO);

        let [p, _tp, sl] = captured_group(TQQQ);
        let orders = page(&[rekey(p, "expired", "5", "3"), rekey(sl, "new", "5", "0")]);
        assert_eq!(coverage(&orders, "buy").unwrap().active, d("5"));

        let orders = page(&bracket(TQQQ, ("filled", "5", "5"), "held", "held"));
        assert_eq!(coverage(&orders, "buy").unwrap().active, d("5"));
    }

    /// What paper measured: the legs cancelled with their parent. Nothing is
    /// live, so the filled shares are uncovered and armable in full.
    #[test]
    fn a_dead_parent_s_cancelled_legs_leave_its_fill_armable() {
        let orders = page(&bracket(
            TQQQ,
            ("canceled", "5", "3"),
            "canceled",
            "canceled",
        ));
        assert_eq!(coverage(&orders, "buy"), Some(Coverage::default()));
        assert_eq!(armable_qty(&orders, d("3"), "buy"), d("3"));
    }

    /// `F-37`: which ended orders send the fill trigger to sweep their
    /// instrument.
    #[test]
    fn only_a_cancelled_or_expired_order_sends_the_trigger_to_sweep() {
        assert!(ended_unfilled(Status::Canceled));
        assert!(ended_unfilled(Status::Expired));
        for s in [
            Status::Filled,
            Status::Rejected,
            Status::Accepted,
            Status::PartiallyFilled,
            Status::New,
        ] {
            assert!(!ended_unfilled(s), "{s:?}");
        }
    }

    /// `F-26`: where the broker's list shows an order, by client order id.
    #[test]
    fn listed_live_reads_the_order_s_listed_status() {
        let [p, tp, sl] = captured_group(TQQQ);
        let coid = p["client_order_id"].as_str().unwrap().to_string();
        let page_with = |status: &str| {
            page(&[
                rekey(p.clone(), status, "5", "3"),
                rekey(tp.clone(), "held", "5", "0"),
                rekey(sl.clone(), "held", "5", "0"),
            ])
        };
        assert_eq!(
            listed_live(&page_with("partially_filled"), &coid),
            Some(true)
        );
        assert_eq!(listed_live(&page_with("canceled"), &coid), Some(false));
        assert_eq!(listed_live(&page_with("expired"), &coid), Some(false));
        assert_eq!(listed_live(&page_with("canceled"), "capy-elsewhere"), None);
    }

    /// `F-26`'s fill-trigger rule: an ATTACHED entry the trigger must look at
    /// is one that settled with shares filled but did not fill completely.
    #[test]
    fn an_attached_entry_ended_part_filled_only_when_settled_short() {
        for (status, filled, want) in [
            (Status::Canceled, "3", true),
            (Status::Expired, "3", true),
            (Status::Filled, "5", false),
            (Status::Canceled, "0", false),
            (Status::PartiallyFilled, "3", false),
            (Status::Accepted, "0", false),
        ] {
            assert_eq!(
                attached_entry_ended_part_filled(status, d(filled)),
                want,
                "{status:?} {filled}"
            );
        }
    }

    /// The long's group judged from the short side: the captured buy parent
    /// is on the REDUCING side there, so nothing is dormant or pending.
    #[test]
    fn a_group_on_the_other_side_is_not_this_position_s_entry() {
        let orders = page(&bracket(
            TQQQ,
            ("partially_filled", "4", "1"),
            "held",
            "held",
        ));
        let cov = coverage(&orders, "sell").unwrap();
        assert_eq!((cov.dormant, cov.pending_fill), (d("0"), d("0")));
        assert_eq!(coverage(&orders, "hold"), None);
        assert_eq!(armable_qty(&orders, d("2"), "hold"), Decimal::ZERO);
    }

    /// A recorded stop found live by id is credited once, beside the page,
    /// however many times it was found.
    #[test]
    fn found_live_stops_are_credited_once_beside_the_page() {
        let listed = stop_order("sell", "1", "0", "new");
        let found = raw_json(serde_json::json!({
            "id": "off-page", "type": "stop", "side": "sell", "qty": "2",
            "filled_qty": "0", "status": "new"
        }));
        let merged = with_found_live(
            std::slice::from_ref(&listed),
            &[listed.clone(), found.clone(), found],
        );
        assert_eq!(merged.len(), 2);
        assert_eq!(covered_qty(&merged, "buy"), Some(d("3")));
        // The set the sweep tests "on the page" against agrees with
        // `recorded_stop_in`, carried orders included.
        let ids = listed_ids(&merged);
        assert_eq!(ids.len(), 2);
        for id in ["sell-1", "off-page"] {
            assert!(ids.contains(id), "{id}");
            assert_eq!(recorded_stop_in(&merged, id), Some(RecordedStop::Live));
        }
        assert_eq!(recorded_stop_in(&merged, "elsewhere"), None);
        assert!(!ids.contains("elsewhere"));
    }

    /// The recorded stops a page listed LIVE, which the sweep carries into a
    /// later read (`F-20`): live per `recorded_stop_in`, recorded, nothing
    /// else. Carried beside a page that lists the same stop, it counts once.
    #[test]
    fn live_recorded_stops_are_picked_from_a_page_and_never_count_twice() {
        let live = stop_order("buy", "1", "0", "held");
        let dead = stop_order("buy", "2", "0", "canceled");
        let filled = stop_order("buy", "3", "3", "filled");
        let unrecorded = stop_order("buy", "4", "0", "new");
        let page = [live.clone(), dead, filled, unrecorded];
        let ids: std::collections::HashSet<&str> = ["buy-1", "buy-2", "buy-3", "elsewhere"].into();

        let picked = live_with_ids(&page, &ids);
        assert_eq!(listed_ids(&picked), ["buy-1".to_string()].into());
        assert_eq!(recorded_stop_in(&page, "buy-1"), Some(RecordedStop::Live));

        // Listed again, and carried: one stop of 1, beside the unrecorded 4.
        let merged = with_found_live(&page, &picked);
        assert_eq!(merged.len(), page.len());
        assert_eq!(covered_qty(&merged, "sell"), Some(d("5")));
        // Fallen off the page, carried: still counted, once.
        let merged = with_found_live(&page[1..], &[picked.clone(), picked].concat());
        assert_eq!(merged.len(), page.len());
        assert_eq!(covered_qty(&merged, "sell"), Some(d("5")));
    }

    #[test]
    fn a_page_overrules_every_carried_order_it_lists_whatever_its_status() {
        let carried_live = stop_order("buy", "1", "0", "held");
        let other = stop_order("buy", "2", "0", "new");
        // The page now lists buy-1 canceled: the carried live body goes.
        let page = [stop_order("buy", "1", "0", "canceled")];
        let mut carried = vec![carried_live, other.clone()];
        drop_listed(&mut carried, &page);
        assert_eq!(listed_ids(&carried), ["buy-2".to_string()].into());
        // A page that lists neither leaves the carry alone.
        let mut carried = vec![other];
        drop_listed(&mut carried, &[]);
        assert_eq!(carried.len(), 1);
    }

    mod coverage_props {
        use super::*;
        use proptest::prelude::*;

        const PARENT_STATUSES: [&str; 7] = [
            "new",
            "accepted",
            "partially_filled",
            "filled",
            "canceled",
            "held",
            "expired",
        ];
        const LEG_STATUSES: [&str; 5] = ["held", "new", "canceled", "filled", "expired"];

        /// Present on the page, a status index, and whether `created_at` is
        /// kept.
        type Member = (bool, usize, bool);

        fn member(statuses: usize) -> impl Strategy<Value = Member> {
            (any::<bool>(), 0..statuses, prop::bool::weighted(0.85))
        }

        /// One captured group: included, qty, fill, then parent, take-profit
        /// and stop-loss members.
        fn group() -> impl Strategy<Value = (bool, u32, u32, Member, Member, Member)> {
            (
                any::<bool>(),
                1u32..=10,
                0u32..=10,
                member(PARENT_STATUSES.len()),
                member(LEG_STATUSES.len()),
                member(LEG_STATUSES.len()),
            )
        }

        fn build(
            groups: &[(bool, u32, u32, Member, Member, Member)],
            plain: &[(bool, u32, u32, bool)],
            short: bool,
        ) -> Vec<serde_json::Value> {
            let mut out = Vec::new();
            for ((included, qty, fill, p, tp, sl), at) in
                groups.iter().zip([TQQQ, AAPL_1, AAPL_2, NVDA])
            {
                if !included {
                    continue;
                }
                let [fp, ftp, fsl] = captured_group(at);
                let q = qty.to_string();
                let parent_status = PARENT_STATUSES[p.1];
                let parent_filled = match parent_status {
                    "filled" => *qty,
                    _ => (*fill).min(*qty),
                };
                let leg = |m: &Member| {
                    let status = LEG_STATUSES[m.1];
                    let filled = if status == "filled" { *qty } else { 0 };
                    (status, filled.to_string())
                };
                let (tps, tpf) = leg(tp);
                let (sls, slf) = leg(sl);
                for (frame, m, status, filled) in [
                    (fp, p, parent_status, parent_filled.to_string()),
                    (ftp, tp, tps, tpf),
                    (fsl, sl, sls, slf),
                ] {
                    if !m.0 {
                        continue;
                    }
                    let mut o = rekey(frame, status, &q, &filled);
                    if !m.2 {
                        o = without_created_at(o);
                    }
                    out.push(if short { mirrored(o) } else { o });
                }
            }
            for (i, (sell, qty, filled, live)) in plain.iter().enumerate() {
                let side = if *sell { "sell" } else { "buy" };
                let mut o: serde_json::Value = serde_json::from_str(
                    stop_order(
                        side,
                        &qty.to_string(),
                        &(*filled).min(*qty).to_string(),
                        if *live { "new" } else { "canceled" },
                    )
                    .get(),
                )
                .unwrap();
                o["id"] = serde_json::json!(format!("plain-{i}"));
                out.push(o);
            }
            out
        }

        /// A deterministic Fisher-Yates from `seed`.
        fn shuffled<T: Clone>(v: &[T], mut seed: u64) -> Vec<T> {
            let mut v = v.to_vec();
            for i in (1..v.len()).rev() {
                seed ^= seed << 13;
                seed ^= seed >> 7;
                seed ^= seed << 17;
                v.swap(i, (seed % (i as u64 + 1)) as usize);
            }
            v
        }

        proptest! {
            // 1024, not the default 256: a partly filled parent left unpaired
            // (the fallback's `pending_fill`) is rare enough that 256 cases
            // missed its loss about one run in four. ~5s.
            #![proptest_config(ProptestConfig { cases: 1024, .. ProptestConfig::default() })]

            /// Whatever the page holds -- captured groups resting, partly
            /// filled, filled or cancelled, members missing, pairing keys
            /// dropped, plain stops, long or short:
            /// * active + dormant is every live reducing stop's remaining
            ///   quantity: nothing is dropped or counted twice;
            /// * dormant is the held stop legs of dead parents (`F-26`) plus
            ///   at most the live parents' quantity, and pending never
            ///   exceeds dormant or what the live parents filled;
            /// * arming never leaves more stop than position once the live
            ///   parents complete and their dormant legs activate, which grows
            ///   the position by what they have not yet filled: whenever
            ///   anything is armable, with a dead parent's legs left out
            ///   because they never activate,
            ///   active + armable + dormant <= |pos| + Σ(parent qty - parent filled);
            /// * the answer does not depend on the page's order.
            #[test]
            fn coverage_splits_live_stops_and_never_arms_past_the_position(
                groups in proptest::collection::vec(group(), 4),
                plain in proptest::collection::vec((any::<bool>(), 1u32..=6, 0u32..=6, any::<bool>()), 0..3),
                short in any::<bool>(),
                entry_buy in any::<bool>(),
                pos_mag in 0u32..=30,
                facing in prop::bool::weighted(0.9),
                seed in any::<u64>(),
            ) {
                let values = build(&groups, &plain, short);
                let orders = page(&values);
                let side = if entry_buy { "buy" } else { "sell" };
                let cov = coverage(&orders, side).unwrap();

                let live: Decimal = live_stops(&orders, side)
                    .unwrap()
                    .iter()
                    .map(|s| s.remaining_qty)
                    .sum();
                prop_assert_eq!(cov.active + cov.dormant, live);

                let live_parents: Vec<&serde_json::Value> = values
                    .iter()
                    .filter(|o| {
                        o["side"] == side
                            && o["order_class"] == "bracket"
                            && o["status"] != "held"
                            && crate::submit::alpaca::is_live_order_status(o["status"].as_str())
                    })
                    .collect();
                let parents_qty: Decimal = live_parents
                    .iter()
                    .map(|o| d(o["qty"].as_str().unwrap()))
                    .sum();
                let parents_filled: Decimal = live_parents
                    .iter()
                    .map(|o| d(o["filled_qty"].as_str().unwrap()))
                    .sum();
                // `F-26`: a group's stop leg still `held`, paired, under a
                // cancelled or expired parent on this side with no member of
                // the group past `held` on the reducing side, is dormant and
                // never activates. Modelled here from the generator's inputs.
                let parent_on_side = short != entry_buy;
                let dead_dormant: Decimal = groups
                    .iter()
                    .filter(|(included, _, _, p, tp, sl)| {
                        let kept = |m: &Member| m.0 && m.2;
                        let tp_activated = kept(tp) && LEG_STATUSES[tp.1] == "new";
                        *included
                            && parent_on_side
                            && kept(p)
                            && matches!(PARENT_STATUSES[p.1], "canceled" | "expired")
                            && kept(sl)
                            && LEG_STATUSES[sl.1] == "held"
                            && !tp_activated
                    })
                    .map(|(_, qty, _, _, _, _)| Decimal::from(*qty))
                    .sum();
                prop_assert!(cov.dormant >= dead_dormant, "{cov:?} dead {dead_dormant}");
                prop_assert!(
                    cov.dormant - dead_dormant <= parents_qty,
                    "{cov:?} parents {parents_qty} dead {dead_dormant}"
                );
                prop_assert!(cov.pending_fill <= cov.dormant, "{cov:?}");
                prop_assert!(cov.pending_fill <= parents_filled, "{cov:?}");

                // The position faces the entry side, or (rarely) the other.
                let magnitude = Decimal::from(pos_mag);
                let position = if entry_buy == facing { magnitude } else { -magnitude };
                let armable = armable_qty(&orders, position, side);
                let uncovered = uncovered_qty(&orders, position, side);
                prop_assert!(armable <= uncovered);
                if armable > Decimal::ZERO {
                    // Once every live parent completes, its dormant legs
                    // activate; the position grows by at most what those
                    // parents have not yet filled. Fails if either
                    // `pending_fill` accumulation in `coverage` is dropped.
                    prop_assert!(
                        cov.active + armable + (cov.dormant - dead_dormant)
                            <= position.abs() + (parents_qty - parents_filled),
                        "{cov:?} armable {armable} position {position} parents {parents_qty}/{parents_filled}"
                    );
                }

                let reordered = page(&shuffled(&values, seed | 1));
                prop_assert_eq!(coverage(&reordered, side), Some(cov));
                prop_assert_eq!(armable_qty(&reordered, position, side), armable);
            }
        }
    }

    // --- #165: is the stop level already through the market? ---

    const QUOTE_NOW: i64 = 1_789_000_000_000_000_000;
    const QUOTE_MAX_AGE: i64 = 30_000_000_000;

    /// The defaults: 3 spreads or 2% (crypto).
    fn band() -> ThroughBand {
        ThroughBand {
            spread_mult: DEFAULT_THROUGH_BAND_SPREAD_MULT,
            pct: DEFAULT_THROUGH_BAND_PCT_CRYPTO,
            max_spread_bps: Decimal::from(DEFAULT_PROTECTIVE_MAX_SPREAD_BPS),
        }
    }

    fn touch(bid: &str, ask: &str, age_ns: i64) -> Option<crate::risk::context::Touch> {
        Some(crate::risk::context::Touch {
            bid: d(bid),
            ask: d(ask),
            ts_ns: QUOTE_NOW - age_ns,
        })
    }

    fn check(
        entry_side: &str,
        stop: &str,
        t: Option<crate::risk::context::Touch>,
    ) -> Marketability {
        stop_marketability(entry_side, d(stop), t, QUOTE_NOW, QUOTE_MAX_AGE, band())
    }

    fn within(m: Marketability) -> Option<bool> {
        match m {
            Marketability::Through { within_band, .. } => Some(within_band),
            _ => None,
        }
    }

    /// `F-33`, on the captured IEX stub
    /// (`tests/fixtures/alpaca_latest_quote_aapl_iex.json`: bid 0.01, ask
    /// 335.99, about 9,999.7 bps wide). Before the bound, a long's sell stop at
    /// 330 read as 329.99 through, inside a band of 3 x 335.98 = 1,007.94, and
    /// the sweep closed the position at market in the regular session. A book
    /// that wide is now not judged at all, so the stop is placed as before.
    #[test]
    fn a_stub_side_is_too_wide_to_judge_a_stop_against() {
        let frame: serde_json::Value = serde_json::from_str(include_str!(
            "../../../tests/fixtures/alpaca_latest_quote_aapl_iex.json"
        ))
        .unwrap();
        let quote = &frame["quotes"]["AAPL"];
        let (bid, ask) = (quote["bp"].to_string(), quote["ap"].to_string());
        assert_eq!((bid.as_str(), ask.as_str()), ("0.01", "335.99"));
        assert_eq!(
            check("buy", "330", touch(&bid, &ask, 0)),
            Marketability::Unchecked(UncheckedReason::WideQuote)
        );
        // The short's mirror, a stub ask over a buy stop: no capture exists.
        assert_eq!(
            check("sell", "340", touch("335.98", "9999", 0)),
            Marketability::Unchecked(UncheckedReason::WideQuote)
        );
    }

    /// The bound refuses only a book that is not one: a wide but real book is
    /// judged as before, up to and including 500 bps.
    #[test]
    fn a_wide_real_book_up_to_the_bound_is_still_judged() {
        // 96 / 100 is 400 bps: a long's stop at 97 is 1 through, inside
        // max(3 x 4, 2% x 96) = 12, and closes as before.
        assert_eq!(
            within(check("buy", "97", touch("96", "100", 0))),
            Some(true)
        );
        // 95 / 100 is exactly 500 bps: still judged.
        assert_eq!(
            within(check("buy", "97", touch("95", "100", 0))),
            Some(true)
        );
        // 94.9 / 100 is 510 bps: not judged.
        assert_eq!(
            check("buy", "97", touch("94.9", "100", 0)),
            Marketability::Unchecked(UncheckedReason::WideQuote)
        );
        // The bound applies before any through test: a stop below a wide
        // book's bid is not judged either (and is placed, as it would be).
        assert_eq!(
            check("buy", "90", touch("94.9", "100", 0)),
            Marketability::Unchecked(UncheckedReason::WideQuote)
        );
    }

    #[test]
    fn a_long_s_stop_below_the_bid_is_not_through() {
        assert_eq!(
            check("buy", "2400", touch("2462", "2463", 0)),
            Marketability::NotThrough
        );
    }

    /// Measured 2026-09-17: a sell stop elects on the bid, including one
    /// strictly inside the spread.
    #[test]
    fn a_long_s_stop_at_the_bid_or_inside_the_spread_is_through() {
        assert_eq!(
            check("buy", "2462", touch("2462", "2463", 0)),
            Marketability::Through {
                by: Decimal::ZERO,
                limit: d("49.24"),
                within_band: true
            }
        );
        assert_eq!(
            within(check("buy", "2462.5", touch("2462", "2463", 0))),
            Some(true)
        );
    }

    #[test]
    fn a_short_s_stop_is_judged_against_the_ask() {
        assert_eq!(
            check("sell", "2500", touch("2462", "2463", 0)),
            Marketability::NotThrough
        );
        assert_eq!(
            within(check("sell", "2463", touch("2462", "2463", 0))),
            Some(true)
        );
        assert_eq!(
            within(check("sell", "2462.5", touch("2462", "2463", 0))),
            Some(true)
        );
    }

    /// Bid 2000, spread 1: the band is max(3 × 1, 2% × 2000) = 40.
    #[test]
    fn a_long_is_closed_up_to_the_band_and_refused_just_past_it() {
        let t = || touch("2000", "2001", 0);
        assert_eq!(
            check("buy", "2040", t()),
            Marketability::Through {
                by: d("40"),
                limit: d("40"),
                within_band: true
            }
        );
        assert_eq!(within(check("buy", "2040.01", t())), Some(false));
        // The typo case: ten times the bid.
        assert_eq!(within(check("buy", "20000", t())), Some(false));
    }

    /// Ask 2001: the band is max(3, 2% × 2001) = 40.02.
    #[test]
    fn a_short_is_closed_up_to_the_band_and_refused_just_past_it() {
        let t = || touch("2000", "2001", 0);
        assert_eq!(within(check("sell", "1960.98", t())), Some(true));
        assert_eq!(within(check("sell", "1960.97", t())), Some(false));
        // A typo'd buy stop far under the market, e.g. a dropped digit.
        assert_eq!(within(check("sell", "200", t())), Some(false));
    }

    /// On a wide book the spread term wins: bid 100, ask 104 (385 bps), band
    /// max(3 × 4, 2% × 100) = 12. A book of 10 / 12 used to show this; at 1,667
    /// bps it is now too wide to judge at all (`F-33`).
    #[test]
    fn a_wide_spread_widens_the_band() {
        let t = || touch("100", "104", 0);
        assert_eq!(within(check("buy", "112", t())), Some(true));
        assert_eq!(within(check("buy", "112.01", t())), Some(false));
        assert_eq!(
            check("buy", "16", touch("10", "12", 0)),
            Marketability::Unchecked(UncheckedReason::WideQuote)
        );
    }

    #[test]
    fn a_stale_quote_is_not_acted_on() {
        assert_eq!(
            check("buy", "2600", touch("2462", "2463", QUOTE_MAX_AGE + 1)),
            Marketability::Unchecked(UncheckedReason::StaleQuote)
        );
        // Exactly at the bound is still fresh, matching the order path's gate.
        assert!(within(check("buy", "2462", touch("2462", "2463", QUOTE_MAX_AGE))).is_some());
    }

    #[test]
    fn a_missing_quote_is_not_acted_on() {
        assert_eq!(
            check("buy", "2600", None),
            Marketability::Unchecked(UncheckedReason::NoQuote)
        );
    }

    #[test]
    fn an_unusable_quote_is_not_acted_on() {
        for t in [
            touch("0", "2463", 0),
            touch("2462", "0", 0),
            // Crossed: no honest reading of "the bid a sell would meet".
            touch("2470", "2463", 0),
            // Stamped after `now`: no evidence of the present market.
            touch("2462", "2463", -60_000_000_000),
        ] {
            assert_eq!(
                check("buy", "2600", t),
                Marketability::Unchecked(UncheckedReason::UnusableQuote)
            );
        }
        assert_eq!(
            check("hold", "2600", touch("2462", "2463", 0)),
            Marketability::Unchecked(UncheckedReason::UnusableQuote)
        );
    }

    #[test]
    fn beyond_the_band_is_refused_in_every_asset_class_and_session() {
        use common::session::UsSessionPhase::*;
        for class in [AssetClass::Crypto, AssetClass::UsEquity] {
            for phase in [
                None,
                Some(Closed),
                Some(PreMarket),
                Some(Regular),
                Some(AfterHours),
            ] {
                assert_eq!(
                    through_action(class, phase, false),
                    ThroughAction::RefuseFarThrough
                );
            }
        }
    }

    #[test]
    fn a_crypto_stop_within_the_band_is_closed_in_any_session() {
        use common::session::UsSessionPhase::*;
        for phase in [
            None,
            Some(Closed),
            Some(PreMarket),
            Some(Regular),
            Some(AfterHours),
        ] {
            assert_eq!(
                through_action(AssetClass::Crypto, phase, true),
                ThroughAction::Close
            );
        }
    }

    /// Equity stops elect on regular-session prints only, and a market close
    /// outside it either queues for the open or is refused. So out of hours the
    /// through stop is neither placed (it would only look like protection) nor
    /// closed into a closed book; an unknown phase is not the regular session.
    #[test]
    fn an_equity_stop_within_the_band_is_closed_only_in_the_regular_session() {
        use common::session::UsSessionPhase::*;
        assert_eq!(
            through_action(AssetClass::UsEquity, Some(Regular), true),
            ThroughAction::Close
        );
        for phase in [None, Some(Closed), Some(PreMarket), Some(AfterHours)] {
            assert_eq!(
                through_action(AssetClass::UsEquity, phase, true),
                ThroughAction::Defer
            );
        }
    }

    #[test]
    fn the_band_env_falls_back_to_its_defaults_on_bad_values() {
        // Only the unset path is asserted: env mutation races other tests.
        let b = through_band_from_env(AssetClass::UsEquity);
        if std::env::var("PROTECTIVE_THROUGH_BAND_PCT_EQUITY").is_err()
            && std::env::var("PROTECTIVE_THROUGH_BAND_SPREAD_MULT").is_err()
            && std::env::var("PROTECTIVE_MAX_SPREAD_BPS").is_err()
        {
            assert_eq!(
                b,
                ThroughBand {
                    spread_mult: d("3"),
                    pct: d("1"),
                    max_spread_bps: d("500"),
                }
            );
        }
    }

    fn stop(side: &str, qty: &str) -> ProtectiveStop {
        ProtectiveStop {
            side: side.into(),
            qty: d(qty),
            stop_price: d("2600"),
            limit_price: d("2587"),
        }
    }

    /// The close rides the row's protective key, so the ledger sees it exactly
    /// as it would see the stop filling -- and the broker dedups racers on it.
    #[test]
    fn a_crypto_close_is_a_gtc_market_order_on_the_protective_key() {
        let body = to_alpaca_close_body(
            &stop("sell", "0.0049875"),
            "ETH/USD",
            "k-prot-0",
            AssetClass::Crypto,
        );
        assert_eq!(body.order_type, OrderType::Market);
        assert_eq!(body.side, OrderSide::Sell);
        assert_eq!(body.time_in_force, TimeInForce::Gtc);
        assert_eq!(body.qty, Some(d("0.0049875")));
        assert_eq!(body.stop_price, None);
        assert_eq!(body.limit_price, None);
        assert_eq!(body.position_intent, None);
        assert_eq!(body.client_order_id.as_deref(), Some("k-prot-0"));
    }

    #[test]
    fn an_equity_close_is_a_day_market_order_that_declares_it_closes() {
        let long =
            to_alpaca_close_body(&stop("sell", "6"), "AAPL", "k-prot-1", AssetClass::UsEquity);
        assert_eq!(long.order_type, OrderType::Market);
        assert_eq!(long.time_in_force, TimeInForce::Day);
        assert_eq!(long.position_intent, Some(PositionIntent::SellToClose));
        let short =
            to_alpaca_close_body(&stop("buy", "6"), "AAPL", "k-prot-1", AssetClass::UsEquity);
        assert_eq!(short.side, OrderSide::Buy);
        assert_eq!(short.position_intent, Some(PositionIntent::BuyToClose));
    }

    mod marketability_props {
        use super::*;
        use proptest::prelude::*;

        fn px() -> impl Strategy<Value = Decimal> {
            (1u64..1_000_000u64).prop_map(|c| Decimal::new(c as i64, 2))
        }

        proptest! {
            /// The verdict is `Through` exactly when a fresh touch is crossed,
            /// and never "within the band" when the distance past the touch
            /// exceeds max(k × spread, p% of the touch): nothing outside the
            /// band can be closed, whatever the asset class or session.
            #[test]
            fn nothing_outside_the_band_is_ever_closed(
                long in any::<bool>(),
                stop in px(),
                bid in px(),
                spread in 0u64..10_000u64,
                age in 0i64..=QUOTE_MAX_AGE,
                equity in any::<bool>(),
                regular in any::<bool>(),
            ) {
                let ask = bid + Decimal::new(spread as i64, 2);
                let t = Some(crate::risk::context::Touch { bid, ask, ts_ns: QUOTE_NOW - age });
                let side = if long { "buy" } else { "sell" };
                let (by, reference) = if long { (stop - bid, bid) } else { (ask - stop, ask) };
                let limit = (DEFAULT_THROUGH_BAND_SPREAD_MULT * (ask - bid))
                    .max(DEFAULT_THROUGH_BAND_PCT_CRYPTO * reference / Decimal::ONE_HUNDRED);
                let verdict = stop_marketability(side, stop, t, QUOTE_NOW, QUOTE_MAX_AGE, band());
                // `F-33`: a touch wider than the bound is never judged.
                let wide = crate::submit::close::touch_spread_bps(bid, ask)
                    .is_some_and(|bps| bps > Decimal::from(DEFAULT_PROTECTIVE_MAX_SPREAD_BPS));
                if wide {
                    prop_assert_eq!(verdict, Marketability::Unchecked(UncheckedReason::WideQuote));
                    return Ok(());
                }
                match verdict {
                    Marketability::NotThrough => prop_assert!(by.is_sign_negative()),
                    Marketability::Through { within_band, .. } => {
                        prop_assert!(!by.is_sign_negative());
                        prop_assert_eq!(within_band, by <= limit);
                        let class = if equity { AssetClass::UsEquity } else { AssetClass::Crypto };
                        let phase = Some(if regular {
                            common::session::UsSessionPhase::Regular
                        } else {
                            common::session::UsSessionPhase::Closed
                        });
                        if by > limit {
                            prop_assert_ne!(through_action(class, phase, within_band), ThroughAction::Close);
                        }
                    }
                    Marketability::Unchecked(r) => prop_assert!(false, "fresh usable quote read as {r:?}"),
                }
            }
        }
    }
}
