//! The layered gate (design doc "The Gate"): real spend is structurally
//! impossible unless the operator explicitly arms BOTH `LLM_PROVIDER=<real>`
//! and `LLM_LIVE_ENABLED=true` and supplies the matching key. `resolve` is a
//! pure function of already-read env values (mirrors
//! `bot_runtime::config::resolve`) — no `std::env` calls here, so it is
//! fully unit-testable without racy global env mutation. `provider_from_env`
//! (Task 4, once the real providers exist) is the only function that
//! touches the real environment.

use crate::error::LlmError;

/// Deviation from the brief's snippet: `Debug` is NOT derived here. The
/// `Anthropic`/`DeepSeek` variants hold `api_key: String`, and a derived
/// `Debug` would print the real key in any `{:?}` — including `assert_eq!`
/// failure output and stray `log::debug!` calls. `Debug` is implemented
/// manually below with the key redacted, so `PartialEq`-based assertions
/// still work but never leak the secret.
#[derive(Clone, PartialEq, Eq)]
pub enum ResolvedProvider {
    Mock,
    Anthropic { api_key: String },
    DeepSeek { api_key: String },
}

impl std::fmt::Debug for ResolvedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolvedProvider::Mock => write!(f, "Mock"),
            ResolvedProvider::Anthropic { .. } => {
                write!(f, "Anthropic {{ api_key: \"<redacted>\" }}")
            }
            ResolvedProvider::DeepSeek { .. } => {
                write!(f, "DeepSeek {{ api_key: \"<redacted>\" }}")
            }
        }
    }
}

impl ResolvedProvider {
    /// Safe-to-log mode label — never the key (design doc: agent-runner
    /// "logs the provider MODE ... never the key").
    pub fn mode_label(&self) -> &'static str {
        match self {
            ResolvedProvider::Mock => "mock",
            ResolvedProvider::Anthropic { .. } => "anthropic (live)",
            ResolvedProvider::DeepSeek { .. } => "deepseek (live)",
        }
    }
}

/// Pure resolution given each var's already-read value. `provider` unset or
/// `"mock"` is always safe. A real provider without `live_enabled` or
/// without its key is a boot error (`Misconfig`) — never silently live,
/// never silently downgraded to mock.
pub fn resolve(
    provider: Option<String>,
    live_enabled: bool,
    anthropic_key: Option<String>,
    deepseek_key: Option<String>,
) -> Result<ResolvedProvider, LlmError> {
    let provider = provider
        .filter(|p| !p.is_empty())
        .unwrap_or_else(|| "mock".to_string());

    match provider.as_str() {
        "mock" => Ok(ResolvedProvider::Mock),
        "anthropic" => {
            if !live_enabled {
                return Err(LlmError::Misconfig(
                    "LLM_PROVIDER=anthropic requires LLM_LIVE_ENABLED=true".to_string(),
                ));
            }
            let key = anthropic_key.filter(|k| !k.is_empty()).ok_or_else(|| {
                LlmError::Misconfig("LLM_PROVIDER=anthropic requires ANTHROPIC_API_KEY".to_string())
            })?;
            Ok(ResolvedProvider::Anthropic { api_key: key })
        }
        "deepseek" => {
            if !live_enabled {
                return Err(LlmError::Misconfig(
                    "LLM_PROVIDER=deepseek requires LLM_LIVE_ENABLED=true".to_string(),
                ));
            }
            let key = deepseek_key.filter(|k| !k.is_empty()).ok_or_else(|| {
                LlmError::Misconfig("LLM_PROVIDER=deepseek requires DEEPSEEK_API_KEY".to_string())
            })?;
            Ok(ResolvedProvider::DeepSeek { api_key: key })
        }
        other => Err(LlmError::Misconfig(format!(
            "unknown LLM_PROVIDER: {other}"
        ))),
    }
}

use crate::anthropic::AnthropicProvider;
use crate::deepseek::DeepSeekProvider;
use crate::mock::MockProvider;
use crate::provider::Provider;
use crate::types::CompletionRequest;
use crate::types::CompletionResponse;

/// The three concrete providers unified without `dyn` (see `provider.rs`'s
/// doc comment: `#[allow(async_fn_in_trait)]` traits are not
/// `dyn`-compatible on this toolchain).
pub enum AnyProvider {
    Mock(MockProvider),
    Anthropic(AnthropicProvider),
    DeepSeek(DeepSeekProvider),
}

