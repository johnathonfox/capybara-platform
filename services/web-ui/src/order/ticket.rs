//! The editable order draft, its advisory validation, and the derived
//! `time_in_force`.
//!
//! # Validation is advisory, and never stricter than the server
//!
//! [`validate_draft`] mirrors exactly two of core-api's validators —
//! `well_formed` (`risk/validate.rs:74-170`) and `bracket_legs` (`:175-243`) —
//! because those are the only two whose inputs the browser has. It
//! deliberately does **not** mirror `marketability`, `freshness`,
//! `size_limits`, or `shortability`: those need the live quote, the market
//! calendar, `max_quote_age_ns`, `ctx.limits`, and the broker's shortable
//! flag, none of which exist client-side. The server stays authoritative.
//!
//! The direction of the guarantee matters. A false **accept** here costs one
//! round trip. A false **reject** blocks a legitimate trade with no way
//! around it. So this module may be more permissive than the server and must
//! never be less. The test
//! `client_validation_never_rejects_what_the_server_would_accept` asserts it
//! against a table transcribed from the server's own rules.
//!
//! Order classes are restricted to `""` and `"bracket"`. `oco`/`otoco` are
//! simply not offered, and `oto` is excluded specifically because the server's
//! `is_bracket_class` (`:49-51`) leaves `oto` legs *unvalidated* — mirroring
//! them would make this module stricter than the server, the one thing it may
//! not be.
//!
//! # `time_in_force` is derived, not just validated (spec finding I4)
//!
//! `risk/validate.rs:95-100` only checks that it is non-empty.
//! `submit/order.rs:33-38` then rewrites it to `"gtc"` for any crypto
//! instrument on the way to Alpaca, **silently**, and stores the pre-mapping
//! value in `order_submissions.request` — so the coercion is invisible in the
//! audit trail as well as on screen. [`derive_time_in_force`] computes the
//! effective value and reports the coercion, the review panel shows it, and
//! [`to_request`] puts the derived value on the wire so the DB echo matches
//! what the broker was actually told.
//!
//! # Money
//!
//! Every price and size is carried as the operator's own string. The only
//! transformation is `trim()`, applied once in [`to_request`] — whitespace
//! normalization of an input field, never rounding. Validation runs on the
//! same trimmed strings [`to_request`] emits, so the client and the server
//! parse identical bytes (the server does not trim: `risk/validate.rs:25-33`).

use contracts::registry::{AssetClass, Provenance, Registry};
use rust_decimal::Decimal;

use crate::order::geometry::parse_money;
use crate::order::request::{OrderRequest, StopLoss, TakeProfit};

/// The sides `risk/validate.rs::well_formed` accepts.
pub const SIDES: &[&str] = &["buy", "sell"];
/// The order types `risk/validate.rs::ORDER_TYPES` accepts.
pub const ORDER_TYPES: &[&str] = &["market", "limit", "stop", "stop_limit"];
/// The time-in-force values the ticket offers. `opg`/`cls` send the order to
/// the opening/closing auction; core-api's `risk::validate::auction` holds
/// them to Alpaca's rules, and [`validate_draft`] mirrors the parts it can
/// check without a clock. Crypto is coerced to `gtc` — see
/// [`derive_time_in_force`] — so auction choices are refused for it here.
pub const TIME_IN_FORCES: &[&str] = &["day", "gtc", "opg", "cls"];

/// The ticket's label for a time-in-force value.
pub fn tif_label(tif: &str) -> &str {
    match tif {
        "day" => "Day",
        "gtc" => "Good till canceled",
        "opg" => "At the open (OPG)",
        "cls" => "At the close (CLS)",
        other => other,
    }
}

/// What an auction time in force does and when Alpaca takes it, shown under
/// the selector. `None` for day/gtc.
pub fn auction_hint(tif: &str) -> Option<&'static str> {
    match tif.trim() {
        "opg" => Some(
            "Fills in the opening auction at 9:30am ET. Market or limit, whole shares, no bracket. \
             Alpaca refuses these between 9:28am and 7:00pm ET; placed after 7:00pm they wait \
             for the next morning's open.",
        ),
        "cls" => Some(
            "Fills in the closing auction at 4:00pm ET. Market or limit, whole shares, no bracket. \
             Alpaca refuses these between 3:50pm and 7:00pm ET; placed after 7:00pm they wait \
             for the next day's close.",
        ),
        _ => None,
    }
}

/// One selectable instrument, with the asset class the TIF derivation needs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstrumentChoice {
    pub id: String,
    pub asset_class: AssetClass,
}

