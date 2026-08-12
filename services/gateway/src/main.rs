//! Client websocket fan-out: snapshot-then-stream from the Redis last-value
//! cache, conflated deltas for humans. Boots the shared runtime + the /ws route
//! and spawns the three bus→LVC→broadcast consumer loops. Phase 2, slice G.

use tokio::sync::broadcast;

use gateway::config::GatewayConfig;
use gateway::ingest::{self, Broadcast};
use gateway::ws::{ws_route, WsState};

const BROADCAST_CAP: usize = 4096;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();
    let cfg = GatewayConfig::from_env();

    // Redis LVC connection (multiplexed, cloneable). If Redis is down we log and
    // serve health only — the gateway is read-only fan-out and must not crash.
    //
    // Retried rather than attempted once (O-3). A single attempt lost a race it
    // only had to survive for seconds: on a node reboot this ran before CoreDNS
    // was serving, failed with "Temporary failure in name resolution", and the
    // gateway then never mounted `/ws` for the life of the process while
    // reporting 1/1 Running. The visible symptom was the Dashboard stuck on
    // "reconnecting…" — identical to a Traefik routing bug fixed the day
    // before, and the wrong diagnosis was one step away.
    //
    // An invalid URL is NOT retried: `Client::open` fails on a malformed
    // connection string, which is a configuration error that no amount of
    // waiting repairs.
    let redis = match redis::Client::open(cfg.redis_url.clone()) {
        Ok(client) => {
            common::startup::connect_with_retry("redis", || {
                client.get_multiplexed_async_connection()
            })
            .await
        }
        Err(e) => {
            tracing::error!(error = %e, "redis url invalid; gateway serving health only");
            None
        }
    };
    if redis.is_none() {
        common::startup::warn_degraded_forever("gateway", "no redis: /ws is not mounted");
    }

    let extra = match redis {
        Some(conn) => {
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
            ws_route(state)
        }
        None => axum::Router::new(),
    };

    common::run_service("gateway", extra).await
}
