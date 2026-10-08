//! Turn a risk `Decision::Reject` into the `oms.rejections.v1` payload. The
//! `ViolationCode` enum maps to stable lowercase slugs so the wire contract is
//! language-neutral and downstream keys on the slug, not the free text.

use contracts::proto::orders::{RejectionEvent, Side, Violation as PbViolation};

use crate::risk::decision::{Violation, ViolationCode};
use crate::risk::request::OrderRequest;

pub fn code_str(code: ViolationCode) -> &'static str {
    match code {
        ViolationCode::ExtendedHoursUnsupported => "extended_hours_unsupported",
        ViolationCode::NotTradable => "not_tradable",
        ViolationCode::AuctionUnsupported => "auction_unsupported",
        ViolationCode::Malformed => "malformed",
        ViolationCode::UnknownInstrument => "unknown_instrument",
        ViolationCode::BadSize => "bad_size",
        ViolationCode::MissingPrice => "missing_price",
        ViolationCode::Marketable => "marketable",
        ViolationCode::StaleQuote => "stale_quote",
        ViolationCode::ExceedsNotional => "exceeds_notional",
        ViolationCode::ExceedsQty => "exceeds_qty",
        ViolationCode::UnpricedSize => "unpriced_size",
        ViolationCode::BadBracketLeg => "bad_bracket_leg",
        ViolationCode::NotShortable => "not_shortable",
        ViolationCode::FractionalOrderClass => "fractional_order_class",
        ViolationCode::CryptoOrderClass => "crypto_order_class",
    }
}

fn side_of(req: &OrderRequest) -> i32 {
    match req.side.as_str() {
        "buy" => Side::Buy as i32,
        "sell" => Side::Sell as i32,
        _ => Side::Unspecified as i32,
    }
}

pub fn build_rejection_event(
    client_order_id: &str,
    req: &OrderRequest,
    violations: &[Violation],
    ts_ns: i64,
) -> RejectionEvent {
    RejectionEvent {
        client_order_id: client_order_id.to_string(),
        instrument_id: req.instrument_id.clone(),
        side: side_of(req),
        order_type: req.order_type.clone(),
        qty: req.qty.clone().unwrap_or_default(),
        notional: req.notional.clone().unwrap_or_default(),
        limit_px: req.limit_price.clone().unwrap_or_default(),
        violations: violations
            .iter()
            .map(|v| PbViolation {
                code: code_str(v.code).to_string(),
                message: v.message.clone(),
            })
            .collect(),
        ts_ns,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::risk::decision::{Violation, ViolationCode};
    use crate::risk::request::OrderRequest;

    #[test]
    fn codes_map_to_stable_lowercase_slugs() {
        assert_eq!(
            code_str(ViolationCode::UnknownInstrument),
            "unknown_instrument"
        );
        assert_eq!(code_str(ViolationCode::ExceedsNotional), "exceeds_notional");
        assert_eq!(code_str(ViolationCode::UnpricedSize), "unpriced_size");
        assert_eq!(code_str(ViolationCode::BadBracketLeg), "bad_bracket_leg");
        assert_eq!(
            code_str(ViolationCode::FractionalOrderClass),
            "fractional_order_class"
        );
        assert_eq!(
            code_str(ViolationCode::CryptoOrderClass),
            "crypto_order_class"
        );
    }

    #[test]
    fn builds_event_with_side_and_violations() {
        let req = OrderRequest {
            instrument_id: "AAPL.US".into(),
            side: "sell".into(),
            order_type: "market".into(),
            qty: Some("10".into()),
            ..Default::default()
        };
        let vs = vec![Violation {
            code: ViolationCode::ExceedsQty,
            message: "too big".into(),
        }];
        let ev = build_rejection_event("capy-1", &req, &vs, 99);
        assert_eq!(ev.client_order_id, "capy-1");
        assert_eq!(ev.instrument_id, "AAPL.US");
        assert_eq!(ev.side, contracts::proto::orders::Side::Sell as i32);
        assert_eq!(ev.qty, "10");
        assert_eq!(ev.ts_ns, 99);
        assert_eq!(ev.violations.len(), 1);
        assert_eq!(ev.violations[0].code, "exceeds_qty");
        assert_eq!(ev.violations[0].message, "too big");
    }
}