/// Every instrument core-api will accept, from the registry embedded in
/// `crates/contracts` at build time.
///
/// No I/O: `Registry::load_default` parses an `include_str!`-embedded copy of
/// `contracts/registry/instruments.yaml`, which is why this works in the
/// browser. Sorted by id so the `<select>` order is stable across renders.
///
/// An empty result means the embedded registry failed to parse, which CI
/// (`just contracts`) makes impossible in practice. It degrades to "no
/// instrument is selectable", so [`validate_draft`] reports an unknown
/// instrument and the ticket refuses to review — never to a silently
/// unvalidated instrument id.
///
/// **Deploy skew** is the one real risk: this list is baked into the WASM
/// bundle, so a web-ui and a core-api built from different commits can
/// disagree about which instruments exist. That is operational, not
/// structural, and it fails safe — a stale bundle offers an instrument
/// core-api rejects with `unknown_instrument`.
pub fn instrument_choices() -> Vec<InstrumentChoice> {
    let Ok(registry) = Registry::load_default() else {
        return Vec::new();
    };
    let mut out: Vec<InstrumentChoice> = registry
        .iter()
        .map(|i| InstrumentChoice {
            id: i.id.clone(),
            asset_class: i.asset_class,
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

/// The embedded registry, parsed once. `None` only if the embedded YAML
/// fails to parse, which CI makes impossible in practice.
fn embedded_registry() -> Option<&'static Registry> {
    static REGISTRY: std::sync::OnceLock<Option<Registry>> = std::sync::OnceLock::new();
    REGISTRY
        .get_or_init(|| Registry::load_default().ok())
        .as_ref()
}

/// The instrument the ticket should treat `id` as (PLAN A4, DECISIONS 20):
/// a registry instrument from `choices`, or a US equity outside the registry
/// under its synthetic `SYM.US` id. `None` for anything else, including a
/// synthetic id whose symbol a registry instrument already owns
/// (`BTCUSD.US`).
///
/// This is the ticket's only instrument lookup. Whether an unregistered
/// equity may actually be OPENED is core-api's decision (operator principal,
/// `SUBMIT_DYNAMIC_EQUITIES`, the broker's listing); the ticket only lets the
/// operator name it.
pub fn resolve_choice(choices: &[InstrumentChoice], id: &str) -> Option<InstrumentChoice> {
    let id = id.trim();
    if let Some(c) = choices.iter().find(|c| c.id == id) {
        return Some(c.clone());
    }
    match embedded_registry()?.provenance(id)? {
        Provenance::Synthetic => Some(InstrumentChoice {
            id: id.to_string(),
            asset_class: AssetClass::UsEquity,
        }),
        // A registry id missing from `choices` would mean the two disagree;
        // trust `choices`, the list the operator was shown.
        Provenance::Registry => None,
    }
}

/// Whether `id` is a US equity outside the registry (shown as such in the
/// ticket, so the operator knows core-api's opening gate applies).
pub fn is_unregistered_equity(choices: &[InstrumentChoice], id: &str) -> bool {
    let id = id.trim();
    !choices.iter().any(|c| c.id == id)
        && embedded_registry().and_then(|r| r.provenance(id)) == Some(Provenance::Synthetic)
}

/// An idea's symbol as an instrument id: a registry id as is (`BTC-USD.X`),
/// or a stock symbol (`f`, `F`, `F.US`) as its `SYM.US` id. Anything else
/// comes back trimmed and uppercased, so validation names exactly what was
/// given. Stock-only on purpose: ideas are equities, so an idea for `BTC`
/// is the `BTC.US` stock. The ticket's own box uses [`resolve_typed`].
pub fn typed_instrument_id(choices: &[InstrumentChoice], typed: &str) -> String {
    let t = typed.trim();
    if let Some(c) = choices.iter().find(|c| c.id.eq_ignore_ascii_case(t)) {
        return c.id.clone();
    }
    match crate::ideas::normalize_symbol(t)
        .and_then(|s| contracts::registry::synthetic_equity_id(&s))
    {
        Some(id) => id,
        None => t.to_ascii_uppercase(),
    }
}

/// What the operator's typed text names (operator request, 2026-10-09: "any
/// chance we can remove the requirement for me to type TICKER.US").
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TypedInstrument {
    /// Exactly one instrument: a registry instrument, or a US stock outside
    /// the registry under its synthetic `SYM.US` id.
    Resolved {
        choice: InstrumentChoice,
        provenance: Provenance,
    },
    /// More than one instrument: a crypto pair's base that is also a US stock
    /// ticker (`BTC`, `ETH`), or a base two pairs share. Never picked for the
    /// operator. Every pair first, in id order, then the stock.
    Ambiguous(Vec<InstrumentChoice>),
    Unknown,
}

/// `BTC-USD.X` -> (`BTC`, `USD`). Derived from the canonical id, so no venue
/// symbol table is consulted (CLAUDE.md: venue mapping lives in the feed
/// handlers).
fn crypto_pair_of_id(id: &str) -> Option<(&str, &str)> {
    id.strip_suffix(".X")?.split_once('-')
}

/// What `typed` names, without a suffix:
/// 1. a registry id in any case (`aapl.us`, `btc-usd.x`);
/// 2. a registry crypto pair by its base or pair in any spelling (`BTC`,
///    `btc/usd`, `BTC-USD`, `btcusd`);
/// 3. a US stock symbol (`aapl`, `f`, `brk.b`, `btc.us`) as its `SYM.US` id,
///    provided the strict lookup accepts it (so `BTCUSD`, a symbol a crypto
///    pair owns, is never a stock).
///
/// More than one match is [`TypedInstrument::Ambiguous`]: computed, not a
/// list, so a pair added to the registry makes its base ambiguous on its own,
/// whether the base is also a stock (`SOL`) or another pair's (`ETH-BTC.X`
/// beside `ETH-USD.X`). Typing the `.US` suffix is a choice of the stock, not
/// an ambiguity.
pub fn resolve_typed(choices: &[InstrumentChoice], typed: &str) -> TypedInstrument {
    let t = typed.trim();
    if t.is_empty() {
        return TypedInstrument::Unknown;
    }
    if let Some(c) = choices.iter().find(|c| c.id.eq_ignore_ascii_case(t)) {
        return TypedInstrument::Resolved {
            choice: c.clone(),
            provenance: Provenance::Registry,
        };
    }
    let u = t.to_ascii_uppercase();
    let typed_suffix = u.ends_with(contracts::registry::EQUITY_ID_SUFFIX);
    let stock = crate::ideas::normalize_symbol(t)
        .and_then(|s| contracts::registry::synthetic_equity_id(&s))
        .and_then(|id| resolve_choice(choices, &id));
    if typed_suffix {
        if let Some(s) = stock {
            return resolved_stock(choices, s);
        }
    }
    let mut candidates: Vec<InstrumentChoice> = choices
        .iter()
        .filter(|c| c.asset_class == AssetClass::Crypto)
        .filter(|c| {
            crypto_pair_of_id(&c.id).is_some_and(|(base, quote)| {
                u == base
                    || u == format!("{base}-{quote}")
                    || u == format!("{base}/{quote}")
                    || u == format!("{base}{quote}")
            })
        })
        .cloned()
        .collect();
    let crypto_matches = candidates.len();
    candidates.extend(stock);
    match (candidates.len(), crypto_matches) {
        (0, _) => TypedInstrument::Unknown,
        (1, 1) => TypedInstrument::Resolved {
            choice: candidates.remove(0),
            provenance: Provenance::Registry,
        },
        (1, _) => resolved_stock(choices, candidates.remove(0)),
        _ => TypedInstrument::Ambiguous(candidates),
    }
}

fn resolved_stock(choices: &[InstrumentChoice], s: InstrumentChoice) -> TypedInstrument {
    let provenance = if choices.iter().any(|c| c.id == s.id) {
        Provenance::Registry
    } else {
        Provenance::Synthetic
    };
    TypedInstrument::Resolved {
        choice: s,
        provenance,
    }
}

/// What the ticket's draft holds for `typed`: the resolved canonical id, or
/// else the trimmed, uppercased text, which [`resolve_choice`] never accepts,
/// so validation refuses it and names what was typed.
pub fn draft_instrument_id(choices: &[InstrumentChoice], typed: &str) -> String {
    match resolve_typed(choices, typed) {
        TypedInstrument::Resolved { choice, .. } => choice.id,
        _ => typed.trim().to_ascii_uppercase(),
    }
}

/// Whether the size field means a share/coin quantity or a dollar amount.
/// `risk/validate.rs` requires exactly one of `qty`/`notional`, so this is a
/// mode rather than two independent fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SizeMode {
    Qty,
    Notional,
}

/// What the operator is editing.
///
/// Every field is a `String` because every field is a text input or a select
/// value; parsing happens in [`validate_draft`] and nowhere else. There is
/// **no `client_order_id` here on purpose** — the idempotency key is minted at
/// the Editing → Reviewing transition ([`crate::order::state::review`]) and
/// lives only inside the `ReviewedOrder` snapshot, so an edit cannot carry a
/// stale key forward. See the plan's settled decision 2 and the `HAZARD`
/// comment at `core-api/src/submit/http.rs:392-406`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OrderDraft {
    pub instrument_id: String,
    pub side: String,
    pub order_type: String,
    /// True for `order_class: "bracket"`. At most one of `bracket`,
    /// `stop_only` and `post_fill_stop` is set; the ticket's protection
    /// selector owns that invariant and [`validate_draft`] enforces it.
    pub bracket: bool,
    /// `order_class: "oto"` with a stop-loss leg only. Passes the same risk
    /// checks as a bracket (`risk/validate.rs`'s oto stop-only test) and,
    /// like a bracket, is refused for crypto and out of hours.
    pub stop_only: bool,
    /// Send `stop_loss_price` as `protective_stop_px`: core-api places a
    /// broker-held stop once the entry fills (R-BL9). The one protection the
    /// broker accepts for crypto and extended-hours entries (gap #2). Buy
    /// entries only: core-api protects a sell as a short (see
    /// [`validate_draft`]). An equity stop elects on regular-session prints
    /// only, so it does not cover moves outside regular hours.
    pub post_fill_stop: bool,
    pub size_mode: SizeMode,
    pub size: String,
    pub limit_price: String,
    pub stop_price: String,
    pub take_profit_price: String,
    pub stop_loss_price: String,
    /// Optional. Empty means a **plain stop** exit, which is valid and must
    /// never become a `null` on the wire (LESSONS f60e356).
    pub stop_loss_limit_price: String,
    /// What the operator asked for. What will actually be sent is
    /// [`derive_time_in_force`]'s output.
    pub requested_tif: String,
    /// Route this order to the pre-market / after-hours session.
    ///
    /// Off on every new ticket and never remembered between orders (operator
    /// decision, 2026-08-16: "only if I request"). Equities only, limit orders
    /// only — [`validate_draft`] says so rather than the checkbox quietly
    /// clearing itself, because a box that unticks when you change order type
    /// is a box you stop trusting.
    pub extended_hours: bool,
}

