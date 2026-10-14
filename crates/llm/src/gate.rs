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
/// `Anthropic`/`OpenAiCompat` variants hold `api_key: String`, and a derived
/// `Debug` would print the real key in any `{:?}` — including `assert_eq!`
/// failure output and stray `log::debug!` calls. `Debug` is implemented
/// manually below with the key redacted, so `PartialEq`-based assertions
/// still work but never leak the secret.
#[derive(Clone, PartialEq, Eq)]
pub enum ResolvedProvider {
    Mock,
    Anthropic {
        api_key: String,
    },
    /// Every OpenAI-compatible vendor (DeepSeek, Kimi) shares one variant —
    /// they differ only by default endpoint and model ids, which live on
    /// `Vendor`. Adding a fourth vendor adds a `Vendor` variant and a key
    /// parameter to `resolve`, never a new arm here.
    OpenAiCompat {
        vendor: Vendor,
        api_key: String,
    },
}

impl std::fmt::Debug for ResolvedProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ResolvedProvider::Mock => write!(f, "Mock"),
            ResolvedProvider::Anthropic { .. } => {
                write!(f, "Anthropic {{ api_key: \"<redacted>\" }}")
            }
            ResolvedProvider::OpenAiCompat { vendor, .. } => {
                write!(
                    f,
                    "OpenAiCompat {{ vendor: {vendor:?}, api_key: \"<redacted>\" }}"
                )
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
            ResolvedProvider::OpenAiCompat { vendor, .. } => match vendor {
                Vendor::DeepSeek => "deepseek (live)",
                Vendor::Kimi => "kimi (live)",
            },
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
    kimi_key: Option<String>,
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
        // One arm for every OpenAI-compatible vendor. The fail-fast rules are
        // per-vendor and identical: the live flag AND that vendor's own key,
        // or a boot error. A named-but-unkeyed vendor is NEVER silently
        // skipped or downgraded to mock.
        // "moonshot" is an accepted alias for "kimi": the company is Moonshot
        // AI, the models are named kimi-*, and an operator will reasonably
        // reach for either. Accepting both costs one match arm and removes a
        // whole class of "unknown LLM_PROVIDER" confusion.
        "deepseek" | "kimi" | "moonshot" => {
            let (vendor, key_opt) = match provider.as_str() {
                "deepseek" => (Vendor::DeepSeek, deepseek_key),
                _ => (Vendor::Kimi, kimi_key),
            };
            if !live_enabled {
                return Err(LlmError::Misconfig(format!(
                    "LLM_PROVIDER={provider} requires LLM_LIVE_ENABLED=true"
                )));
            }
            let key = key_opt.filter(|k| !k.is_empty()).ok_or_else(|| {
                LlmError::Misconfig(format!(
                    "LLM_PROVIDER={provider} requires {}_API_KEY",
                    vendor.env_prefix()
                ))
            })?;
            Ok(ResolvedProvider::OpenAiCompat {
                vendor,
                api_key: key,
            })
        }
        other => Err(LlmError::Misconfig(format!(
            "unknown LLM_PROVIDER: {other}"
        ))),
    }
}

use crate::anthropic::AnthropicProvider;
use crate::mock::MockProvider;
use crate::openai_compat::{OpenAiCompatProvider, Vendor};
use crate::provider::Provider;
use crate::types::CompletionRequest;
use crate::types::CompletionResponse;

/// The three concrete providers unified without `dyn` (see `provider.rs`'s
/// doc comment: `#[allow(async_fn_in_trait)]` traits are not
/// `dyn`-compatible on this toolchain).
pub enum AnyProvider {
    Mock(MockProvider),
    Anthropic(AnthropicProvider),
    OpenAiCompat(OpenAiCompatProvider),
}

