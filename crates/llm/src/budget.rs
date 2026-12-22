//! Spend caps (PLAN B5). The router only METERS cost; nothing in this crate
//! stopped a run from spending without limit. `BudgetedProvider` wraps any
//! `Provider` and refuses a call that could take a run past its cap.
//!
//! # How the cap holds
//!
//! - **Worst case first.** Before a call, its worst-case cost is reserved:
//!   input estimated at one token per 3 characters (conservative; English
//!   averages about 4), priced as if all of it were written to the prompt
//!   cache (the dearest input), plus the full `max_tokens` of output, at the
//!   tier's price. The call is refused if `spent + reserved + worst > cap`, so the
//!   cap can't be overshot by "one more call". Wrapping at the provider
//!   level means the router's token floor has already been applied to
//!   `max_tokens`, and every retry is checked and charged on its own.
//! - **Then actual.** After the call, the reservation is released and the
//!   provider-reported usage is charged with the same `compute_cost` the
//!   router meters with. A failed call releases its reservation and charges
//!   nothing.
//! - **Concurrent calls** each hold their own reservation, so parallel stages
//!   can't jointly overshoot.
//! - **Fails closed on prices.** With a zero price the cap measures nothing,
//!   so construction refuses unless the caller explicitly allows it (tests,
//!   the mock provider).
//!
//! The ledger is per run: call [`BudgetedProvider::reset`] when a new run
//! starts. A per-DAY cap is a different job: it belongs where runs are
//! claimed (core-api, at claim time), not in one process's memory.
use std::sync::{Arc, Mutex};

use contracts::run_fingerprint::{RoleFingerprint, RunFingerprint};
use rust_decimal::Decimal;

use crate::cost::compute_cost;
use crate::error::LlmError;
use crate::fingerprint;
use crate::provider::Provider;
use crate::router::{RouterConfig, TierPrice};
use crate::types::{CompletionRequest, CompletionResponse, Tier, Usage};

/// Characters per token used for the worst-case INPUT estimate.
const CHARS_PER_TOKEN_ESTIMATE: u64 = 3;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct BudgetConfig {
    /// Most a run may spend, in the same currency as the tier prices.
    pub run_cap: Decimal,
    pub price_frontier: TierPrice,
    pub price_cheap: TierPrice,
    /// Allow a zero price on either tier. Only for the mock provider and
    /// tests: with a zero price the cap cannot measure anything.
    pub allow_zero_prices: bool,
}

impl BudgetConfig {
    /// The router's own prices, so the cap and the metering can't disagree.
    pub fn from_router(router: &RouterConfig, run_cap: Decimal) -> Self {
        Self {
            run_cap,
            price_frontier: router.price_frontier,
            price_cheap: router.price_cheap,
            allow_zero_prices: false,
        }
    }

    fn price(&self, tier: Tier) -> TierPrice {
        match tier {
            Tier::Frontier => self.price_frontier,
            Tier::Cheap => self.price_cheap,
        }
    }
}

/// What a run has spent so far.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RunLedger {
    pub spent: Decimal,
    /// Worst-case cost of calls in flight.
    pub reserved: Decimal,
    pub calls: u32,
    pub refused: u32,
    /// Every input token read, cached or not.
    pub input_tokens: u64,
    pub output_tokens: u64,
    /// Of `input_tokens`, those written to and read from the prompt cache.
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
}

pub struct BudgetedProvider<P: Provider> {
    inner: P,
    config: BudgetConfig,
    ledger: Arc<Mutex<RunLedger>>,
    /// What answered this run (`crate::fingerprint`).
    roles: Arc<Mutex<Vec<RoleFingerprint>>>,
}

impl<P: Provider> BudgetedProvider<P> {
    pub fn new(inner: P, config: BudgetConfig) -> Result<Self, LlmError> {
        if config.run_cap <= Decimal::ZERO {
            return Err(LlmError::Misconfig(
                "LLM run cap must be greater than zero".to_string(),
            ));
        }
        if !config.allow_zero_prices {
            for (tier, p) in [
                ("frontier", config.price_frontier),
                ("cheap", config.price_cheap),
            ] {
                if [
                    p.input_per_1k,
                    p.output_per_1k,
                    p.cache_write_per_1k,
                    p.cache_read_per_1k,
                ]
                .iter()
                .any(|v| *v <= Decimal::ZERO)
                {
                    return Err(LlmError::Misconfig(format!(
                        "LLM_PRICE_{}_* must be set above zero for a spend cap to mean anything",
                        tier.to_uppercase()
                    )));
                }
            }
        }
        Ok(Self {
            inner,
            config,
            ledger: Arc::new(Mutex::new(RunLedger::default())),
            roles: Arc::default(),
        })
    }

