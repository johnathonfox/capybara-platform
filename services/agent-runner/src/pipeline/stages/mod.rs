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
