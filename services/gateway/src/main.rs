//! Client websocket fan-out: snapshot-then-stream from the Redis last-value
//! cache, conflated deltas for humans. Boots the shared runtime + the /ws route
//! and spawns the three bus→LVC→broadcast consumer loops. Phase 2, slice G.

use anyhow::Context;
use tokio::sync::broadcast;

use gateway::config::GatewayConfig;
use gateway::ingest::{self, Broadcast};
use gateway::ws::{ws_route, WsState};

const BROADCAST_CAP: usize = 4096;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cfg = GatewayConfig::from_env();

    // A malformed connection string is a configuration error, and waiting does
    // not repair one — so this exits non-zero rather than serving health-only
    // forever. Note the URL itself is NOT in the context: it can carry a
    // password.
    let client = redis::Client::open(cfg.redis_url.clone()).context("redis url invalid")?;

    // Everything below runs *after* the listener is bound and `/healthz` is
    // answering (O-3a). Redis arriving late — a node reboot where CoreDNS is
    // not serving yet — costs readiness for as long as it takes and nothing
    // else. Before this, the same wait was capped at 15s by the liveness probe,
    // and a slower Redis meant no `/ws` for the life of the process while the
    // pod reported 1/1 Running. The visible symptom was the Dashboard stuck on
    // "reconnecting…" — identical to a Traefik routing bug fixed the day
    // before, and the wrong diagnosis was one step away.
    common::server::run_service_deferred("gateway", move || async move {
        let conn = common::startup::connect_until_ready("redis", || {
            client.get_multiplexed_async_connection()
        })
        .await;

        let (tx, _rx): (Broadcast, broadcast::Receiver<_>) = broadcast::channel(BROADCAST_CAP);

        // Ingest loops (quotes / cryptomid / orders).
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_quotes(b, c, t).await {
                    tracing::error!(error = %e, "gateway quotes loop exited");
                }
            });
        }
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_cryptomid(b, c, t).await {
                    tracing::error!(error = %e, "gateway cryptomid loop exited");
                }
            });
        }
        {
            let (b, c, t) = (cfg.brokers.clone(), conn.clone(), tx.clone());
            tokio::spawn(async move {
                if let Err(e) = ingest::run_orders(b, c, t).await {
                    tracing::error!(error = %e, "gateway orders loop exited");
                }
            });
        }

        let state = WsState {
            conn,
            tx,
            http: reqwest::Client::new(),
            core_api_url: cfg.core_api_url.clone(),
            conflate: cfg.conflate,
            max_instruments: cfg.max_instruments,
        };
        tracing::info!("gateway ws ENABLED");
        Ok(ws_route(state))
    })
    .await
}