impl OrderDraft {
    /// An empty, editable starting point. Deliberately not a `Default` impl on
    /// [`OrderRequest`]: a defaulted *request* is never meaningful, but a
    /// blank *draft* is exactly what an operator starts from. It has no size,
    /// so it does not validate.
    pub fn blank(instrument_id: &str) -> OrderDraft {
        OrderDraft {
            instrument_id: instrument_id.to_string(),
            side: "buy".into(),
            order_type: "market".into(),
            bracket: false,
            stop_only: false,
            post_fill_stop: false,
            // Off on every new ticket, deliberately: extended hours is asked
            // for per order, never inherited from the last one.
            extended_hours: false,
            size_mode: SizeMode::Qty,
            size: String::new(),
            limit_price: String::new(),
            stop_price: String::new(),
            take_profit_price: String::new(),
            stop_loss_price: String::new(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }
}

/// One advisory problem with a draft. `field` names the input to attach it to;
/// `message` is shown as a text node, never as HTML.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DraftIssue {
    pub field: &'static str,
    pub message: String,
}

fn issue(field: &'static str, message: impl Into<String>) -> DraftIssue {
    DraftIssue {
        field,
        message: message.into(),
    }
}

/// A positive decimal, parsed exactly as the server parses it.
fn positive(raw: &str) -> Option<Decimal> {
    parse_money(raw).filter(|d| *d > Decimal::ZERO)
}

/// The tail of a "the broker refuses legs here" message: a post-fill stop
/// is what still works, except on a crypto sell, where [`validate_draft`]
/// refuses it too, so it must not be suggested there.
fn remedy(side: &str, crypto: bool) -> &'static str {
    match (side, crypto) {
        ("sell", true) => "; a crypto sell can carry no broker-held stop",
        ("sell", false) => "; a post-fill stop still protects a short",
        _ => "; use a post-fill stop",
    }
}

/// A quantity that parses positive and is not a whole number.
pub fn is_fractional(raw: &str) -> bool {
    positive(raw).is_some_and(|q| q.fract() != Decimal::ZERO)
}

/// The effective `time_in_force` and, when they differ, the value the operator
/// asked for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DerivedTif {
    /// What will actually be sent, and what Alpaca will actually apply.
    pub effective: String,
    /// `Some(requested)` when the effective value is not what was asked for.
    /// The review panel must say so — see spec finding I4.
    pub coerced_from: Option<String>,
}

/// Derive the time in force core-api will actually use.
///
/// `submit::order::build_alpaca_order` (`submit/order.rs:33-38`):
///
/// ```text
/// // Crypto is always GTC regardless of what the caller asked for.
/// let tif = if inst.asset_class == AssetClass::Crypto { "gtc" } else { req.time_in_force.as_str() };
/// ```
///
/// Pinned server-side by `crypto_uses_slashed_symbol_and_forces_gtc`
/// (`submit/order.rs:98-108`), which sends `"day"` for a crypto order and
/// asserts the mapped Alpaca body carries `"gtc"`.
pub fn derive_time_in_force(asset_class: AssetClass, requested: &str) -> DerivedTif {
    let requested = requested.trim();
    match asset_class {
        AssetClass::Crypto => DerivedTif {
            effective: "gtc".into(),
            coerced_from: if requested == "gtc" {
                None
            } else {
                Some(requested.to_string())
            },
        },
        AssetClass::UsEquity => DerivedTif {
            effective: requested.to_string(),
            coerced_from: None,
        },
    }
}

