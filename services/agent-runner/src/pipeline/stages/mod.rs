pub mod analyst;
pub mod architect;
pub mod debate;
pub mod risk_critic;

/// `AnySpec` itself has no `Serialize` derive (only its inner
/// `StrategySpec`/`StrategySpecV2` do) — match-serialize the inner value.
pub(crate) fn spec_to_json(spec: &contracts::spec::AnySpec) -> Result<String, serde_json::Error> {
    match spec {
        contracts::spec::AnySpec::V1(s) => serde_json::to_string(s),
        contracts::spec::AnySpec::V2(s) => serde_json::to_string(s),
    }
}

#[cfg(test)]
mod tests {
    use super::spec_to_json;
    use contracts::spec::{parse_any, AnySpec};

    /// Verbatim copy of `contracts/schemas/examples/v0.2/dca-btc-v1.json` — chosen
    /// over the signal-based v0.2 example for maximum shape difference from the
    /// V1 specs exercised elsewhere in this pipeline (DCA has no entry/exit rules,
    /// just cadence + buy_amount).
    const DCA_V2_EXAMPLE: &str = r#"{
  "spec_version": "0.2",
  "id": "dca-btc-v1",
  "name": "BTC every-7-bars DCA",
  "kind": "dca",
  "universe": { "asset_class": "crypto", "symbols": ["BTC-USD.X"] },
  "buy_amount": "100.00",
  "cadence": { "every_n_bars": 7 },
  "max_buys": 52,
  "max_invested": "5200.00",
  "take_profit_pct": 50,
  "risk": {
    "max_positions": 1,
    "max_gross_exposure": 1,
    "daily_loss_kill_pct": 5,
    "max_drawdown_kill_pct": 25
  },
  "schedule": { "evaluate": "on_bar_close", "timeframe": "1d" }
}"#;

    #[test]
    fn spec_to_json_serializes_the_v2_inner_struct() {
        let spec = parse_any(DCA_V2_EXAMPLE).expect("dca v0.2 example is valid");
        assert!(
            matches!(spec, AnySpec::V2(_)),
            "expected the DCA example to parse as AnySpec::V2, got {spec:?}"
        );

        let json = spec_to_json(&spec).expect("V2 inner struct serializes");

        assert!(
            json.contains("\"spec_version\":\"0.2\""),
            "expected serialized V2 json to carry spec_version 0.2, got: {json}"
        );
        assert!(
            json.contains("\"id\":\"dca-btc-v1\""),
            "expected serialized V2 json to carry the spec id, got: {json}"
        );
        assert!(
            json.contains("\"kind\":\"dca\""),
            "expected serialized V2 json to carry the DCA kind tag, got: {json}"
        );
        assert!(
            json.contains("\"buy_amount\":\"100.00\""),
            "expected serialized V2 json to carry the DCA buy_amount field, got: {json}"
        );
    }
}
