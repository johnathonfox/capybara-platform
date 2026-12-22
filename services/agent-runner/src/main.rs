//! The strategy factory: analyst/debate/architect/critic roles via the LLM router. Prompts are hot-reloaded data files in prompts/. Phase 4.
//!
//! Slice N: builds the router from env (mock by default; a real provider
//! requires `LLM_PROVIDER=<real>` + `LLM_LIVE_ENABLED=true` + its key — see
//! `crates/llm/src/gate.rs`). Slice R (THE LAST slice of Phase 4): when
//! `FACTORY_SCHEDULE_ENABLED=true`, also spawns the periodic factory
//! scheduler (`agent_runner::factory::run`) alongside the health/metrics
//! server; unset (the default), this is the same health-only boot every
//! slice before this one has had — no scheduler task, no Postgres
//! connection ever attempted.

use agent_runner::factory::{FactoryDeps, FactoryHealth, FactorySchedule, FactoryScheduleConfig};
use agent_runner::promote::{HttpRegistryClient, PromoteConfig};
use agent_runner::prompts::PromptStore;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    // Fails fast on a misconfigured provider, whichever workers are armed.
    agent_runner::router_boot::build_from_env()?;
    tracing::info!("agent-runner: router built");

    // `/factory/health` exists only when the scheduler does: with no scheduler
    // there is nothing that could go stale, and an endpoint reporting on a
    // factory that was never started would be answering a question nobody
    // asked.
    let mut extra = axum::Router::new();

    match FactoryScheduleConfig::from_env() {
        Some(cfg) => {
            let interval = cfg.interval;
            let router = agent_runner::router_boot::factory_from_env()?;
            let deps = build_factory_deps(cfg, router, PromptStore::from_env()).await?;
            let health = std::sync::Arc::new(FactoryHealth::new(
                interval,
                common::time::now_unix_ns() / 1_000_000_000,
            ));
            let route_health = health.clone();
            tokio::spawn(async move {
                agent_runner::factory::run(deps, health).await;
            });
            extra = extra.route(
                "/factory/health",
                axum::routing::get(move || {
                    let h = route_health.clone();
                    async move {
                        let s = h.status(common::time::now_unix_ns() / 1_000_000_000);
                        // 503 when stale, so `curl -fsS .../factory/health` is
                        // itself the check — no scraper, no alertmanager.
                        let code = if s.stale {
                            axum::http::StatusCode::SERVICE_UNAVAILABLE
                        } else {
                            axum::http::StatusCode::OK
                        };
                        (code, axum::Json(s))
                    }
                }),
            );
            tracing::info!(
                "agent-runner: factory scheduler spawned (FACTORY_SCHEDULE_ENABLED=true)"
            );
        }
        None => {
            tracing::info!(
                "agent-runner: factory scheduler disabled (FACTORY_SCHEDULE_ENABLED unset)"
            );
        }
    }

    // B6: the trade-idea worker, off unless IDEA_WORKER_ENABLED=true. It
    // builds its own router behind a per-run spend cap.
    // Its own report (`GET /ideas/worker`) exists either way, so "off" is an
    // answer rather than a missing route.
    use agent_runner::ideas::status::{self as idea_status, WorkerBoard};
    let started_at_ns = common::time::now_unix_ns();
    let board = match agent_runner::ideas::worker::WorkerConfig::from_env()? {
        Some(cfg) => {
            let board = WorkerBoard::starting(
                started_at_ns,
                cfg.poll.as_secs(),
                cfg.stale_after.as_secs(),
                &cfg.run_cap_usd,
            );
            let prompts = PromptStore::from_env();
            let task_board = board.clone();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::ideas::worker::run(cfg, prompts, task_board).await {
                    tracing::error!(error = %e, "agent-runner: idea worker stopped");
                }
            });
            tracing::info!("agent-runner: idea worker spawned (IDEA_WORKER_ENABLED=true)");
            board
        }
        None => {
            tracing::info!("agent-runner: idea worker disabled (IDEA_WORKER_ENABLED unset)");
            WorkerBoard::disabled("IDEA_WORKER_ENABLED", started_at_ns)
        }
    };
    extra = extra.merge(idea_status::router(board));

    // DECISIONS 22: the brief worker, off unless BRIEF_WORKER_ENABLED=true.
    // Its report (`GET /briefs/worker`) exists either way.
    use agent_runner::briefs::status::{self as brief_status, BriefWorkerBoard};
    let brief_board = match agent_runner::briefs::worker::BriefWorkerConfig::from_env()? {
        Some(cfg) => {
            let board = BriefWorkerBoard::starting(
                started_at_ns,
                cfg.poll.as_secs(),
                cfg.stale_after.as_secs(),
                &cfg.run_cap_usd,
            );
            let prompts = PromptStore::from_env();
            let task_board = board.clone();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::briefs::worker::run(cfg, prompts, task_board).await {
                    tracing::error!(error = %e, "agent-runner: brief worker stopped");
                }
            });
            tracing::info!("agent-runner: brief worker spawned (BRIEF_WORKER_ENABLED=true)");
            board
        }
        None => {
            tracing::info!("agent-runner: brief worker disabled (BRIEF_WORKER_ENABLED unset)");
            BriefWorkerBoard::disabled("BRIEF_WORKER_ENABLED", started_at_ns)
        }
    };
    extra = extra.merge(brief_status::router(brief_board));

    // DECISIONS 24: the levels worker ("Ask the analyst" on the order
    // ticket), off unless LEVELS_WORKER_ENABLED=true.
    match agent_runner::levels::worker::LevelsWorkerConfig::from_env()? {
        Some(cfg) => {
            let prompts = PromptStore::from_env();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::levels::worker::run(cfg, prompts).await {
                    tracing::error!(error = %e, "agent-runner: levels worker stopped");
                }
            });
            tracing::info!("agent-runner: levels worker spawned (LEVELS_WORKER_ENABLED=true)");
        }
        None => {
            tracing::info!("agent-runner: levels worker disabled (LEVELS_WORKER_ENABLED unset)");
        }
    }

    // DECISIONS 44: the index watch's news triage, off unless
    // TRIAGE_WORKER_ENABLED=true.
    match agent_runner::watch::worker::TriageWorkerConfig::from_env()? {
        Some(cfg) => {
            let prompts = PromptStore::from_env();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::watch::worker::run(cfg, prompts).await {
                    tracing::error!(error = %e, "agent-runner: triage worker stopped");
                }
            });
            tracing::info!("agent-runner: triage worker spawned (TRIAGE_WORKER_ENABLED=true)");
        }
        None => {
            tracing::info!("agent-runner: triage worker disabled (TRIAGE_WORKER_ENABLED unset)");
        }
    }

    // DECISIONS 45 (W5): the index watch's 30-minute sweep, off unless
    // SWEEP_WORKER_ENABLED=true.
    match agent_runner::watch::sweep::SweepWorkerConfig::from_env()? {
        Some(cfg) => {
            let prompts = PromptStore::from_env();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::watch::sweep::run(cfg, prompts).await {
                    tracing::error!(error = %e, "agent-runner: sweep worker stopped");
                }
            });
            tracing::info!("agent-runner: sweep worker spawned (SWEEP_WORKER_ENABLED=true)");
        }
        None => {
            tracing::info!("agent-runner: sweep worker disabled (SWEEP_WORKER_ENABLED unset)");
        }
    }

    // DECISIONS 45 (W6): the index watch's daily brief, off unless
    // MORNING_WORKER_ENABLED=true.
    match agent_runner::watch::morning::MorningWorkerConfig::from_env()? {
        Some(cfg) => {
            let prompts = PromptStore::from_env();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::watch::morning::run(cfg, prompts).await {
                    tracing::error!(error = %e, "agent-runner: morning worker stopped");
                }
            });
            tracing::info!("agent-runner: morning worker spawned (MORNING_WORKER_ENABLED=true)");
        }
        None => {
            tracing::info!("agent-runner: morning worker disabled (MORNING_WORKER_ENABLED unset)");
        }
    }

    // W3: the frontier take on a page, off unless REVIEW_WORKER_ENABLED=true.
    match agent_runner::watch::review::ReviewWorkerConfig::from_env()? {
        Some(cfg) => {
            let prompts = PromptStore::from_env();
            tokio::spawn(async move {
                if let Err(e) = agent_runner::watch::review::run(cfg, prompts).await {
                    tracing::error!(error = %e, "agent-runner: review worker stopped");
                }
            });
            tracing::info!("agent-runner: review worker spawned (REVIEW_WORKER_ENABLED=true)");
        }
        None => {
            tracing::info!("agent-runner: review worker disabled (REVIEW_WORKER_ENABLED unset)");
        }
    }

    common::run_service("agent-runner", extra).await
}