impl AnyProvider {
    /// The provider's name alone: `mock`, `anthropic`, `deepseek`, `kimi`.
    /// What a status report shows; [`Self::mode_label`] is the log wording.
    pub fn provider_id(&self) -> &'static str {
        match self {
            AnyProvider::Mock(_) => "mock",
            AnyProvider::Anthropic(_) => "anthropic",
            AnyProvider::OpenAiCompat(p) => match p.vendor() {
                Vendor::DeepSeek => "deepseek",
                Vendor::Kimi => "kimi",
            },
        }
    }

    /// Whether a call spends money: every provider but the mock.
    pub fn is_live(&self) -> bool {
        !matches!(self, AnyProvider::Mock(_))
    }

    /// The model id a tier resolves to, as the provider will send it.
    pub fn model_for_tier(&self, tier: crate::types::Tier) -> String {
        match self {
            AnyProvider::Mock(_) => MockProvider::model_for(tier).0,
            AnyProvider::Anthropic(p) => p.model_for(tier).to_string(),
            AnyProvider::OpenAiCompat(p) => p.model_for(tier).to_string(),
        }
    }

    pub fn mode_label(&self) -> &'static str {
        match self {
            AnyProvider::Mock(_) => "mock",
            AnyProvider::Anthropic(_) => "anthropic (live)",
            AnyProvider::OpenAiCompat(p) => match p.vendor() {
                Vendor::DeepSeek => "deepseek (live)",
                Vendor::Kimi => "kimi (live)",
            },
        }
    }
}

impl Provider for AnyProvider {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        match self {
            AnyProvider::Mock(p) => p.complete(req).await,
            AnyProvider::Anthropic(p) => p.complete(req).await,
            AnyProvider::OpenAiCompat(p) => p.complete(req).await,
        }
    }
}

/// Construction given an already-resolved decision. The provider's own
/// settings (base URL, model ids) come through `read`, the same reader that
/// resolved it, so a scoped consumer's model ids are its own (BACKLOG
/// `SB-3`). No direct env access, so this is unit-tested with a fake reader.
fn build_with(resolved: ResolvedProvider, read: impl Fn(&str) -> Option<String>) -> AnyProvider {
    match resolved {
        ResolvedProvider::Mock => AnyProvider::Mock(MockProvider::default()),
        ResolvedProvider::Anthropic { api_key } => {
            AnyProvider::Anthropic(AnthropicProvider::from_reads(api_key, read))
        }
        ResolvedProvider::OpenAiCompat { vendor, api_key } => {
            AnyProvider::OpenAiCompat(OpenAiCompatProvider::from_reads(vendor, api_key, read))
        }
    }
}

/// Resolve and build from one reader: which provider, its key, and its own
/// settings all come from `read`.
fn provider_from_reads(
    read: impl Fn(&str) -> Option<String>,
    live_enabled: bool,
) -> Result<AnyProvider, LlmError> {
    let resolved = resolve_from_reads(&read, live_enabled)?;
    Ok(build_with(resolved, read))
}

/// Injectable-read seam between the real environment and `resolve`. Performs
/// the five env reads BY NAME through `read` (plus the pre-parsed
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
        read("MOONSHOT_API_KEY"),
    )
}

/// The ONLY function in this crate that reads the real environment for
/// provider selection (mirrors `bot_runtime::config::from_env` calling a
/// pure `resolve`). Mock-by-default; a real provider requires
/// `LLM_LIVE_ENABLED=true` and its key, else fails fast. A thin wrapper over
/// `resolve_from_reads` — the wiring itself (which env var feeds which
/// `resolve` parameter) is covered by the hermetic tests on that seam below.
pub fn provider_from_env() -> Result<AnyProvider, LlmError> {
    provider_from_reads(
        |k| std::env::var(k).ok(),
        common::config::env_parse("LLM_LIVE_ENABLED", false),
    )
}

/// `{scope}{key}` if it is set, else `key`. The lookup behind every
/// `*_scoped` constructor: a scoped consumer overrides only what it names and
/// inherits the rest (API keys, HTTP timeouts) from the shared settings.
pub fn scoped_read(scope: &str, key: &str) -> Option<String> {
    scoped_lookup(|k| std::env::var(k).ok(), scope, key)
}

