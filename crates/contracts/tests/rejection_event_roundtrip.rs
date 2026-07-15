use contracts::proto::orders::{RejectionEvent, Violation};
use prost::Message;

#[test]
fn rejection_event_round_trips() {
    let ev = RejectionEvent {
        client_order_id: "capy-abc".into(),
        instrument_id: "AAPL.US".into(),
        side: 1,
        order_type: "market".into(),
        qty: "10".into(),
        notional: String::new(),
        limit_px: String::new(),
        violations: vec![Violation {
            code: "exceeds_notional".into(),
            message: "estimated notional 2000000 exceeds max 1000000".into(),
        }],
        ts_ns: 42,
    };
    let bytes = ev.encode_to_vec();
    let back = RejectionEvent::decode(bytes.as_slice()).expect("decodes");
    assert_eq!(ev, back);
}
