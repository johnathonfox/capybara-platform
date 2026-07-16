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
    let redis = match redis::Client::open(cfg.redis_url.clone()) {
        Ok(client) => match client.get_multiplexed_async_connection().await {
            Ok(conn) => Some(conn),
            Err(e) => {
                tracing::error!(error = %e, "redis connect failed; gateway serving health only");
                None
            }
        },
        Err(e) => {
            tracing::error!(error = %e, "redis url invalid; gateway serving health only");
            None
        }
    };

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