/// The pure half of [`scoped_read`], over any reader (hermetic tests).
pub(crate) fn scoped_lookup(
    read: impl Fn(&str) -> Option<String>,
    scope: &str,
    key: &str,
) -> Option<String> {
    read(&format!("{scope}{key}")).or_else(|| read(key))
}

/// [`provider_from_env`] with `{scope}`-prefixed overrides, e.g.
/// `IDEA_LLM_PROVIDER` / `IDEA_LLM_LIVE_ENABLED` for the trade-idea worker.
/// The provider's own settings are scoped too: `IDEA_ANTHROPIC_MODEL_FRONTIER`
/// before `ANTHROPIC_MODEL_FRONTIER`, and likewise its cheap model, base URL
/// and API key (BACKLOG `SB-3`). The same gate applies: mock unless the
/// scoped-or-global provider names a real one AND live is enabled AND its key
/// is present. With no scoped keys set it resolves exactly as
/// `provider_from_env`.
pub fn provider_from_env_scoped(scope: &str) -> Result<AnyProvider, LlmError> {
    let live = scoped_read(scope, "LLM_LIVE_ENABLED")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(false);
    provider_from_reads(|k| scoped_read(scope, k), live)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// [`build_with`] over a reader that has nothing set: every provider
    /// setting at its default, whatever this process's environment holds.
    fn build(resolved: ResolvedProvider) -> AnyProvider {
        build_with(resolved, |_| None)
    }

    #[test]
    fn a_scoped_consumer_reads_its_own_model_ids() {
        use crate::types::Tier;
        let read = reader(&[
            ("LLM_PROVIDER", "anthropic"),
            ("ANTHROPIC_API_KEY", "k"),
            ("ANTHROPIC_MODEL_FRONTIER", "shared-frontier"),
            ("ANTHROPIC_MODEL_CHEAP", "shared-cheap"),
            ("BRIEF_ANTHROPIC_MODEL_FRONTIER", "brief-frontier"),
            ("IDEA_ANTHROPIC_MODEL_CHEAP", "idea-cheap"),
        ]);
        let brief = provider_from_reads(|k| scoped_lookup(&read, "BRIEF_", k), true).unwrap();
        let idea = provider_from_reads(|k| scoped_lookup(&read, "IDEA_", k), true).unwrap();
        let shared = provider_from_reads(&read, true).unwrap();
        assert_eq!(brief.model_for_tier(Tier::Frontier), "brief-frontier");
        assert_eq!(brief.model_for_tier(Tier::Cheap), "shared-cheap");
        assert_eq!(idea.model_for_tier(Tier::Frontier), "shared-frontier");
        assert_eq!(idea.model_for_tier(Tier::Cheap), "idea-cheap");
        assert_eq!(shared.model_for_tier(Tier::Frontier), "shared-frontier");
        assert_eq!(shared.model_for_tier(Tier::Cheap), "shared-cheap");
    }

    #[test]
    fn a_scoped_openai_compatible_consumer_reads_its_own_model_ids() {
        use crate::types::Tier;
        let read = reader(&[
            ("LLM_PROVIDER", "deepseek"),
            ("DEEPSEEK_API_KEY", "k"),
            ("DEEPSEEK_MODEL_FRONTIER", "shared-frontier"),
            ("IDEA_DEEPSEEK_MODEL_FRONTIER", "idea-frontier"),
        ]);
        let idea = provider_from_reads(|k| scoped_lookup(&read, "IDEA_", k), true).unwrap();
        let shared = provider_from_reads(&read, true).unwrap();
        assert_eq!(idea.model_for_tier(Tier::Frontier), "idea-frontier");
        assert_eq!(shared.model_for_tier(Tier::Frontier), "shared-frontier");
        // Unset everywhere: the vendor default, for both.
        assert_eq!(
            idea.model_for_tier(Tier::Cheap),
            shared.model_for_tier(Tier::Cheap)
        );
    }

    fn reader(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let map: std::collections::HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| map.get(k).cloned()
    }

    #[test]
    fn a_scoped_provider_overrides_the_shared_one_and_inherits_the_key() {
        let read = reader(&[
            ("LLM_PROVIDER", "mock"),
            ("IDEA_LLM_PROVIDER", "anthropic"),
            ("ANTHROPIC_API_KEY", "k"),
        ]);
        let scoped = resolve_from_reads(|k| scoped_lookup(&read, "IDEA_", k), true).unwrap();
        assert_eq!(scoped.mode_label(), "anthropic (live)");
        // The shared consumer, reading the same environment, stays on mock.
        assert_eq!(
            resolve_from_reads(&read, true).unwrap().mode_label(),
            "mock"
        );
    }

    #[test]
    fn with_no_scoped_keys_the_scoped_lookup_is_the_shared_one() {
        let read = reader(&[("LLM_PROVIDER", "mock")]);
        assert_eq!(
            scoped_lookup(&read, "IDEA_", "LLM_PROVIDER").as_deref(),
            Some("mock")
        );
        assert_eq!(scoped_lookup(&read, "IDEA_", "LLM_LIVE_ENABLED"), None);
    }

    #[test]
    fn default_unset_provider_resolves_to_mock() {
        let resolved = resolve(None, false, None, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
        assert_eq!(resolved.mode_label(), "mock");
    }

    #[test]
    fn explicit_mock_resolves_to_mock_even_with_live_enabled() {
        let resolved = resolve(Some("mock".to_string()), true, None, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn empty_string_provider_defaults_to_mock() {
        let resolved = resolve(Some(String::new()), false, None, None, None).unwrap();
        assert_eq!(resolved, ResolvedProvider::Mock);
    }

    #[test]
    fn anthropic_without_live_flag_fails_fast_even_with_a_key_present() {
        let err = resolve(
            Some("anthropic".to_string()),
            false,
            Some("sk-ant-real".to_string()),
            None,
            None,
        )
        .unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_without_key_fails_fast() {
        let err = resolve(Some("anthropic".to_string()), true, None, None, None).unwrap_err();
        assert!(matches!(err, LlmError::Misconfig(_)));
    }

    #[test]
    fn anthropic_live_with_key_resolves_to_anthropic() {
        let resolved = resolve(
            Some("anthropic".to_string()),
            true,
            Some("sk-ant-x".to_string()),
            None,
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
            None,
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
            None,
        )
        .unwrap();
        assert_eq!(
            resolved,
            ResolvedProvider::OpenAiCompat {
                vendor: Vendor::DeepSeek,
                api_key: "ds-key".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "deepseek (live)");
    }

    #[test]
    fn unknown_provider_value_fails_fast() {
        let err = resolve(Some("bedrock".to_string()), true, None, None, None).unwrap_err();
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
        let any = build(ResolvedProvider::OpenAiCompat {
            vendor: Vendor::DeepSeek,
            api_key: "ds-test".to_string(),
        });
        assert_eq!(any.mode_label(), "deepseek (live)");
        assert!(matches!(any, AnyProvider::OpenAiCompat(_)));

        let kimi = build(ResolvedProvider::OpenAiCompat {
            vendor: Vendor::Kimi,
            api_key: "kimi-test".to_string(),
        });
        assert_eq!(kimi.mode_label(), "kimi (live)");
        assert!(matches!(kimi, AnyProvider::OpenAiCompat(_)));
    }

    #[test]
    fn status_facts_name_the_provider_its_cost_and_its_models() {
        use crate::types::Tier;
        let mock = build(ResolvedProvider::Mock);
        assert_eq!((mock.provider_id(), mock.is_live()), ("mock", false));
        assert_eq!(mock.model_for_tier(Tier::Frontier), "mock-frontier");
        assert_eq!(mock.model_for_tier(Tier::Cheap), "mock-cheap");

        let anthropic = build(ResolvedProvider::Anthropic {
            api_key: "sk-ant-test".to_string(),
        });
        assert_eq!(
            (anthropic.provider_id(), anthropic.is_live()),
            ("anthropic", true)
        );
        assert!(!anthropic.model_for_tier(Tier::Cheap).is_empty());

        for (vendor, id) in [(Vendor::DeepSeek, "deepseek"), (Vendor::Kimi, "kimi")] {
            let p = build(ResolvedProvider::OpenAiCompat {
                vendor,
                api_key: "k".to_string(),
            });
            assert_eq!((p.provider_id(), p.is_live()), (id, true));
            assert!(!p.model_for_tier(Tier::Frontier).is_empty());
        }
    }

    /// SECURITY gate, at the `build` seam (no env, no network): the default
    /// resolution (`ResolvedProvider::Mock`, exactly what `resolve` returns
    /// for an unset `LLM_PROVIDER`) must construct `AnyProvider::Mock` and
    /// never touch a real provider constructor. This is the `provider_from_env`
    /// contract's pure half — the env-reading wrapper itself is a thin,
    /// deliberately untested pass-through (see module doc).
    #[test]
    fn build_default_resolution_is_mock_confirming_the_provider_from_env_gate() {
        let default_resolved = resolve(None, false, None, None, None).unwrap();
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
            ResolvedProvider::OpenAiCompat {
                vendor: Vendor::DeepSeek,
                api_key: "d-key".to_string()
            }
        );
    }

    /// Third mirror, for Kimi. The three wiring tests together are what makes
    /// a swapped key argument in `resolve_from_reads` impossible to land
    /// silently: each asserts a DISTINCT key value reaches its own vendor's
    /// slot, so any permutation of the three key parameters fails at least
    /// one of them.
    #[test]
    fn resolve_from_reads_wires_kimi_env_var_to_the_kimi_key_slot() {
        let read = fake_reads(&[
            ("LLM_PROVIDER", "kimi"),
            ("ANTHROPIC_API_KEY", "a-key"),
            ("DEEPSEEK_API_KEY", "d-key"),
            ("MOONSHOT_API_KEY", "k-key"),
        ]);

        let resolved = resolve_from_reads(read, true).unwrap();

        assert_eq!(
            resolved,
            ResolvedProvider::OpenAiCompat {
                vendor: Vendor::Kimi,
                api_key: "k-key".to_string()
            }
        );
        assert_eq!(resolved.mode_label(), "kimi (live)");
    }

    /// The gate's whole point, exercised for the new vendor: naming Kimi
    /// without the live flag, or without its key, is a BOOT ERROR — never a
    /// silent downgrade to mock and never a silent skip.
    #[test]
    fn kimi_fails_fast_without_the_live_flag_or_without_its_key() {
        let no_flag = resolve(
            Some("kimi".to_string()),
            false,
            None,
            None,
            Some("k-key".to_string()),
        )
        .unwrap_err();
        assert!(matches!(no_flag, LlmError::Misconfig(_)));

        let no_key = resolve(Some("kimi".to_string()), true, None, None, None).unwrap_err();
        match no_key {
            LlmError::Misconfig(m) => assert!(
                m.contains("MOONSHOT_API_KEY"),
                "the error must name the missing variable, got: {m}"
            ),
            other => panic!("expected Misconfig, got {other:?}"),
        }

        // The "moonshot" alias must behave identically to "kimi".
        let alias = resolve(
            Some("moonshot".to_string()),
            true,
            None,
            None,
            Some("k-key".to_string()),
        )
        .unwrap();
        assert_eq!(
            alias,
            ResolvedProvider::OpenAiCompat {
                vendor: Vendor::Kimi,
                api_key: "k-key".to_string()
            }
        );

        // A DeepSeek key must NOT satisfy a Kimi request.
        let wrong_key = resolve(
            Some("kimi".to_string()),
            true,
            None,
            Some("d-key".to_string()),
            None,
        )
        .unwrap_err();
        assert!(matches!(wrong_key, LlmError::Misconfig(_)));
    }
}