impl AnyProvider {
    pub fn mode_label(&self) -> &'static str {
        match self {
            AnyProvider::Mock(_) => "mock",
            AnyProvider::Anthropic(_) => "anthropic (live)",
            AnyProvider::DeepSeek(_) => "deepseek (live)",
        }
    }
}

impl Provider for AnyProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        match self {
            AnyProvider::Mock(p) => p.complete(req).await,
            AnyProvider::Anthropic(p) => p.complete(req).await,
            AnyProvider::DeepSeek(p) => p.complete(req).await,
        }
    }
}

/// Pure construction given an already-resolved decision — no env access, so
/// this is unit-tested directly without touching `std::env`.
fn build(resolved: ResolvedProvider) -> AnyProvider {
    match resolved {
        ResolvedProvider::Mock => AnyProvider::Mock(MockProvider::default()),
        ResolvedProvider::Anthropic { api_key } => {
            AnyProvider::Anthropic(AnthropicProvider::new(api_key))
        }
        ResolvedProvider::DeepSeek { api_key } => {
            AnyProvider::DeepSeek(DeepSeekProvider::new(api_key))
        }
    }
}

/// Injectable-read seam between the real environment and `resolve`. Performs
/// the four env reads BY NAME through `read` (plus the pre-parsed
/// `live_enabled`) and hands them to `resolve` in the correct slots. This is
/// what makes the env-var -> `resolve`-parameter WIRING hermetically
/// testable: a test can inject a fake `read` with distinct per-key values and
/// assert the right key reaches the right provider slot, without racy
/// `std::env` mutation. `provider_from_env` below is the only real-env
/// caller of this seam.
fn resolve_from_reads(
    read: impl Fn(&str) -> Option<String>,
    live_enabled: bool,
) -> Result<ResolvedProvider, LlmError> {
    resolve(
        read("LLM_PROVIDER"),
        live_enabled,
        read("ANTHROPIC_API_KEY"),
        read("DEEPSEEK_API_KEY"),
    )
}

