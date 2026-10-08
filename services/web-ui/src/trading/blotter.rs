//! Pure orders-blotter merge: the HTTP seed (`GET /orders`) overlaid with
//! live websocket `order.update` frames. No rsx, no signals, no I/O.
//!
//! **Keyed on `order_id`** — which *is* the `client_order_id`
//! (`core-api/src/oms/state.rs::order_id_of`), so the two sources key on the
//! same value. The row with the greater `ts_ns` wins, ties preferring live.
//! A live frame is *usually* newer than the page's seed, but not always: a
//! websocket drop can leave the live map holding a stale `accepted` while a
//! seed refresh already shows `filled`, and a reconnect snapshot (which
//! REPLACEs the live map) can omit an order entirely, silently reverting it
//! to the page-load seed if live were trusted unconditionally. Comparing
//! `ts_ns` is what keeps either direction from regressing the status an
//! operator sees.
//!
//! The two sources spell enums differently: `GET /orders` uses the proto
//! `as_str_name()` constants (`"BUY"`, `"FILLED"`) and the websocket uses the
//! gateway's lowercase spelling (`"buy"`, `"filled"`). Both are collapsed
//! through `contracts::ws::{canonical_side, canonical_status}`. An
//! unrecognized value passes through verbatim rather than being blanked — an
//! empty status cell tells the operator nothing.
//!
//! Money renders verbatim: every quantity and price here is the decimal
//! string from the wire, never parsed to a float (CLAUDE.md principle #4).

use std::collections::BTreeMap;

use contracts::ws::{canonical_side, canonical_status, OrderUpdate};

use crate::api::OrderView;

/// One blotter row. Derives `PartialEq` so a `use_memo` over a
/// `Vec<BlotterRow>` can suppress a re-render when a quote tick leaves the
/// orders unchanged.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlotterRow {
    /// Our id — the `client_order_id`. The row key; never an index.
    pub order_id: String,
    /// Alpaca's id. Empty for a live-only row: the websocket frame does not
    /// carry it.
    pub broker_order_id: String,
    pub instrument_id: String,
    /// Canonical lowercase side.
    pub side: String,
    /// Canonical lowercase status.
    pub status: String,
    /// Canonical lowercase origin (`manual`/`bot`). Seed-only; empty on a
    /// live-only row.
    pub origin: String,
    pub qty: String,
    pub filled_qty: String,
    /// Empty when unknown, not `"0"` — an unfilled order has no average
    /// price, which is not the same as an average price of zero.
    pub avg_fill_px: String,
    /// Seed-only.
    pub limit_px: Option<String>,
    /// Seed-only; populated on a rejection or cancellation.
    pub reason: String,
    pub ts_ns: i64,
    /// True when a live websocket frame supplied this row's mutable fields.
    pub live: bool,
    /// Attribution (gap #13), seed-only like `origin`: the websocket frame
    /// does not carry it.
    pub strategy_id: Option<String>,
    pub strategy_version: Option<i32>,
    pub idea_id: Option<String>,
}

/// Whether a canonical status is final: nothing more will happen to the
/// order, so it cannot be cancelled and belongs off the Working tab.
pub fn is_terminal(status: &str) -> bool {
    matches!(
        status,
        "filled" | "canceled" | "cancelled" | "rejected" | "expired"
    )
}

fn row_from_seed(v: &OrderView) -> BlotterRow {
    BlotterRow {
        order_id: v.order_id.clone(),
        broker_order_id: v.broker_order_id.clone(),
        instrument_id: v.instrument_id.clone(),
        side: canonical_side(&v.side),
        status: canonical_status(&v.status),
        origin: v.origin.trim().to_ascii_lowercase(),
        qty: v.qty.clone(),
        filled_qty: v.filled_qty.clone(),
        avg_fill_px: v.avg_fill_px.clone().unwrap_or_default(),
        limit_px: v.limit_px.clone(),
        reason: v.reason.clone(),
        ts_ns: v.ts_ns,
        live: false,
        strategy_id: v.strategy_id.clone(),
        strategy_version: v.strategy_version,
        idea_id: v.idea_id.clone(),
    }
}