    /// Start a new run: zero the ledger and the fingerprint. Calls still in flight from the
    /// previous run release reservations they no longer hold, which is
    /// clamped at zero.
    pub fn reset(&self) {
        *self.lock() = RunLedger::default();
        self.lock_roles().clear();
    }

    /// Which prompts, models and settings answered this run so far; `None`
    /// before any call has. Read it with [`Self::snapshot`], before `reset`.
    pub fn fingerprint(&self) -> Option<RunFingerprint> {
        fingerprint::finish(&self.lock_roles())
    }

    pub fn snapshot(&self) -> RunLedger {
        *self.lock()
    }

    pub fn config(&self) -> &BudgetConfig {
        &self.config
    }

    /// The wrapped provider.
    pub fn inner(&self) -> &P {
        &self.inner
    }

    /// Worst-case cost of `req` at its tier's price.
    pub fn worst_case_cost(&self, req: &CompletionRequest) -> Decimal {
        let chars: u64 = req.system.chars().count() as u64
            + req
                .messages
                .iter()
                .map(|m| m.content.chars().count() as u64)
                .sum::<u64>();
        let input_tokens = chars.div_ceil(CHARS_PER_TOKEN_ESTIMATE);
        let input_tokens = u32::try_from(input_tokens).unwrap_or(u32::MAX);
        let price = self.config.price(req.tier);
        // Priced at whichever input rate is dearer: a cache write costs more
        // than plain input.
        let usage = if price.cache_write_per_1k > price.input_per_1k {
            Usage {
                cache_write_tokens: input_tokens,
                output_tokens: req.max_tokens,
                ..Default::default()
            }
        } else {
            Usage {
                input_tokens,
                output_tokens: req.max_tokens,
                ..Default::default()
            }
        };
        compute_cost(&usage, &price)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, RunLedger> {
        // A poisoned lock only means another call panicked mid-update; the
        // ledger's numbers are still the best record of spend we have.
        self.ledger.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lock_roles(&self) -> std::sync::MutexGuard<'_, Vec<RoleFingerprint>> {
        self.roles.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn release(&self, worst: Decimal) {
        let mut l = self.lock();
        l.reserved = (l.reserved - worst).max(Decimal::ZERO);
    }
}

/// An error after the provider answered 200: the call was billed even
/// though nothing usable came back. A transport or status error was not.
fn billed_failure(e: &LlmError) -> bool {
    matches!(
        e,
        LlmError::EmptyResponse | LlmError::ReasoningOnly { .. } | LlmError::Parse(_)
    )
}

impl<P: Provider> Provider for BudgetedProvider<P> {
    async fn complete(&self, req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
        let worst = self.worst_case_cost(req);
        {
            let mut l = self.lock();
            let projected = l.spent + l.reserved + worst;
            if projected > self.config.run_cap {
                l.refused += 1;
                metrics::counter!("llm_budget_refused_total", "label" => req.label.clone())
                    .increment(1);
                return Err(LlmError::BudgetExceeded {
                    spent: l.spent,
                    worst_case: worst,
                    cap: self.config.run_cap,
                });
            }
            l.reserved += worst;
        }

        let result = self.inner.complete(req).await;
        self.release(worst);
        let resp = match result {
            Ok(r) => r,
            Err(e) => {
                if billed_failure(&e) {
                    // The provider answered and billed the call; only its
                    // body was unusable, and its usage went with it. Charge
                    // the worst case: an estimate high is a cap that holds,
                    // an estimate of zero is spend nobody sees.
                    let mut l = self.lock();
                    l.spent += worst;
                    l.calls += 1;
                }
                return Err(e);
            }
        };

        fingerprint::record(&mut self.lock_roles(), req, &resp.model);
        let cost = compute_cost(&resp.usage, &self.config.price(req.tier));
        let mut l = self.lock();
        l.spent += cost;
        l.calls += 1;
        l.input_tokens += u64::from(resp.usage.total_input());
        l.output_tokens += u64::from(resp.usage.output_tokens);
        l.cache_write_tokens += u64::from(resp.usage.cache_write_tokens);
        l.cache_read_tokens += u64::from(resp.usage.cache_read_tokens);
        Ok(resp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::{Message, ModelId, Role};
    use std::str::FromStr;
    use std::sync::atomic::{AtomicU32, Ordering};

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }

    /// Reports a fixed usage, counts calls, optionally fails.
    struct Fixed {
        usage: Usage,
        calls: AtomicU32,
        fail: bool,
    }

    impl Provider for Fixed {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            self.calls.fetch_add(1, Ordering::SeqCst);
            if self.fail {
                return Err(LlmError::Status(500, "down".into()));
            }
            Ok(CompletionResponse {
                stop: crate::types::StopReason::Complete,
                text: "ok".into(),
                model: ModelId("m".into()),
                usage: self.usage,
            })
        }
    }

    fn fixed(input: u32, output: u32) -> Fixed {
        Fixed {
            usage: Usage {
                input_tokens: input,
                output_tokens: output,
                ..Default::default()
            },
            calls: AtomicU32::new(0),
            fail: false,
        }
    }

    fn cfg(cap: &str) -> BudgetConfig {
        BudgetConfig {
            run_cap: d(cap),
            // $1 per 1k in, $2 per 1k out — round numbers for the arithmetic.
            price_frontier: TierPrice::new(d("1"), d("2")),
            price_cheap: TierPrice::new(d("0.1"), d("0.2")),
            allow_zero_prices: false,
        }
    }

    /// 300 characters of input (≤ 100 tokens) and `max_tokens` of output.
    fn req(tier: Tier, max_tokens: u32) -> CompletionRequest {
        CompletionRequest {
            tier,
            system: "s".repeat(100),
            messages: vec![Message {
                cache: false,
                role: Role::User,
                content: "u".repeat(200),
            }],
            max_tokens,
            temperature: Decimal::ZERO,
            label: "test".into(),
        }
    }

    #[test]
    fn worst_case_counts_full_output_and_conservative_input() {
        let b = BudgetedProvider::new(fixed(0, 0), cfg("10")).unwrap();
        // 300 chars / 3 = 100 tokens at the cache-write price ($1.25/1k, the
        // dearest input) = 0.125; 1000 out × $2/1k = 2.0
        assert_eq!(b.worst_case_cost(&req(Tier::Frontier, 1000)), d("2.125"));
        assert_eq!(b.worst_case_cost(&req(Tier::Cheap, 1000)), d("0.2125"));
    }

    /// A cached call is charged for what it wrote and read, each at its own
    /// price, and the ledger counts every input token.
    #[tokio::test]
    async fn cache_writes_and_reads_are_charged_and_counted() {
        let p = Fixed {
            usage: Usage {
                input_tokens: 100,
                output_tokens: 50,
                cache_write_tokens: 1_000,
                cache_read_tokens: 4_000,
            },
            calls: AtomicU32::new(0),
            fail: false,
        };
        let b = BudgetedProvider::new(p, cfg("10")).unwrap();
        b.complete(&req(Tier::Frontier, 100)).await.unwrap();
        let l = b.snapshot();
        // 0.1*1 + 0.05*2 + 1*1.25 + 4*0.1 = 0.1 + 0.1 + 1.25 + 0.4
        assert_eq!(l.spent, d("1.85"));
        assert_eq!(l.input_tokens, 5_100);
        assert_eq!((l.cache_write_tokens, l.cache_read_tokens), (1_000, 4_000));
    }

    /// Billed but answered with a refusal (Haiku 5.5 safety classifiers).
    struct Refusing;

    impl Provider for Refusing {
        async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LlmError> {
            Ok(CompletionResponse {
                stop: crate::types::StopReason::Refusal {
                    category: Some("cyber".into()),
                },
                text: String::new(),
                model: ModelId("m".into()),
                usage: Usage {
                    input_tokens: 500,
                    output_tokens: 250,
                    ..Default::default()
                },
            })
        }
    }

    /// The router names a refusal as an error, but the call was billed: the
    /// run ledger still charges it, so the caps stay honest.
    #[tokio::test]
    async fn a_refused_call_is_still_charged() {
        let b = BudgetedProvider::new(Refusing, cfg("10")).unwrap();
        let router = crate::router::Router::new(
            b,
            crate::router::RouterConfig::from_env_scoped("BUDGET_TEST_UNSET_"),
            crate::sleeper::NoopSleeper,
        );
        let err = router
            .complete(req(Tier::Frontier, 1000))
            .await
            .unwrap_err();
        assert!(matches!(err, LlmError::Refused { .. }), "{err:?}");
        let l = router.provider().snapshot();
        assert_eq!(l.spent, d("1.0"));
        assert_eq!(l.calls, 1);
    }

    #[tokio::test]
    async fn charges_actual_usage_not_the_reservation() {
        let b = BudgetedProvider::new(fixed(500, 250), cfg("10")).unwrap();
        b.complete(&req(Tier::Frontier, 1000)).await.unwrap();
        let l = b.snapshot();
        // 0.5 × 1 + 0.25 × 2 = 1.0
        assert_eq!(l.spent, d("1.0"));
        assert_eq!(l.reserved, Decimal::ZERO);
        assert_eq!(l.calls, 1);
        assert_eq!((l.input_tokens, l.output_tokens), (500, 250));
    }

    #[tokio::test]
    async fn refuses_before_calling_when_the_worst_case_would_pass_the_cap() {
        // Each call: actual 1.0, worst case 2.1. Cap 3.0:
        // call 1: 0 + 2.1 <= 3 ok -> spent 1.0
        // call 2: 1.0 + 2.1 > 3 -> refused, provider never called
        let inner = fixed(500, 250);
        let b = BudgetedProvider::new(inner, cfg("3.0")).unwrap();
        b.complete(&req(Tier::Frontier, 1000)).await.unwrap();
        let err = b.complete(&req(Tier::Frontier, 1000)).await.unwrap_err();
        assert!(matches!(err, LlmError::BudgetExceeded { .. }), "{err:?}");
        assert_eq!(b.inner.calls.load(Ordering::SeqCst), 1);
        let l = b.snapshot();
        assert_eq!(l.spent, d("1.0"));
        assert_eq!(l.refused, 1);
        // A cheaper call still fits.
        b.complete(&req(Tier::Cheap, 1000)).await.unwrap();
    }

    #[tokio::test]
    async fn a_failed_call_releases_its_reservation_and_charges_nothing() {
        let mut inner = fixed(500, 250);
        inner.fail = true;
        let b = BudgetedProvider::new(inner, cfg("10")).unwrap();
        assert!(b.complete(&req(Tier::Frontier, 1000)).await.is_err());
        let l = b.snapshot();
        assert_eq!(l.spent, Decimal::ZERO);
        assert_eq!(l.reserved, Decimal::ZERO);
        assert_eq!(l.calls, 0);
    }

    /// A 200 whose body could not be used was still billed: it is charged
    /// at its worst case rather than at nothing.
    #[tokio::test]
    async fn a_billed_answer_that_could_not_be_used_is_charged_its_worst_case() {
        struct Empty;
        impl Provider for Empty {
            async fn complete(
                &self,
                _r: &CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                Err(LlmError::EmptyResponse)
            }
        }
        let b = BudgetedProvider::new(Empty, cfg("10")).unwrap();
        let r = req(Tier::Frontier, 1000);
        let worst = b.worst_case_cost(&r);
        assert!(worst > Decimal::ZERO);
        assert!(b.complete(&r).await.is_err());
        let l = b.snapshot();
        assert_eq!((l.spent, l.reserved, l.calls), (worst, Decimal::ZERO, 1));
    }

    #[tokio::test]
    async fn reset_starts_a_new_run() {
        let b = BudgetedProvider::new(fixed(500, 250), cfg("3.0")).unwrap();
        b.complete(&req(Tier::Frontier, 1000)).await.unwrap();
        assert!(b.complete(&req(Tier::Frontier, 1000)).await.is_err());
        b.reset();
        assert_eq!(b.snapshot(), RunLedger::default());
        b.complete(&req(Tier::Frontier, 1000)).await.unwrap();
    }

    #[tokio::test]
    async fn concurrent_calls_cannot_jointly_overshoot() {
        /// Holds every call open until released, so reservations overlap.
        struct Gate {
            open: tokio::sync::Semaphore,
            entered: AtomicU32,
        }
        impl Provider for Arc<Gate> {
            async fn complete(
                &self,
                _r: &CompletionRequest,
            ) -> Result<CompletionResponse, LlmError> {
                self.entered.fetch_add(1, Ordering::SeqCst);
                // A permit, not a Notify: a release that lands before this
                // call starts waiting is still seen.
                let _p = self.open.acquire().await.expect("semaphore open");
                Ok(CompletionResponse {
                    stop: crate::types::StopReason::Complete,
                    text: "ok".into(),
                    model: ModelId("m".into()),
                    usage: Usage {
                        input_tokens: 0,
                        output_tokens: 0,
                        ..Default::default()
                    },
                })
            }
        }
        let gate = Arc::new(Gate {
            open: tokio::sync::Semaphore::new(0),
            entered: AtomicU32::new(0),
        });
        // Worst case 2.125 each; cap 5 admits two in flight, not three.
        let b = Arc::new(BudgetedProvider::new(gate.clone(), cfg("5")).unwrap());
        let r = req(Tier::Frontier, 1000);
        let (b1, b2, r1, r2) = (b.clone(), b.clone(), r.clone(), r.clone());
        let h1 = tokio::spawn(async move { b1.complete(&r1).await });
        let h2 = tokio::spawn(async move { b2.complete(&r2).await });
        while gate.entered.load(Ordering::SeqCst) < 2 {
            tokio::task::yield_now().await;
        }
        assert_eq!(b.snapshot().reserved, d("4.25"));
        let third = b.complete(&r).await.unwrap_err();
        assert!(matches!(third, LlmError::BudgetExceeded { .. }));
        gate.open.add_permits(2);
        h1.await.unwrap().unwrap();
        h2.await.unwrap().unwrap();
        assert_eq!(b.snapshot().reserved, Decimal::ZERO);
    }

    #[test]
    fn construction_fails_closed_on_zero_prices_or_cap() {
        let mut c = cfg("2");
        c.price_cheap.output_per_1k = Decimal::ZERO;
        assert!(matches!(
            BudgetedProvider::new(fixed(0, 0), c),
            Err(LlmError::Misconfig(_))
        ));
        c.allow_zero_prices = true;
        assert!(BudgetedProvider::new(fixed(0, 0), c).is_ok());
        // A zero cache price would meter cached input as free.
        let mut c = cfg("2");
        c.price_frontier.cache_read_per_1k = Decimal::ZERO;
        assert!(matches!(
            BudgetedProvider::new(fixed(0, 0), c),
            Err(LlmError::Misconfig(_))
        ));
        assert!(matches!(
            BudgetedProvider::new(fixed(0, 0), cfg("0")),
            Err(LlmError::Misconfig(_))
        ));
    }

    #[test]
    fn from_router_uses_the_router_prices() {
        let mut rc = RouterConfig::from_env();
        rc.price_frontier = TierPrice::new(d("3"), d("15"));
        let c = BudgetConfig::from_router(&rc, d("2"));
        assert_eq!(c.price_frontier, rc.price_frontier);
        assert_eq!(c.price_cheap, rc.price_cheap);
        assert!(!c.allow_zero_prices);
    }

    #[tokio::test]
    async fn the_fingerprint_names_what_answered_and_starts_again_on_reset() {
        let p = BudgetedProvider::new(fixed(10, 10), cfg("100")).unwrap();
        assert!(p.fingerprint().is_none(), "nothing has answered");
        let mut r = CompletionRequest {
            tier: Tier::Cheap,
            system: "a secret prompt".into(),
            messages: vec![Message::user("a private input")],
            max_tokens: 64,
            temperature: Decimal::ZERO,
            label: "watch_sweep".into(),
        };
        p.complete(&r).await.unwrap();
        // A retry adds to the conversation: the same definition, twice.
        r.messages.push(Message {
            role: Role::Assistant,
            content: "not json".into(),
            cache: false,
        });
        p.complete(&r).await.unwrap();
        let f = p.fingerprint().unwrap();
        assert_eq!(f.roles.len(), 1);
        assert_eq!((f.roles[0].calls, f.roles[0].model.as_str()), (2, "m"));
        let stored = serde_json::to_string(&f).unwrap();
        assert!(!stored.contains("secret") && !stored.contains("private"));

        // A hot-reloaded prompt mid-run is a second definition.
        r.system = "an edited prompt".into();
        p.complete(&r).await.unwrap();
        assert_eq!(p.fingerprint().unwrap().roles.len(), 2);

        p.reset();
        assert!(p.fingerprint().is_none());
    }

    #[tokio::test]
    async fn a_call_that_failed_leaves_no_fingerprint() {
        let mut inner = fixed(10, 10);
        inner.fail = true;
        let p = BudgetedProvider::new(inner, cfg("100")).unwrap();
        let r = CompletionRequest {
            tier: Tier::Cheap,
            system: "s".into(),
            messages: vec![Message::user("u")],
            max_tokens: 64,
            temperature: Decimal::ZERO,
            label: "x".into(),
        };
        assert!(p.complete(&r).await.is_err());
        assert!(p.fingerprint().is_none());
    }
}