/// Every advisory problem with a draft — all of them, never just the first.
/// The server is not fail-fast either (`risk/validate.rs::evaluate` collects
/// into one `Vec`), and an operator fixing one field per round trip is how a
/// fat-finger survives long enough to reach the broker.
///
/// Validates exactly the strings [`to_request`] will emit, so a draft that
/// passes here and a request that reaches core-api are parsing identical bytes.
pub fn validate_draft(d: &OrderDraft, choices: &[InstrumentChoice]) -> Vec<DraftIssue> {
    let mut out = Vec::new();

    let instrument_id = d.instrument_id.trim();
    let choice = resolve_choice(choices, instrument_id);
    let crypto = choice
        .as_ref()
        .is_some_and(|c| c.asset_class == AssetClass::Crypto);
    if choice.is_none() {
        out.push(issue(
            "instrument_id",
            format!("unknown instrument {instrument_id:?}"),
        ));
    }

    // Extended hours mirrors core-api's rule (`risk::validate::extended_hours`)
    // so the operator is told at review time instead of after a round trip.
    // The server stays authoritative; this is not a substitute for it.
    if d.extended_hours {
        if d.order_type.trim() != "limit" {
            out.push(issue(
                "extended_hours",
                "extended hours requires a limit order".to_string(),
            ));
        }
        if choice
            .as_ref()
            .is_some_and(|c| c.asset_class == AssetClass::Crypto)
        {
            out.push(issue(
                "extended_hours",
                "crypto trades 24/7 — extended hours does not apply".to_string(),
            ));
        }
    }

    let side = d.side.trim();
    if !SIDES.contains(&side) {
        out.push(issue(
            "side",
            format!("side must be buy or sell, got {side:?}"),
        ));
    }

    let order_type = d.order_type.trim();
    if !ORDER_TYPES.contains(&order_type) {
        out.push(issue(
            "order_type",
            format!("unknown order type {order_type:?}"),
        ));
    }

    // Auction orders, mirroring `risk::validate::auction` (all but the
    // time-of-day window, which needs the server's clock).
    let requested_tif = d.requested_tif.trim();
    if matches!(requested_tif, "opg" | "cls") {
        let what = tif_label(requested_tif);
        if choice
            .as_ref()
            .is_some_and(|c| c.asset_class == AssetClass::Crypto)
        {
            out.push(issue(
                "requested_tif",
                format!("{what} is for US stocks only; crypto has no auction"),
            ));
        }
        if !matches!(d.order_type.trim(), "market" | "limit") {
            out.push(issue(
                "requested_tif",
                format!("{what} takes a market or limit order"),
            ));
        }
        if d.size_mode == SizeMode::Notional {
            out.push(issue(
                "size",
                format!("{what} needs a whole-share quantity, not a dollar amount"),
            ));
        } else if positive(d.size.trim()).is_some_and(|q| q.fract() != Decimal::ZERO) {
            out.push(issue(
                "size",
                format!("{what} needs a whole-share quantity"),
            ));
        }
        if d.bracket {
            out.push(issue("bracket", format!("{what} can't carry a bracket")));
        }
        // core-api refuses any order_class on an auction, `oto` included.
        if d.stop_only {
            out.push(issue(
                "protection",
                format!("{what} can't carry a stop-only leg{}", remedy(side, crypto)),
            ));
        }
        if d.extended_hours {
            out.push(issue(
                "extended_hours",
                format!("{what} can't use extended hours"),
            ));
        }
    }

    // Presence only, matching `well_formed`. The effective value is what gets
    // checked, because that is what gets sent.
    if let Some(c) = choice {
        if derive_time_in_force(c.asset_class, &d.requested_tif)
            .effective
            .is_empty()
        {
            out.push(issue("requested_tif", "time in force is required"));
        }
    }

    let size = d.size.trim();
    let size_label = match d.size_mode {
        SizeMode::Qty => "quantity",
        SizeMode::Notional => "notional",
    };
    if size.is_empty() {
        out.push(issue("size", format!("{size_label} is required")));
    } else if positive(size).is_none() {
        out.push(issue(
            "size",
            format!("{size_label} must be a positive decimal"),
        ));
    }

    let limit_price = d.limit_price.trim();
    let stop_price = d.stop_price.trim();
    let wants_limit = matches!(order_type, "limit" | "stop_limit");
    let wants_stop = matches!(order_type, "stop" | "stop_limit");
    if wants_limit {
        if limit_price.is_empty() {
            out.push(issue(
                "limit_price",
                format!("{order_type} order requires a limit price"),
            ));
        } else if positive(limit_price).is_none() {
            out.push(issue(
                "limit_price",
                "limit price must be a positive decimal",
            ));
        }
    }
    if wants_stop {
        if stop_price.is_empty() {
            out.push(issue(
                "stop_price",
                format!("{order_type} order requires a stop price"),
            ));
        } else if positive(stop_price).is_none() {
            out.push(issue("stop_price", "stop price must be a positive decimal"));
        }
    }

    let protections = [d.bracket, d.stop_only, d.post_fill_stop]
        .iter()
        .filter(|on| **on)
        .count();
    if protections > 1 {
        out.push(issue(
            "protection",
            "choose one kind of protection".to_string(),
        ));
    }
    if d.bracket || d.stop_only {
        let what = if d.bracket {
            "a bracket"
        } else {
            "a stop-only leg"
        };
        if crypto {
            out.push(issue(
                "protection",
                format!(
                    "the broker refuses {what} on crypto{}",
                    remedy(side, crypto)
                ),
            ));
        }
        // Only where the box applies (a limit order on an equity), matching
        // the selector's `legs_refused`; a box left ticked on a market order
        // is already refused on its own field, and that is the fix to show.
        if d.extended_hours && d.order_type.trim() == "limit" && !crypto {
            out.push(issue(
                "protection",
                format!(
                    "the broker refuses {what} out of hours{}",
                    remedy(side, crypto)
                ),
            ));
        }
        // Alpaca takes an advanced order class on whole-share orders only; a
        // dollar amount is always fractional. Measured on paper:
        // docs/verification/2026-08-04-r-bl8-bot-emitted-order.md. Without
        // this the order reaches the broker and comes back a 502.
        if d.size_mode == SizeMode::Notional {
            out.push(issue(
                "protection",
                format!("the broker refuses {what} on a dollar amount; size in whole shares"),
            ));
        } else if is_fractional(d.size.trim()) {
            out.push(issue(
                "protection",
                format!("the broker refuses {what} on a fractional quantity; use whole shares"),
            ));
        }
    }
    // core-api's fill trigger treats every post-fill row as an ENTRY and
    // protects it on the opposite side (`submit/protect/plan.rs`): a sell is
    // read as a short being opened, so its "stop" is a BUY. On a stock that
    // buy carries `BuyToClose`, so it protects a real short and the broker
    // refuses it when the sell only trims a long; it is the one broker-held
    // stop a short can have out of hours or at an auction. Crypto cannot be
    // short and its stops carry no intent, so on a crypto sell (always a
    // reduction) that buy would rebuy what was just sold. Refused there only.
    if d.post_fill_stop && side == "sell" && crypto {
        out.push(issue(
            "protection",
            "a post-fill stop on a crypto sell would make core-api buy back what you sold (crypto cannot be short)".to_string(),
        ));
    }
    if d.stop_only || d.post_fill_stop {
        let sl = d.stop_loss_price.trim();
        let sl_value = positive(sl);
        if sl.is_empty() {
            out.push(issue("stop_loss_price", "a stop-loss price is required"));
        } else if sl_value.is_none() {
            out.push(issue(
                "stop_loss_price",
                "stop-loss price must be a positive decimal",
            ));
        }
        if d.stop_only {
            let sl_limit = d.stop_loss_limit_price.trim();
            if !sl_limit.is_empty() && positive(sl_limit).is_none() {
                out.push(issue(
                    "stop_loss_limit_price",
                    "stop-loss limit price, when given, must be a positive decimal",
                ));
            }
        }
        // Side-aware, when the entry price is known: a stop on the wrong side
        // of the entry is a typo, and for a post-fill stop core-api answers a
        // stop already through the market by CLOSING the new position at
        // market right after it fills (`plan.rs::through_action`). A market
        // entry has no price here; the server's checks stay authoritative.
        // A stop_limit can fill anywhere between trigger and limit, so judge
        // against the tighter of the two, as core-api's
        // `protective_stop_refusal` does.
        let entry = match order_type {
            "limit" => positive(d.limit_price.trim()),
            "stop" => positive(d.stop_price.trim()),
            "stop_limit" => match (
                positive(d.stop_price.trim()),
                positive(d.limit_price.trim()),
            ) {
                (Some(s), Some(l)) if side == "buy" => Some(s.min(l)),
                (Some(s), Some(l)) => Some(s.max(l)),
                (one, other) => one.or(other),
            },
            _ => None,
        };
        if let (Some(entry), Some(stop)) = (entry, sl_value) {
            let wrong_side = match side {
                "buy" => stop >= entry,
                "sell" => stop <= entry,
                _ => false,
            };
            if wrong_side {
                let want = if side == "buy" { "below" } else { "above" };
                out.push(issue(
                    "stop_loss_price",
                    format!(
                        "a {side} stop-loss must be {want} the entry: stop {stop} vs entry {entry}"
                    ),
                ));
            }
        }
    }

    if d.bracket {
        let tp = d.take_profit_price.trim();
        let sl = d.stop_loss_price.trim();
        let sl_limit = d.stop_loss_limit_price.trim();
        let tp_value = positive(tp);
        let sl_value = positive(sl);
        if tp.is_empty() {
            out.push(issue(
                "take_profit_price",
                "a bracket requires a take-profit price",
            ));
        } else if tp_value.is_none() {
            out.push(issue(
                "take_profit_price",
                "take-profit price must be a positive decimal",
            ));
        }
        if sl.is_empty() {
            out.push(issue(
                "stop_loss_price",
                "a bracket requires a stop-loss price",
            ));
        } else if sl_value.is_none() {
            out.push(issue(
                "stop_loss_price",
                "stop-loss price must be a positive decimal",
            ));
        }
        // Optional: absent is a valid PLAIN STOP exit and is never an error
        // (LESSONS f60e356). Only a present-and-not-positive value is.
        if !sl_limit.is_empty() && positive(sl_limit).is_none() {
            out.push(issue(
                "stop_loss_limit_price",
                "stop-loss limit price, when given, must be a positive decimal",
            ));
        }
        // Side-aware geometry, mirroring `bracket_legs` (:215-242): only when
        // both legs parse positive and the side is one this build knows, so a
        // malformed side is not reported twice.
        if let (Some(target), Some(stop)) = (tp_value, sl_value) {
            let inverted = match side {
                "buy" => target <= stop,
                "sell" => target >= stop,
                _ => false,
            };
            if inverted {
                out.push(issue(
                    "take_profit_price",
                    format!(
                        "{side} bracket geometry inverted: take-profit {target} vs stop-loss {stop}"
                    ),
                ));
            }
        }
    }

    out
}