fn row_from_live(u: &OrderUpdate) -> BlotterRow {
    BlotterRow {
        order_id: u.order_id.clone(),
        broker_order_id: String::new(),
        instrument_id: u.instrument_id.clone(),
        side: canonical_side(&u.side),
        status: canonical_status(&u.status),
        origin: String::new(),
        qty: u.qty.clone(),
        filled_qty: u.filled_qty.clone(),
        avg_fill_px: u.avg_fill_px.clone(),
        limit_px: None,
        reason: String::new(),
        ts_ns: u.ts_ns,
        live: true,
        strategy_id: None,
        strategy_version: None,
        idea_id: None,
    }
}

/// Overlay `live` onto `seed`, keyed on `order_id`; per order, the row with
/// the greater `ts_ns` wins, ties preferring live.
///
/// The result is the union of both sources — an order placed after the page
/// loaded exists only in `live`, and an order that has fallen out of the
/// gateway's LVC exists only in `seed`. Rows are newest-first by `ts_ns` with
/// ties broken by `order_id` ascending, so the order is total and a re-render
/// never reshuffles rows under the operator's cursor.
///
/// A live row is not trusted unconditionally: if the seed is strictly newer
/// (`ts_ns` greater), the seed row is kept as-is — a websocket drop must not
/// make a `filled` order revert to a stale `accepted` from before the drop.
/// When live wins, fields the websocket frame does not carry
/// (`broker_order_id`, `origin`, `limit_px`, `reason`, attribution) are taken
/// from the seed row when one exists, so a live overlay never blanks a column.
pub fn merge_orders(seed: &[OrderView], live: &BTreeMap<String, OrderUpdate>) -> Vec<BlotterRow> {
    let mut by_id: BTreeMap<String, BlotterRow> = BTreeMap::new();

    for v in seed {
        // A later duplicate replaces an earlier one; one order is one row.
        by_id.insert(v.order_id.clone(), row_from_seed(v));
    }

    for (order_id, u) in live {
        let mut row = row_from_live(u);
        if let Some(prior) = by_id.get(order_id) {
            if prior.ts_ns > row.ts_ns {
                // The seed is strictly newer than this live frame — keep the
                // seed row untouched rather than regressing it.
                continue;
            }
            row.broker_order_id = prior.broker_order_id.clone();
            row.origin = prior.origin.clone();
            row.limit_px = prior.limit_px.clone();
            row.reason = prior.reason.clone();
            row.strategy_id = prior.strategy_id.clone();
            row.strategy_version = prior.strategy_version;
            row.idea_id = prior.idea_id.clone();
        }
        by_id.insert(order_id.clone(), row);
    }

    let mut rows: Vec<BlotterRow> = by_id.into_values().collect();
    rows.sort_by(|a, b| {
        b.ts_ns
            .cmp(&a.ts_ns)
            .then_with(|| a.order_id.cmp(&b.order_id))
    });
    rows
}

