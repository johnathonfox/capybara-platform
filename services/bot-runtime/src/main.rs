//! Executes a strategy spec via spec-engine at full tick rate. Orders go to
//! core-api only: this binary links no broker client, and an egress
//! NetworkPolicy (deploy/k8s/base/networkpolicy.yaml, BACKLOG F-16) drops
//! anything a runner sends outside the cluster. Phase 3, slice L; registry
//! bridge R-BL5.
//!
//! **Registry mode (`STRATEGY_ID` set).** The spec comes from the strategy
//! registry at the version an admin has activated for that id — the
//! registry→execution bridge R-BL5 filed as missing. No pointer means idle,
//! which is a normal state and not an error. The process polls the pointer and
//! EXITS when it moves, so the supervisor restarts it onto the new version
//! (decision 2: restart, not hot-reload). It exits on a deactivate too, and
//! deliberately leaves any open position in place, still protected by its
//! broker-held bracket/OCO — deactivate means "stop deciding", not "stop
//! holding".
//!
//! **File mode (`STRATEGY_SPEC_PATH` set, `STRATEGY_ID` not).** The explicit
//! local/dev override, kept so the parity test and a laptop run need no
//! database. Orders carry no `strategy_version`; `(strategy_id, NULL)` is the
//! honest "version unrecorded" attribution bucket.
//!
//! Neither set → health-only boot, mirroring how consolidator/gateway/core-api
//! degrade rather than crash when a dependency is absent. A boot-time
//! spec/config error aborts startup — fail fast, a misconfigured bot must not
//! run.

use bot_runtime::config::SpecSource;
use bot_runtime::registry_client::RegistryClient;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let cfg = match bot_runtime::config::from_env() {
        Some(cfg) => cfg,
        None => {
            tracing::info!("no spec configured; bot-runtime idle");
            return common::run_service("bot-runtime", axum::Router::new()).await;
        }
    };

    let registry = bot_runtime::registry_client::HttpRegistryClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone(),
    );

    // (spec JSON, booted version). The version is `None` in file mode, and in
    // the idle case below where there is no spec at all.
    let (spec_json, booted_version) = match &cfg.spec_source {
        SpecSource::File { path } => {
            let json = std::fs::read_to_string(path)
                .map_err(|e| anyhow::anyhow!("reading spec {path}: {e}"))?;
            (Some(json), None)
        }
        SpecSource::Registry { strategy_id } => match registry.active_version(strategy_id).await {
            Ok(Some(version)) => {
                let json = registry
                    .spec_at(strategy_id, version)
                    .await
                    .map_err(|e| anyhow::anyhow!("fetching spec {strategy_id} v{version}: {e}"))?
                    .ok_or_else(|| {
                        anyhow::anyhow!(
                            "active pointer names {strategy_id} v{version}, \
                             which the registry does not list"
                        )
                    })?;
                (Some(json), Some(version))
            }
            Ok(None) => {
                tracing::info!(
                    strategy_id,
                    "no active version; idle until one is activated"
                );
                (None, None)
            }
            // A failed read at BOOT is fatal, unlike a failed poll (which
            // retries). Booting "idle" because core-api happened to be down
            // would be indistinguishable from a deliberate deactivation, and
            // the pod would sit there trading nothing while its pointer said
            // otherwise -- exactly the invisible-idle failure R-BL5 is about.
            Err(e) => {
                return Err(anyhow::anyhow!(
                    "reading active pointer for {strategy_id}: {e}"
                ))
            }
        },
    };

    // Poll in BOTH states, including idle. An idle process that never polled
    // would need a manual restart before an activation took effect, which is
    // the gap this slice exists to close.
    // R-BL6 liveness, spawned in BOTH states for the same reason the watcher is.
    // An idle pod that stayed silent would look exactly like one that was never
    // deployed, and telling those apart is the entire point of the alarm.
    if let SpecSource::Registry { strategy_id } = &cfg.spec_source {
        let id = strategy_id.clone();
        let beater = registry.clone();
        let secs = cfg.heartbeat_secs;
        tokio::spawn(async move {
            bot_runtime::heartbeat::beat_forever(&beater, &id, booted_version, secs).await;
        });
    }

    if let SpecSource::Registry { strategy_id } = &cfg.spec_source {
        let id = strategy_id.clone();
        let poll_secs = cfg.active_poll_secs;
        let watcher = registry.clone();
        tokio::spawn(async move {
            // Drains any in-flight order unit before returning (#107): the
            // exit below waits for nothing on its own.
            bot_runtime::active_watch::watch_then_stop(&watcher, &id, booted_version, poll_secs)
                .await;
            // Exit 0, not a panic: this is a clean, expected end of life. The
            // supervisor restarts the pod onto whatever the pointer now says,
            // and a non-zero exit would earn CrashLoopBackOff for doing the
            // right thing.
            std::process::exit(0);
        });
    }

    let Some(spec_json) = spec_json else {
        // Idle in registry mode: serve health and let the watcher above end the
        // process when something is activated.
        return common::run_service("bot-runtime", axum::Router::new()).await;
    };

    let any_spec =
        contracts::spec::parse_any(&spec_json).map_err(|e| anyhow::anyhow!("invalid spec: {e}"))?;
    bot_runtime::spec_boot::assert_live_safe(&any_spec)?;
    let mut engine = spec_engine::StrategyEngine::from_any(&any_spec)
        .map_err(|e| anyhow::anyhow!("invalid spec (engine): {e}"))?;

    tracing::info!(
        strategy_id = %cfg.strategy_id,
        version = ?booted_version,
        "bot-runtime booting with a loaded spec"
    );

    let inputs = bot_runtime::spec_boot::spec_inputs(&any_spec);
    let client = bot_runtime::core_api_client::HttpCoreApiClient::new(
        cfg.core_api_url.clone(),
        cfg.bot_service_token.clone(),
    );
    let mut sink = bot_runtime::sink::HttpOrderSink::new(
        client.clone(),
        cfg.strategy_id.clone(),
        booted_version,
    );

    // Only registry mode reports a running version: file mode booted no
    // version, so there is nothing a handover could be measured between.
    let first_bar = booted_version.map(|v| {
        (
            bot_runtime::driver::FirstBarReport::new(cfg.strategy_id.clone(), v),
            registry.clone(),
        )
    });

    let brokers = cfg.kafka_brokers.clone();
    let group = format!("bot-runtime-{}", cfg.strategy_id);
    tokio::spawn(async move {
        if let Err(e) = bot_runtime::driver::run_consumer_loop(
            &brokers,
            &group,
            inputs,
            &mut engine,
            &client,
            &mut sink,
            first_bar,
        )
        .await
        {
            tracing::error!(error = %e, "bot-runtime consumer loop exited");
        }
    });

    common::run_service("bot-runtime", axum::Router::new()).await
}