/// Build the request body from a draft.
///
/// Trims every value once, here, so validation and the wire see identical
/// bytes. Emits only the price fields the order type actually uses, so a value
/// left behind by a since-changed order type cannot reach core-api and turn an
/// otherwise fine order into a `Malformed` rejection.
///
/// The time-in-force on the wire is **derived here**, from `d`'s own
/// `instrument_id` and `requested_tif` — it is never accepted as a parameter.
/// An earlier version took a pre-derived [`DerivedTif`], which had no
/// structural tie to `d`: a future caller could derive it against a
/// *different* instrument's asset class and pair it with this draft, reopening
/// spec finding I4 exactly, with the type system offering no resistance.
/// Deriving internally closes that: there is no parameter through which a
/// mismatched instrument/TIF pairing could be smuggled in. `choices` is the
/// same registry-backed list [`validate_draft`] resolves `instrument_id`
/// against, so the two always agree on the instrument's asset class.
///
/// Returns `None` only when `instrument_id` does not resolve against
/// `choices` — i.e. the draft did not pass [`validate_draft`]. This is not a
/// second validation pass; callers must validate first.
pub fn to_request(
    d: &OrderDraft,
    choices: &[InstrumentChoice],
    client_order_id: String,
) -> Option<OrderRequest> {
    let choice = resolve_choice(choices, &d.instrument_id)?;
    let tif = derive_time_in_force(choice.asset_class, &d.requested_tif);

    let size = d.size.trim().to_string();
    let order_type = d.order_type.trim().to_string();
    let some_if_present = |s: &str| {
        let t = s.trim();
        if t.is_empty() {
            None
        } else {
            Some(t.to_string())
        }
    };

    // Verbatim, not coerced: `validate_draft` has already refused the
    // combinations the broker rejects, and silently dropping a flag the
    // operator ticked is how a missed fill becomes a mystery.
    let extended_hours = d.extended_hours;

    let (qty, notional) = match d.size_mode {
        SizeMode::Qty => (some_if_present(&size), None),
        SizeMode::Notional => (None, some_if_present(&size)),
    };

    let limit_price = if matches!(order_type.as_str(), "limit" | "stop_limit") {
        some_if_present(&d.limit_price)
    } else {
        None
    };
    let stop_price = if matches!(order_type.as_str(), "stop" | "stop_limit") {
        some_if_present(&d.stop_price)
    } else {
        None
    };

    let (order_class, take_profit, stop_loss) = if d.bracket {
        (
            "bracket".to_string(),
            some_if_present(&d.take_profit_price).map(|limit_price| TakeProfit { limit_price }),
            some_if_present(&d.stop_loss_price).map(|stop_price| StopLoss {
                stop_price,
                limit_price: some_if_present(&d.stop_loss_limit_price),
            }),
        )
    } else if d.stop_only {
        (
            "oto".to_string(),
            None,
            some_if_present(&d.stop_loss_price).map(|stop_price| StopLoss {
                stop_price,
                limit_price: some_if_present(&d.stop_loss_limit_price),
            }),
        )
    } else {
        (String::new(), None, None)
    };
    let protective_stop_px = if d.post_fill_stop {
        some_if_present(&d.stop_loss_price)
    } else {
        None
    };

    Some(OrderRequest {
        instrument_id: d.instrument_id.trim().to_string(),
        side: d.side.trim().to_string(),
        order_type,
        order_class,
        qty,
        notional,
        limit_price,
        stop_price,
        take_profit,
        stop_loss,
        time_in_force: tif.effective,
        extended_hours,
        client_order_id,
        idea_id: None,
        protective_stop_px,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn choices() -> Vec<InstrumentChoice> {
        instrument_choices()
    }

    fn equity_market_buy() -> OrderDraft {
        OrderDraft {
            extended_hours: false,
            instrument_id: "AAPL.US".into(),
            side: "buy".into(),
            order_type: "market".into(),
            bracket: false,
            stop_only: false,
            post_fill_stop: false,
            size_mode: SizeMode::Qty,
            size: "10".into(),
            limit_price: String::new(),
            stop_price: String::new(),
            take_profit_price: String::new(),
            stop_loss_price: String::new(),
            stop_loss_limit_price: String::new(),
            requested_tif: "day".into(),
        }
    }

    fn fields(d: &OrderDraft) -> Vec<&'static str> {
        validate_draft(d, &choices())
            .iter()
            .map(|i| i.field)
            .collect()
    }

    #[test]
    fn a_whole_share_market_or_limit_stock_order_can_go_to_either_auction() {
        for tif in ["opg", "cls"] {
            let mut d = equity_market_buy();
            d.requested_tif = tif.into();
            assert!(validate_draft(&d, &choices()).is_empty(), "{tif}");
            d.order_type = "limit".into();
            d.limit_price = "190.50".into();
            assert!(validate_draft(&d, &choices()).is_empty(), "{tif} limit");
            assert!(auction_hint(tif).is_some());
        }
        assert!(auction_hint("day").is_none());
        assert_eq!(tif_label("cls"), "At the close (CLS)");
    }

    #[test]
    fn auction_orders_refuse_what_alpaca_would() {
        let base = || {
            let mut d = equity_market_buy();
            d.requested_tif = "opg".into();
            d
        };
        let mut stop = base();
        stop.order_type = "stop".into();
        stop.stop_price = "180".into();
        assert!(fields(&stop).contains(&"requested_tif"));

        let mut frac = base();
        frac.size = "2.5".into();
        assert_eq!(fields(&frac), ["size"]);

        let mut dollars = base();
        dollars.size_mode = SizeMode::Notional;
        dollars.size = "500".into();
        assert_eq!(fields(&dollars), ["size"]);

        let mut ext = base();
        ext.order_type = "limit".into();
        ext.limit_price = "190".into();
        ext.extended_hours = true;
        assert_eq!(fields(&ext), ["extended_hours"]);

        let mut bracket = base();
        bracket.bracket = true;
        assert!(fields(&bracket).contains(&"bracket"));

        // core-api refuses every order_class on an auction, so stop-only is
        // refused too; a post-fill stop sends no order_class and is allowed.
        let mut oto = base();
        oto.stop_only = true;
        oto.stop_loss_price = "180".into();
        assert_eq!(fields(&oto), ["protection"]);
        let mut post_fill = base();
        post_fill.post_fill_stop = true;
        post_fill.stop_loss_price = "180".into();
        assert!(fields(&post_fill).is_empty());

        let mut crypto = base();
        crypto.instrument_id = "BTC-USD.X".into();
        crypto.size = "1".into();
        let msgs: Vec<String> = validate_draft(&crypto, &choices())
            .into_iter()
            .map(|i| i.message)
            .collect();
        assert!(
            msgs.iter().any(|m| m.contains("crypto has no auction")),
            "{msgs:?}"
        );
    }

    #[test]
    fn a_post_fill_stop_is_refused_on_a_crypto_sell_only() {
        // core-api protects a post-fill row as an entry on the opposite side,
        // so on a sell it places a BUY. On crypto (no shorts, no intent) that
        // rebuys what was sold: refused.
        let mut crypto = equity_market_buy();
        crypto.instrument_id = "BTC-USD.X".into();
        crypto.size = "0.01".into();
        crypto.side = "sell".into();
        crypto.post_fill_stop = true;
        crypto.stop_loss_price = "70000".into();
        assert!(fields(&crypto).contains(&"protection"));
        crypto.side = "buy".into();
        crypto.stop_loss_price = "50000".into();
        assert!(fields(&crypto).is_empty());

        // On a stock the BUY is buy-to-close: it protects a short, and is
        // the only broker-held stop an extended-hours short can carry.
        // Second-round review, 2026-10-08.
        let mut short = equity_market_buy();
        short.side = "sell".into();
        short.order_type = "limit".into();
        short.limit_price = "190".into();
        short.extended_hours = true;
        short.post_fill_stop = true;
        short.stop_loss_price = "200".into();
        assert!(fields(&short).is_empty(), "{:?}", fields(&short));
    }

    #[test]
    fn a_single_stop_on_the_wrong_side_of_a_known_entry_is_refused() {
        let base = || {
            let mut d = equity_market_buy();
            d.order_type = "limit".into();
            d.limit_price = "190".into();
            d.stop_loss_price = "195".into();
            d
        };
        let mut post_fill = base();
        post_fill.post_fill_stop = true;
        assert_eq!(fields(&post_fill), ["stop_loss_price"]);
        post_fill.stop_loss_price = "185".into();
        assert!(fields(&post_fill).is_empty());

        let mut oto_buy = base();
        oto_buy.stop_only = true;
        assert_eq!(fields(&oto_buy), ["stop_loss_price"]);

        // A short: the stop belongs above the entry.
        let mut oto_sell = base();
        oto_sell.side = "sell".into();
        oto_sell.stop_only = true;
        assert!(fields(&oto_sell).is_empty());
        oto_sell.stop_loss_price = "185".into();
        assert_eq!(fields(&oto_sell), ["stop_loss_price"]);

        // stop_limit: the tighter of trigger and limit.
        let mut sl = base();
        sl.order_type = "stop_limit".into();
        sl.stop_price = "200".into();
        sl.limit_price = "205".into();
        sl.post_fill_stop = true;
        sl.stop_loss_price = "202".into();
        assert_eq!(fields(&sl), ["stop_loss_price"]);
        sl.stop_loss_price = "199".into();
        assert!(fields(&sl).is_empty(), "{:?}", fields(&sl));

        // A market entry has no price to compare against here.
        let mut market = equity_market_buy();
        market.post_fill_stop = true;
        market.stop_loss_price = "999".into();
        assert!(fields(&market).is_empty());

        // A stop-only leg's optional limit must be positive when given.
        let mut oto_limit = base();
        oto_limit.stop_only = true;
        oto_limit.stop_loss_price = "185".into();
        oto_limit.stop_loss_limit_price = "-1".into();
        assert_eq!(fields(&oto_limit), ["stop_loss_limit_price"]);
    }

    #[test]
    fn the_instrument_list_is_the_registry_not_a_hardcoded_subset() {
        // The ticket must offer everything core-api will accept, and must know
        // each one's asset class for the time-in-force derivation.
        //
        // Since W-BL6 (2026-08-09) this function is ALSO the quote table's and
        // both WebSocket subscriptions' source, via
        // `screens::dashboard::instruments()` — the hand-maintained 4-of-5
        // const that used to sit there is gone, and its two drifts (ETH-USD.X
        // vanishing, SOXL.US orderable-but-unquoted) are gone with it.
        // `dashboard`'s `the_quote_table_equals_the_registry` pins the equality
        // from that side; this test pins what the registry must contain.
        let c = choices();
        // 6 since SOXS.US joined the registry (2026-08-13) for a strategy
        // brief: adding an instrument anywhere makes it orderable AND quoted
        // here, with no edit to this screen. That is the W-BL6 guarantee
        // working, and the reason this count moves rather than staying pinned.
        // 8 since SOXX.US joined (2026-12-01) for the index watch's chart.
        assert_eq!(c.len(), 8, "{c:?}");
        let ids: Vec<&str> = c.iter().map(|i| i.id.as_str()).collect();
        assert!(ids.contains(&"AAPL.US"));
        assert!(ids.contains(&"SPY.US"));
        assert!(ids.contains(&"SOXL.US"));
        assert!(ids.contains(&"BTC-USD.X"));
        assert!(ids.contains(&"ETH-USD.X"));
        let btc = c.iter().find(|i| i.id == "BTC-USD.X").expect("BTC");
        assert_eq!(btc.asset_class, AssetClass::Crypto);
        let aapl = c.iter().find(|i| i.id == "AAPL.US").expect("AAPL");
        assert_eq!(aapl.asset_class, AssetClass::UsEquity);
    }

    #[test]
    fn crypto_time_in_force_is_derived_to_gtc_and_the_coercion_is_reported() {
        // Spec finding I4. submit/order.rs:33-38 rewrites this silently on
        // the way to Alpaca. The ticket must be able to SAY so.
        let t = derive_time_in_force(AssetClass::Crypto, "day");
        assert_eq!(t.effective, "gtc");
        assert_eq!(t.coerced_from.as_deref(), Some("day"));
    }

    #[test]
    fn crypto_gtc_is_not_reported_as_a_coercion() {
        let t = derive_time_in_force(AssetClass::Crypto, "gtc");
        assert_eq!(t.effective, "gtc");
        assert_eq!(t.coerced_from, None);
    }

    #[test]
    fn equity_time_in_force_passes_through_untouched() {
        for requested in ["day", "gtc"] {
            let t = derive_time_in_force(AssetClass::UsEquity, requested);
            assert_eq!(t.effective, requested);
            assert_eq!(t.coerced_from, None);
        }
    }

    #[test]
    fn a_valid_market_draft_produces_no_issues() {
        assert_eq!(validate_draft(&equity_market_buy(), &choices()), vec![]);
    }

    #[test]
    fn to_request_carries_the_derived_time_in_force_not_the_requested_one() {
        // So order_submissions.request echoes what the broker was actually
        // told, closing the audit gap finding I4 names.
        let mut d = equity_market_buy();
        d.instrument_id = "BTC-USD.X".into();
        d.size = "0.001".into();
        d.requested_tif = "day".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("BTC-USD.X is in the registry");
        assert_eq!(req.time_in_force, "gtc");
    }

    #[test]
    fn to_request_always_derives_tif_from_its_own_draft_never_a_caller_supplied_pairing() {
        // Structural guarantee for spec finding I4: to_request takes no
        // DerivedTif parameter, so there is no way to call it with a TIF
        // derived against a different instrument's asset class. Flipping
        // instrument_id from equity to crypto -- nothing else touched --
        // flips the wire TIF from "day" to "gtc" on its own, because the
        // derivation is read out of `d` internally rather than handed in.
        let mut d = equity_market_buy();
        d.requested_tif = "day".into();
        let equity_req = to_request(&d, &choices(), "capy-1".into()).expect("AAPL.US is known");
        assert_eq!(equity_req.time_in_force, "day");

        d.instrument_id = "BTC-USD.X".into();
        d.size = "0.001".into();
        let crypto_req = to_request(&d, &choices(), "capy-2".into()).expect("BTC-USD.X is known");
        assert_eq!(crypto_req.time_in_force, "gtc");
    }

    #[test]
    fn to_request_returns_none_for_an_instrument_the_registry_does_not_know() {
        // Callers must validate first (validate_draft flags this instrument
        // as unknown); to_request is not a second validation pass, but it
        // must not fabricate an asset class -- and therefore a TIF -- for an
        // instrument it cannot resolve.
        let mut d = equity_market_buy();
        d.instrument_id = "NOPE".into();
        assert!(to_request(&d, &choices(), "capy-1".into()).is_none());
    }

    #[test]
    fn to_request_trims_whitespace_and_otherwise_sends_the_operators_digits_verbatim() {
        // Trimming is normalization of an input field, not rounding of money.
        // It happens ONCE, here, so validation and the wire see identical
        // bytes -- the server does not trim (risk/validate.rs::money_str), so
        // an untrimmed value would validate here and be rejected there.
        let mut d = equity_market_buy();
        d.size = "  0.00010000  ".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("AAPL.US is known");
        assert_eq!(req.qty.as_deref(), Some("0.00010000"));
    }

    #[test]
    fn to_request_sends_only_the_price_fields_the_order_type_uses() {
        let mut d = equity_market_buy();
        d.order_type = "limit".into();
        d.limit_price = "100".into();
        // Left over in the form from a previous order-type selection; it must
        // not reach the wire, where a stray unparseable value would be a
        // Malformed violation on an otherwise fine order.
        d.stop_price = "junk".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("AAPL.US is known");
        assert_eq!(req.limit_price.as_deref(), Some("100"));
        assert_eq!(req.stop_price, None);
    }

    #[test]
    fn a_notional_draft_sends_notional_and_no_qty() {
        let mut d = equity_market_buy();
        d.size_mode = SizeMode::Notional;
        d.size = "500".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("AAPL.US is known");
        assert_eq!(req.notional.as_deref(), Some("500"));
        assert_eq!(req.qty, None);
    }

    #[test]
    fn a_bracket_draft_sends_both_legs_and_omits_an_absent_stop_limit() {
        let mut d = equity_market_buy();
        d.order_type = "limit".into();
        d.limit_price = "100".into();
        d.bracket = true;
        d.take_profit_price = "110".into();
        d.stop_loss_price = "95".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("AAPL.US is known");
        assert_eq!(req.order_class, "bracket");
        assert_eq!(
            req.take_profit,
            Some(TakeProfit {
                limit_price: "110".into()
            })
        );
        assert_eq!(
            req.stop_loss,
            Some(StopLoss {
                stop_price: "95".into(),
                limit_price: None,
            })
        );
    }

    #[test]
    fn a_non_bracket_draft_sends_no_order_class_and_no_legs() {
        let mut d = equity_market_buy();
        // Values left in the bracket fields from a toggled-off bracket must
        // not leak onto the wire.
        d.take_profit_price = "110".into();
        d.stop_loss_price = "95".into();
        let req = to_request(
            &d,
            &choices(),
            "capy-1b4e28ba-2fa1-11d2-883f-0016d3cca427".into(),
        )
        .expect("AAPL.US is known");
        assert_eq!(req.order_class, "");
        assert_eq!(req.take_profit, None);
        assert_eq!(req.stop_loss, None);
    }

    #[test]
    fn validation_flags_every_problem_at_once_never_just_the_first() {
        // The server is not fail-fast (risk/validate.rs::evaluate) and
        // neither is this: an operator fixing one field at a time, one round
        // trip at a time, is how a fat-finger survives to the broker.
        let mut d = equity_market_buy();
        d.instrument_id = "NOPE".into();
        d.side = "long".into();
        d.size = String::new();
        let issues = validate_draft(&d, &choices());
        assert!(issues.len() >= 3, "{issues:?}");
        assert!(issues.iter().any(|i| i.field == "instrument_id"));
        assert!(issues.iter().any(|i| i.field == "side"));
        assert!(issues.iter().any(|i| i.field == "size"));
    }

    /// One row of the directional table below: a draft, and whether core-api's
    /// SHAPE validators (`well_formed` + `bracket_legs`) would reject it.
    struct Case {
        name: &'static str,
        draft: OrderDraft,
        server_rejects: bool,
    }

    fn directional_cases() -> Vec<Case> {
        let base = equity_market_buy();
        let with = |f: &dyn Fn(&mut OrderDraft)| {
            let mut d = base.clone();
            f(&mut d);
            d
        };
        vec![
            Case {
                name: "plain equity market buy",
                draft: base.clone(),
                server_rejects: false,
            },
            Case {
                name: "crypto market buy, fractional qty",
                draft: with(&|d| {
                    d.instrument_id = "BTC-USD.X".into();
                    d.size = "0.001".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "notional buy",
                draft: with(&|d| {
                    d.size_mode = SizeMode::Notional;
                    d.size = "500".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sell (shortability is server-only state, shape is fine)",
                draft: with(&|d| d.side = "sell".into()),
                server_rejects: false,
            },
            Case {
                name: "limit order with a price",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "stop_limit with both prices",
                draft: with(&|d| {
                    d.order_type = "stop_limit".into();
                    d.limit_price = "101".into();
                    d.stop_price = "100".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane long bracket",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane long bracket with a stop-limit exit",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                    d.stop_loss_limit_price = "94.5".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "sane short bracket",
                draft: with(&|d| {
                    d.side = "sell".into();
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "90".into();
                    d.stop_loss_price = "105".into();
                }),
                server_rejects: false,
            },
            Case {
                name: "many decimal places (server's from_str rounds, it does not reject)",
                // 29 fractional digits, one past rust_decimal's 28-digit scale
                // cap: from_str rounds this to 1.0000000000000000000000000001
                // rather than erroring, and the rounded value is still
                // strictly positive. (A string with enough LEADING zeros past
                // 28 digits rounds all the way to zero and both sides reject
                // it -- that is a different case, not this one.)
                draft: with(&|d| d.size = "1.00000000000000000000000000009".into()),
                server_rejects: false,
            },
            // --- cases the server DOES reject on shape ---
            Case {
                name: "unknown instrument",
                draft: with(&|d| d.instrument_id = "NOPE".into()),
                server_rejects: true,
            },
            Case {
                name: "bad side",
                draft: with(&|d| d.side = "long".into()),
                server_rejects: true,
            },
            Case {
                name: "bad order type",
                draft: with(&|d| d.order_type = "trailing_stop".into()),
                server_rejects: true,
            },
            Case {
                name: "no size at all",
                draft: with(&|d| d.size = String::new()),
                server_rejects: true,
            },
            Case {
                name: "zero size",
                draft: with(&|d| d.size = "0".into()),
                server_rejects: true,
            },
            Case {
                name: "negative size",
                draft: with(&|d| d.size = "-1".into()),
                server_rejects: true,
            },
            Case {
                name: "unparseable size",
                draft: with(&|d| d.size = "ten".into()),
                server_rejects: true,
            },
            Case {
                name: "limit order with no limit price",
                draft: with(&|d| d.order_type = "limit".into()),
                server_rejects: true,
            },
            Case {
                name: "stop order with no stop price",
                draft: with(&|d| d.order_type = "stop".into()),
                server_rejects: true,
            },
            Case {
                name: "stop_limit missing both prices",
                draft: with(&|d| d.order_type = "stop_limit".into()),
                server_rejects: true,
            },
            Case {
                name: "limit price present but not positive",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "0".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket with no take profit",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket with no stop loss",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "bracket stop-limit leg present but not positive",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "95".into();
                    d.stop_loss_limit_price = "-1".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "inverted long bracket",
                draft: with(&|d| {
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "90".into();
                    d.stop_loss_price = "95".into();
                }),
                server_rejects: true,
            },
            Case {
                name: "inverted short bracket",
                draft: with(&|d| {
                    d.side = "sell".into();
                    d.order_type = "limit".into();
                    d.limit_price = "100".into();
                    d.bracket = true;
                    d.take_profit_price = "110".into();
                    d.stop_loss_price = "105".into();
                }),
                server_rejects: true,
            },
        ]
    }

    #[test]
    fn client_validation_never_rejects_what_the_server_would_accept() {
        // THE DIRECTIONAL RULE. Client validation is advisory. A false accept
        // costs one round trip; a false reject blocks a legitimate trade with
        // no way around it, which is worse. So: client_rejects => the server
        // would have rejected too.
        //
        // `server_rejects` is transcribed from risk/validate.rs's well_formed
        // (:74-170) and bracket_legs (:175-243) -- the only two validators
        // whose inputs the browser has. marketability, freshness, size_limits
        // and shortability all depend on server-only state and are NOT
        // mirrored, so the server may additionally reject a case marked
        // false; that direction is allowed and is not what this asserts.
        let choices = choices();
        for case in directional_cases() {
            let issues = validate_draft(&case.draft, &choices);
            if !issues.is_empty() {
                assert!(
                    case.server_rejects,
                    "client rejected a draft the server accepts ({}): {issues:?}",
                    case.name
                );
            }
        }
    }

    #[test]
    fn resolve_choice_accepts_registry_ids_and_unregistered_equities() {
        let choices = choices();
        assert_eq!(
            resolve_choice(&choices, "BTC-USD.X").unwrap().asset_class,
            AssetClass::Crypto
        );
        let f = resolve_choice(&choices, " F.US ").unwrap();
        assert_eq!(
            (f.id.as_str(), f.asset_class),
            ("F.US", AssetClass::UsEquity)
        );
        // Not well-formed, or a symbol a registry instrument owns.
        for bad in ["NOPE", "f.us", "BTCUSD.US", "DOGE-USD.X", ""] {
            assert!(resolve_choice(&choices, bad).is_none(), "{bad}");
        }
        assert!(is_unregistered_equity(&choices, "F.US"));
        assert!(!is_unregistered_equity(&choices, "AAPL.US"));
    }

    #[test]
    fn typed_symbols_become_instrument_ids() {
        let choices = choices();
        assert_eq!(typed_instrument_id(&choices, "f"), "F.US");
        assert_eq!(typed_instrument_id(&choices, " F "), "F.US");
        assert_eq!(typed_instrument_id(&choices, "F.US"), "F.US");
        assert_eq!(typed_instrument_id(&choices, "brk.b"), "BRK.B.US");
        // A registry stock types the same way and lands on its registry id.
        assert_eq!(typed_instrument_id(&choices, "aapl"), "AAPL.US");
        assert_eq!(typed_instrument_id(&choices, "btc-usd.x"), "BTC-USD.X");
        // Not a symbol: kept as typed, so validation names it.
        assert_eq!(typed_instrument_id(&choices, "btc/usd"), "BTC/USD");
    }

    /// The ticket's box: no suffix needed, and a crypto base that is also a
    /// stock ticker is never picked for the operator.
    #[test]
    fn a_bare_ticker_resolves_and_a_shared_one_is_a_choice() {
        let choices = choices();
        let resolved = |t: &str| match resolve_typed(&choices, t) {
            TypedInstrument::Resolved { choice, provenance } => {
                Some((choice.id, choice.asset_class, provenance))
            }
            _ => None,
        };
        use AssetClass::{Crypto, UsEquity};
        use Provenance::{Registry as Reg, Synthetic as Syn};
        for (typed, id, class, prov) in [
            ("aapl", "AAPL.US", UsEquity, Reg),
            (" AAPL ", "AAPL.US", UsEquity, Reg),
            ("aapl.us", "AAPL.US", UsEquity, Reg),
            ("spy", "SPY.US", UsEquity, Reg),
            ("f", "F.US", UsEquity, Syn),
            ("brk.b", "BRK.B.US", UsEquity, Syn),
            ("btc/usd", "BTC-USD.X", Crypto, Reg),
            ("BTC-USD", "BTC-USD.X", Crypto, Reg),
            ("btcusd", "BTC-USD.X", Crypto, Reg),
            ("btc-usd.x", "BTC-USD.X", Crypto, Reg),
            ("eth/usd", "ETH-USD.X", Crypto, Reg),
            // The suffix says which: the stock.
            ("btc.us", "BTC.US", UsEquity, Syn),
        ] {
            assert_eq!(
                resolved(typed),
                Some((id.to_string(), class, prov)),
                "{typed}"
            );
        }
        for shared in ["btc", "BTC", "eth"] {
            let TypedInstrument::Ambiguous(c) = resolve_typed(&choices, shared) else {
                panic!("{shared} must be a choice");
            };
            let base = shared.to_ascii_uppercase();
            assert_eq!(
                c.iter().map(|c| c.id.as_str()).collect::<Vec<_>>(),
                [format!("{base}-USD.X"), format!("{base}.US")],
                "crypto first, then the stock"
            );
        }
        // A symbol a crypto pair owns is never a stock; nonsense is unknown.
        for unknown in ["", "  ", "btcusd.us", "BTC/US", "DOGE-USD", "b@d"] {
            assert_eq!(
                resolve_typed(&choices, unknown),
                TypedInstrument::Unknown,
                "{unknown}"
            );
        }
    }

    /// The draft only ever holds a canonical id or text the strict lookup
    /// refuses, so everything downstream (validation, the quote, the
    /// request) is unchanged.
    #[test]
    fn the_draft_holds_a_canonical_id_exactly_when_the_text_resolves() {
        let choices = choices();
        for typed in [
            "aapl", "f", "brk.b", "btc/usd", "btcusd", "btc", "eth", "btc.us", "nope.x", "", "b@d",
        ] {
            let id = draft_instrument_id(&choices, typed);
            match resolve_typed(&choices, typed) {
                TypedInstrument::Resolved { choice, .. } => {
                    assert_eq!(id, choice.id, "{typed}");
                    assert!(resolve_choice(&choices, &id).is_some(), "{typed}");
                }
                _ => assert!(resolve_choice(&choices, &id).is_none(), "{typed} -> {id}"),
            }
        }
        // And the request carries the canonical id.
        let mut d = OrderDraft::blank(&draft_instrument_id(&choices, "btc/usd"));
        d.size = "0.001".into();
        d.order_type = "market".into();
        let r = crate::order::state::review(&d, &choices).expect("reviews");
        assert_eq!(r.request.instrument_id, "BTC-USD.X");
    }

    /// The ambiguity is computed from the registry, not listed: a new pair
    /// makes its base a choice on its own.
    #[test]
    fn a_new_crypto_pair_makes_its_base_ambiguous() {
        let mut choices = choices();
        choices.push(InstrumentChoice {
            id: "SOL-USD.X".into(),
            asset_class: AssetClass::Crypto,
        });
        let TypedInstrument::Ambiguous(c) = resolve_typed(&choices, "sol") else {
            panic!("sol must be a choice");
        };
        assert_eq!(c[0].id, "SOL-USD.X");
        assert_eq!(c[1].id, "SOL.US");
    }

    #[test]
    fn every_pair_on_a_base_is_offered_and_none_is_picked() {
        let pair = |id: &str| InstrumentChoice {
            id: id.into(),
            asset_class: AssetClass::Crypto,
        };
        // A second pair on a stock-shaped base: both pairs, then the stock.
        let mut eth = choices();
        eth.push(pair("ETH-BTC.X"));
        eth.sort_by(|a, b| a.id.cmp(&b.id));
        let TypedInstrument::Ambiguous(c) = resolve_typed(&eth, "eth") else {
            panic!("eth must be a choice");
        };
        let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["ETH-BTC.X", "ETH-USD.X", "ETH.US"]);
        // A pair spelled out still names exactly one instrument.
        for typed in ["eth-usd", "ETH/USD", "ethusd"] {
            assert!(
                matches!(resolve_typed(&eth, typed),
                    TypedInstrument::Resolved { ref choice, .. } if choice.id == "ETH-USD.X"),
                "{typed}"
            );
        }
        assert_eq!(draft_instrument_id(&eth, "eth"), "ETH");

        // A base that is no stock symbol: two pairs are still a choice, never
        // the first one in id order.
        let mut inch = choices();
        inch.push(pair("1INCH-USD.X"));
        inch.push(pair("1INCH-USDT.X"));
        let TypedInstrument::Ambiguous(c) = resolve_typed(&inch, "1inch") else {
            panic!("1inch must be a choice");
        };
        let ids: Vec<&str> = c.iter().map(|c| c.id.as_str()).collect();
        assert_eq!(ids, ["1INCH-USD.X", "1INCH-USDT.X"]);
        assert_eq!(draft_instrument_id(&inch, "1inch"), "1INCH");
        assert!(resolve_choice(&inch, "1INCH").is_none());
    }

    #[test]
    fn an_unregistered_equity_validates_and_builds_a_day_order() {
        let choices = choices();
        let mut d = OrderDraft::blank("F.US");
        d.size = "3".into();
        assert!(
            validate_draft(&d, &choices).is_empty(),
            "{:?}",
            validate_draft(&d, &choices)
        );
        let req = to_request(&d, &choices, "capy-x".into()).unwrap();
        assert_eq!(req.instrument_id, "F.US");
        assert_eq!(req.time_in_force, "day");
    }

    #[test]
    fn client_validation_catches_every_shape_error_the_server_would() {
        // The complement. Not a safety requirement -- a missed one only costs
        // a round trip -- but if this drifts, the ticket has stopped being
        // useful and the operator finds out from a 422 instead of from the
        // form.
        let choices = choices();
        for case in directional_cases() {
            if case.server_rejects {
                assert!(
                    !validate_draft(&case.draft, &choices).is_empty(),
                    "client accepted a draft the server rejects ({})",
                    case.name
                );
            }
        }
    }

    #[test]
    fn a_blank_draft_is_editable_not_sendable() {
        // OrderRequest deliberately has no Default; OrderDraft deliberately
        // has a blank. The blank must not validate -- it has no size.
        let d = OrderDraft::blank("AAPL.US");
        assert_eq!(d.instrument_id, "AAPL.US");
        assert_eq!(d.side, "buy");
        assert_eq!(d.order_type, "market");
        assert!(!d.bracket);
        assert!(!validate_draft(&d, &choices()).is_empty());
    }
}