/// The ONLY function in this crate that reads the real environment for
/// provider selection (mirrors `bot_runtime::config::from_env` calling a
/// pure `resolve`). Mock-by-default; a real provider requires
/// `LLM_LIVE_ENABLED=true` and its key, else fails fast. A thin wrapper over
/// `resolve_from_reads` — the wiring itself (which env var feeds which
/// `resolve` parameter) is covered by the hermetic tests on that seam below.
pub fn provider_from_env() -> Result<AnyProvider, LlmError> {
    let resolved = resolve_from_reads(
        |k| std::env::var(k).ok(),
        common::config::env_parse("LLM_LIVE_ENABLED", false),
    )?;
    Ok(build(resolved))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_unset_provider_resolves_to_mock() {
        let resolved = resolve(None, false, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
        assert_eq!(resolved.mode_label(), "mock");
    }

    #[test]
    fn explicit_mock_resolves_to_mock_even_with_live_enabled() {
        let resolved = resolve(Some("mock".to_string()), true, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn empty_string_provider_defaults_to_mock() {
        let resolved = resolve(Some(String::new()), false, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn anthropic_without_live_flag_fails_fast_even_with_a_key_present() {
        let err = resolve(
            Some("anthropic".to_string()),
            false,
            Some("sk-ant-real".to_string()),
            None,
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_without_key_fails_fast() {
        let err = resolve(Some("anthropic".to_string()), true, None, None).unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_with_key_resolves_to_anthropic() {
        let resolved = resolve(
            Some("anthropic".to_string()),
            true,
            Some("sk-ant-x".to_string()),
            None,
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedProvider::Anthropic {
                api_key: "sk-ant-x".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "anthropic (live)");
    }

    #[test]
    fn deepseek_without_live_flag_fails_fast() {
        let err = resolve(
            Some("deepseek".to_string()),
            false,
            None,
            Some("ds-key".to_string()),
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn deepseek_live_with_key_resolves_to_deepseek() {
        let resolved = resolve(
            Some("deepseek".to_string()),
            true,
            None,
            Some("ds-key".to_string()),
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedProvider::DeepSeek {
                api_key: "ds-key".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "deepseek (live)");
    }

    #[test]
    fn unknown_provider_value_fails_fast() {
        let err = resolve(Some("bedrock".to_string()), true, None, None).unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    /// SECURITY: the manual `Debug` impl must redact the key. This is the
    /// deviation from the brief's `#[derive(Debug, ...)]` snippet — a
    /// derived Debug on a variant holding `api_key: String` would print the
    /// real key in any `{:?}` (including `assert_eq!` failure messages).
    #[test]
    fn debug_of_a_real_provider_redacts_the_key() {
        let resolved = ResolvedProvider::Anthropic {
            api_key: "sk-secret".to_string(),
        };
        let debug_output = format!("{resolved:?}");
        assert!(debug_output.contains("<redacted>"));
        assert!(!debug_output.contains("sk-secret"));
    }

    #[test]
    fn build_resolves_mock_to_the_mock_variant() {
        let any = build(ResolvedProvider::Mock);
        assert_eq!(any.mode_label(), "mock");
        assert!(matches!(any, AnyProvider::Mock(_)));
    }

    #[test]
    fn build_resolves_anthropic_to_the_anthropic_variant_without_any_network_call() {
        let any = build(ResolvedProvider::Anthropic {
            api_key: "sk-ant-test".to_string(),
        });
        assert_eq!(any.mode_label(), "anthropic (live)");
        assert!(matches!(any, AnyProvider::Anthropic(_)));
    }

    #[test]
    fn build_resolves_deepseek_to_the_deepseek_variant_without_any_network_call() {
        let any = build(ResolvedProvider::DeepSeek {
            api_key: "ds-test".to_string(),
        });
        assert_eq!(any.mode_label(), "deepseek (live)");
        assert!(matches!(any, AnyProvider::DeepSeek(_)));
    }

    /// SECURITY gate, at the `build` seam (no env, no network): the default
    /// resolution (`ResolvedProvider::Mock`, exactly what `resolve` returns
    /// for an unset `LLM_PROVIDER`) must construct `AnyProvider::Mock` and
    /// never touch a real provider constructor. This is the `provider_from_env`
    /// contract's pure half — the env-reading wrapper itself is a thin,
    /// deliberately untested pass-through (see module doc).
    #[test]
    fn build_default_resolution_is_mock_confirming_the_provider_from_env_gate() {
        let default_resolved = resolve(None, false, None, None).unwrap();
        let any = build(default_resolved);
        assert_eq!(any.mode_label(), "mock");
        assert!(matches!(any, AnyProvider::Mock(_)));
    }

    /// Builds a fake `read` closure from a fixed map, for hermetic testing of
    /// `resolve_from_reads` without touching `std::env`.
    fn fake_reads(
        pairs: &'static [(&'static str, &'static str)],
    ) -> impl Fn(&str) -> Option<String> {
        move |key: &str| {
            pairs
                .iter()
                .find(|(k, _)| *k == key)
                .map(|(_, v)| v.to_string())
        }
    }

    /// SECURITY (Fix 1): proves the ANTHROPIC_API_KEY env var is wired to the
    /// Anthropic slot, not DeepSeek's. Uses DISTINCT key values so a swapped
    /// argument order in `resolve_from_reads` would send "d-key" here instead
    /// and fail this `assert_eq!`. This test is what makes the wiring
    /// hermetically test-visible (previously verified only by eyeball).
    #[test]
    fn resolve_from_reads_wires_anthropic_env_var_to_the_anthropic_key_slot() {
        let read = fake_reads(&[
            ("LLM_PROVIDER", "anthropic"),
            ("ANTHROPIC_API_KEY", "a-key"),
            ("DEEPSEEK_API_KEY", "d-key"),
        ]);

        let resolved = resolve_from_reads(read, true).unwrap();

        assert_eq!(
            resolved,
            ResolvedProvider::Anthropic {
                api_key: "a-key".to_string()
            }
        );
    }

    /// Mirror of the above for DeepSeek: proves DEEPSEEK_API_KEY reaches the
    /// DeepSeek slot, not Anthropic's. Together the two tests would FAIL if
    /// the `anthropic_key`/`deepseek_key` arguments were ever swapped in
    /// `resolve_from_reads`.
    #[test]
    fn resolve_from_reads_wires_deepseek_env_var_to_the_deepseek_key_slot() {
        let read = fake_reads(&[
            ("LLM_PROVIDER", "deepseek"),
            ("ANTHROPIC_API_KEY", "a-key"),
            ("DEEPSEEK_API_KEY", "d-key"),
        ]);

        let resolved = resolve_from_reads(read, true).unwrap();

        assert_eq!(
            resolved,
            ResolvedProvider::DeepSeek {
                api_key: "d-key".to_string()
            }
        );
    }
}