/// Assembles the scheduler's dependencies: loads `factory_schedule.yaml`,
/// opens the Timescale pool, and builds the registry client from
/// `PromoteConfig::from_env`. Only ever called when the scheduler is
/// enabled — the default (disabled) path never runs this, so it never
/// attempts a Postgres connection.
async fn build_factory_deps(
    cfg: FactoryScheduleConfig,
    router: llm::Router<llm::BudgetedProvider<llm::AnyProvider>, llm::TokioSleeper>,
    prompts: PromptStore,
) -> anyhow::Result<FactoryDeps<llm::AnyProvider, llm::TokioSleeper, HttpRegistryClient>> {
    let schedule = FactorySchedule::load(&cfg.schedule_path)
        .map_err(|e| anyhow::anyhow!("loading {}: {e}", cfg.schedule_path))?;

    let pg_cfg = agent_runner::factory::bars::PgConfig::from_env();
    let pool = agent_runner::factory::bars::connect(&pg_cfg)
        .await
        .map_err(|e| anyhow::anyhow!("connecting to Postgres for the factory scheduler: {e}"))?;

    let promote_cfg = PromoteConfig::from_env()?;
    let client = HttpRegistryClient::new(
        promote_cfg.core_api_url.clone(),
        promote_cfg.bot_service_token.clone().unwrap_or_default(),
    );

    Ok(FactoryDeps {
        router,
        prompts,
        pool,
        client,
        promote_cfg,
        schedule,
        cfg,
    })
}

#[cfg(test)]
mod tests {
    use agent_runner::factory::FactoryScheduleConfig;

    /// `main`'s `match FactoryScheduleConfig::from_env() { Some(_) => spawn,
    /// None => log }` takes the `None` arm whenever `FACTORY_SCHEDULE_ENABLED`
    /// is unset — the scheduler (and `build_factory_deps`'s Postgres
    /// connection attempt) is never spawned by default. Mirrors
    /// `ReconcileConfig::from_env`'s own `disabled_by_default_returns_none`
    /// test in `services/core-api/src/reconcile/config.rs`.
    #[test]
    fn factory_scheduler_disabled_by_default_takes_the_none_arm() {
        std::env::remove_var("FACTORY_SCHEDULE_ENABLED");
        assert!(FactoryScheduleConfig::from_env().is_none());
    }
}