/// Orders the websocket knows that the HTTP seed does not, inside the seed's
/// window, not yet re-asked for (gap #13). A live-only row has no origin or
/// attribution until `GET /orders` is read again; this is what asks.
///
/// "Inside the window" matters: the gateway's snapshot can hold orders older
/// than the seed's row cap, and those would otherwise trigger a re-seed on
/// every mount and reconnect that could never satisfy them. An empty seed
/// has no window, so every live-only id counts. `asked` makes each id
/// trigger at most once.
pub fn reseed_candidates(
    seed: &[OrderView],
    live: &BTreeMap<String, OrderUpdate>,
    asked: &std::collections::BTreeSet<String>,
) -> Vec<String> {
    let oldest = seed.iter().map(|v| v.ts_ns).min();
    let seeded: std::collections::HashSet<&str> =
        seed.iter().map(|v| v.order_id.as_str()).collect();
    live.values()
        .filter(|u| !seeded.contains(u.order_id.as_str()))
        .filter(|u| oldest.is_none_or(|t| u.ts_ns >= t))
        .filter(|u| !asked.contains(&u.order_id))
        .map(|u| u.order_id.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn seed(order_id: &str, side: &str, status: &str, ts_ns: i64) -> OrderView {
        OrderView {
            order_id: order_id.into(),
            broker_order_id: "b-1".into(),
            instrument_id: "AAPL.US".into(),
            side: side.into(),
            status: status.into(),
            origin: "MANUAL".into(),
            qty: "10".into(),
            filled_qty: "0".into(),
            avg_fill_px: None,
            limit_px: None,
            reason: String::new(),
            ts_ns,
            strategy_id: Some("mom-1".into()),
            strategy_version: Some(3),
            idea_id: None,
        }
    }

    #[test]
    fn a_live_overlay_keeps_the_seeds_attribution() {
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 1)],
            &live_map(vec![live("o1", "buy", "filled", 2)]),
        );
        assert!(rows[0].live);
        assert_eq!(rows[0].strategy_id.as_deref(), Some("mom-1"));
        assert_eq!(rows[0].strategy_version, Some(3));
    }

    #[test]
    fn a_live_only_row_has_no_attribution() {
        let rows = merge_orders(&[], &live_map(vec![live("o9", "buy", "new", 2)]));
        assert_eq!(
            (rows[0].strategy_id.clone(), rows[0].idea_id.clone()),
            (None, None)
        );
    }

    #[test]
    fn reseed_asks_once_for_new_orders_inside_the_window_only() {
        let seed_rows = [
            seed("o1", "BUY", "ACCEPTED", 100),
            seed("o2", "BUY", "ACCEPTED", 200),
        ];
        let live_rows = live_map(vec![
            live("o1", "buy", "filled", 300), // in the seed: never
            live("old", "buy", "filled", 50), // older than the window: never
            live("new", "buy", "new", 250),   // placed while open: ask
        ]);
        let mut asked = std::collections::BTreeSet::new();
        assert_eq!(reseed_candidates(&seed_rows, &live_rows, &asked), ["new"]);
        asked.insert("new".to_string());
        assert!(reseed_candidates(&seed_rows, &live_rows, &asked).is_empty());
        // No seed rows: no window, so a live-only id counts.
        assert_eq!(
            reseed_candidates(
                &[],
                &live_map(vec![live("x", "buy", "new", 1)]),
                &Default::default()
            ),
            ["x"]
        );
    }

    fn live(order_id: &str, side: &str, status: &str, ts_ns: i64) -> OrderUpdate {
        OrderUpdate {
            order_id: order_id.into(),
            instrument_id: "AAPL.US".into(),
            side: side.into(),
            status: status.into(),
            qty: "10".into(),
            filled_qty: "10".into(),
            avg_fill_px: "100.26".into(),
            ts_ns,
        }
    }

    fn live_map(updates: Vec<OrderUpdate>) -> BTreeMap<String, OrderUpdate> {
        updates
            .into_iter()
            .map(|u| (u.order_id.clone(), u))
            .collect()
    }

    #[test]
    fn the_two_vocabularies_collapse_to_one() {
        // GET /orders says "BUY"/"FILLED"; the websocket says "buy"/"filled".
        // A blotter that showed both spellings would look like two systems.
        let rows = merge_orders(&[seed("o1", "BUY", "FILLED", 1)], &BTreeMap::new());
        assert_eq!(rows[0].side, "buy");
        assert_eq!(rows[0].status, "filled");

        let rows = merge_orders(&[], &live_map(vec![live("o2", "buy", "filled", 1)]));
        assert_eq!(rows[0].side, "buy");
        assert_eq!(rows[0].status, "filled");
    }

    #[test]
    fn the_proto_zero_value_reads_as_unspecified() {
        let rows = merge_orders(
            &[seed("o1", "SIDE_UNSPECIFIED", "STATUS_UNSPECIFIED", 1)],
            &BTreeMap::new(),
        );
        assert_eq!(rows[0].side, "unspecified");
        assert_eq!(rows[0].status, "unspecified");
    }

    #[test]
    fn an_unrecognized_status_is_shown_verbatim_never_blanked() {
        // Finding I7's UI half: an operator seeing an empty status cell
        // learns nothing. "99" at least says "something unexpected".
        let rows = merge_orders(&[seed("o1", "99", "99", 1)], &BTreeMap::new());
        assert_eq!(rows[0].side, "99");
        assert_eq!(rows[0].status, "99");
    }

    #[test]
    fn live_wins_over_the_seed_for_the_same_order() {
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 1)],
            &live_map(vec![live("o1", "buy", "filled", 9)]),
        );
        assert_eq!(rows.len(), 1, "one order must produce one row");
        assert_eq!(rows[0].status, "filled");
        assert_eq!(rows[0].filled_qty, "10");
        assert_eq!(rows[0].avg_fill_px, "100.26");
        assert!(rows[0].live);
    }

    #[test]
    fn a_fresher_seed_wins_over_a_staler_live_row() {
        // I1 resurfacing one layer up: the websocket drops while an order
        // goes accepted -> filled. The live map still holds the stale
        // "accepted" frame. A seed refresh returns "filled" at a higher
        // ts_ns. The blotter must show "filled", not regress to "accepted"
        // and blank avg_fill_px back to "".
        let mut fresh_seed = seed("o1", "BUY", "FILLED", 9);
        fresh_seed.avg_fill_px = Some("100.26".into());
        let rows = merge_orders(
            &[fresh_seed],
            &live_map(vec![live("o1", "buy", "accepted", 1)]),
        );
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].status, "filled");
        assert_eq!(
            rows[0].avg_fill_px, "100.26",
            "the fresher seed's avg_fill_px must survive, not blank to \"\""
        );
        assert!(
            !rows[0].live,
            "the row's mutable fields came from the seed, not a live frame"
        );
    }

    #[test]
    fn a_fresher_live_row_still_wins_over_a_staler_seed() {
        // The normal case — must not regress when the seed loop above is
        // introduced.
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 1)],
            &live_map(vec![live("o1", "buy", "filled", 9)]),
        );
        assert_eq!(rows[0].status, "filled");
        assert_eq!(rows[0].avg_fill_px, "100.26");
        assert!(rows[0].live);
    }

    #[test]
    fn equal_ts_ns_prefers_live() {
        let rows = merge_orders(
            &[seed("o1", "BUY", "ACCEPTED", 5)],
            &live_map(vec![live("o1", "buy", "filled", 5)]),
        );
        assert_eq!(rows[0].status, "filled");
        assert!(rows[0].live);
    }

    #[test]
    fn a_seed_only_row_keeps_the_fields_the_websocket_does_not_carry() {
        // broker_order_id, origin, limit_px, and reason exist only on the
        // HTTP row — a live overlay must not blank them.
        let mut s = seed("o1", "BUY", "REJECTED", 1);
        s.reason = "exceeds_notional".into();
        s.limit_px = Some("99.50".into());
        let rows = merge_orders(&[s], &BTreeMap::new());
        assert_eq!(rows[0].broker_order_id, "b-1");
        assert_eq!(rows[0].origin, "manual");
        assert_eq!(rows[0].limit_px.as_deref(), Some("99.50"));
        assert_eq!(rows[0].reason, "exceeds_notional");
        assert!(!rows[0].live);
    }

    #[test]
    fn a_live_overlay_preserves_the_seed_only_fields() {
        let mut s = seed("o1", "BUY", "ACCEPTED", 1);
        s.limit_px = Some("99.50".into());
        let rows = merge_orders(&[s], &live_map(vec![live("o1", "buy", "filled", 9)]));
        assert_eq!(rows[0].status, "filled", "live wins on the shared fields");
        assert_eq!(rows[0].limit_px.as_deref(), Some("99.50"));
        assert_eq!(rows[0].broker_order_id, "b-1");
    }

    #[test]
    fn a_live_only_order_still_appears() {
        // An order placed after the page loaded has no seed row.
        let rows = merge_orders(&[], &live_map(vec![live("o-new", "buy", "new", 5)]));
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].order_id, "o-new");
        assert_eq!(rows[0].broker_order_id, "");
    }

    #[test]
    fn rows_are_newest_first_and_deterministic() {
        let rows = merge_orders(
            &[
                seed("o-old", "BUY", "FILLED", 1),
                seed("o-new", "BUY", "FILLED", 9),
                seed("a-tie", "BUY", "FILLED", 9),
            ],
            &BTreeMap::new(),
        );
        let ids: Vec<&str> = rows.iter().map(|r| r.order_id.as_str()).collect();
        // ts_ns descending; ties broken by order_id ascending so a re-render
        // never reshuffles rows under the operator's cursor.
        assert_eq!(ids, vec!["a-tie", "o-new", "o-old"]);
    }

    #[test]
    fn merging_is_idempotent() {
        let s = vec![seed("o1", "BUY", "ACCEPTED", 1)];
        let l = live_map(vec![live("o1", "buy", "filled", 9)]);
        assert_eq!(merge_orders(&s, &l), merge_orders(&s, &l));
    }

    #[test]
    fn a_duplicated_seed_row_still_produces_one_row() {
        // Defensive: core-api keys on order_id, but a blotter that could ever
        // render the same order twice is a blotter an operator cannot count.
        let rows = merge_orders(
            &[
                seed("o1", "BUY", "ACCEPTED", 1),
                seed("o1", "BUY", "FILLED", 2),
            ],
            &BTreeMap::new(),
        );
        assert_eq!(rows.len(), 1);
    }
}
