//! Vendor websockets -> normalized bus events. Phase 1 ships the Alpaca
//! equities trade feed: connect the IEX websocket, normalize frames through the
//! instrument registry, and produce `Trade`s onto `md.trades.v1` — with the
//! reconnect hardening carried from the legacy harvest (JSON-text handshake
//! under a timeout, fresh socket per retry, 1s→30s backoff that resets only on a
//! clean connect, full resubscribe after every reconnect). See `stream.rs`.
//!
//! Alongside the equities feed, R3c adds crypto venue feeds (Coinbase, Kraken,
//! Binance public market data — no auth) producing `Quote`s onto
//! `md.quotes.v1`. Each enabled venue (`CRYPTO_VENUES`) runs as its own
//! reconnect-with-backoff task, same hardening pattern. See `crypto.rs`.
//!
//! Alongside the feeds it runs the shared service runtime (JSON tracing,
//! Prometheus `/metrics`, SNTP clock-drift in `/healthz` + `/readyz`). With no
//! Alpaca credentials (dev/CI) the equities feed is disabled and the service
//! boots health-only rather than crashing the pod; crypto is independent of
//! Alpaca credentials and controlled solely by `CRYPTO_VENUES`.

mod backfill;
mod backoff;
mod broker_stream;
mod config;
mod crypto;
mod crypto_trades;
mod followed;
mod liveness;
mod prints;
mod publish;
mod ready;
mod status;
mod stream;

use std::sync::Arc;
use std::time::Duration;

use bus::Producer;
use contracts::feeds::{flag, kind, name, reason, FeedStatus};
use contracts::registry::{AssetClass, Registry};
use status::{Board, ExitGuard};

/// How long the pod may wait for its Alpaca market-data streams to subscribe
/// before it reads ready anyway (`FEED_READY_MAX_WAIT_SECS`; `ready`). Long
/// enough for a connect, the handshake and Alpaca's answer, with retries;
/// short enough that an outage does not stall a deploy's rollout check.
const DEFAULT_READY_MAX_WAIT_SECS: u64 = 60;

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    common::telemetry::init();

    let registry = Arc::new(Registry::load_default()?);
    // Gap #56: every boot decision below is recorded here, before the
    // server binds, and served as `GET /feeds`.
    let board = Board::new(common::time::now_unix_ns());
    // W8: the index's stocks whose prints are counted (never published),
    // `FEED_PRINTS_SYMBOLS` (comma list; empty is off) and the block size,
    // `FEED_PRINTS_BLOCK_NOTIONAL_USD` ($1,000,000).
    let prints_book = prints_from_env()?;
    let prints_routes = prints_book.clone();

    // `F-15`: the one place DATA_SOURCE is read. Unset or unknown stops the
    // service here. A label that is not live opens no Alpaca market-data
    // socket below, whatever flags or credentials are present.
    let data_source = config::DataSource::from_env()?;
    let alpaca_market_data = data_source.opens_alpaca_market_data();
    tracing::info!(?data_source, alpaca_market_data, "DATA_SOURCE");
    if !alpaca_market_data {
        for (feed, feed_kind) in ALPACA_MARKET_DATA_FEEDS {
            board.record(FeedStatus::disarmed(
                feed,
                feed_kind,
                reason::DATA_SOURCE,
                Some(flag::DATA_SOURCE),
            ));
        }
    }

    // What readiness waits on (BACKLOG `F-36`): each armed Alpaca market-data
    // stream's first frame after subscribing.
    let mut pending = Vec::new();
    if alpaca_market_data {
        match config::FeedConfig::from_env() {
            Ok(config) => {
                let row = board.record(FeedStatus {
                    tape: Some(config.feed.path().to_string()),
                    ..FeedStatus::armed(
                        name::ALPACA_EQUITIES,
                        kind::EQUITY_TRADES,
                        config::instruments_for(&registry, AssetClass::UsEquity, "alpaca"),
                    )
                });
                let guard = ExitGuard::new(board.clone(), row);
                let registry = registry.clone();
                let (subscribed, waiting) = ready::pair(name::ALPACA_EQUITIES);
                pending.push(waiting);
                // DECISIONS 23: the followed equities ride the same socket,
                // and `GET /feeds` lists the ones it subscribes now.
                let followed_board = board.clone();
                let followed = stream::followed_feed(
                    registry.clone(),
                    followed::FollowedConfig::from_env(),
                    Arc::new(move |symbols: &std::collections::BTreeSet<String>| {
                        let ids = symbols
                            .iter()
                            .filter_map(|s| contracts::registry::synthetic_equity_id(s))
                            .collect();
                        followed_board.set_followed(row, ids);
                    }),
                );
                let book = prints_book.clone();
                tokio::spawn(async move {
                    let mut guard = guard;
                    if let Err(err) =
                        stream::run(config, registry, Some(subscribed), Some(followed), book).await
                    {
                        guard.failed();
                        tracing::error!(error = %err, "feed task exited");
                    }
                });
            }
            Err(disarm) => {
                board.record(FeedStatus::disarmed(
                    name::ALPACA_EQUITIES,
                    kind::EQUITY_TRADES,
                    disarm.reason,
                    Some(disarm.flag),
                ));
                tracing::warn!(%disarm, "equity feed config unusable (credentials or ALPACA_DATA_FEED); feed disabled (health only)");
            }
        }
    }

    spawn_broker_stream(&registry, &board);
    // Public venue sockets with no credentials and no documented connection
    // limit: CRYPTO_VENUES alone governs them, not DATA_SOURCE (the F-15
    // design leaves crypto untouched). CI keeps it unset where DATA_SOURCE is
    // `none`.
    spawn_crypto_venues(&registry, &board, config::CryptoConfig::from_env());
    if alpaca_market_data {
        pending.extend(spawn_crypto_trades(&registry, &board));
    }

    // Not ready, so a rolling deploy keeps the old pod streaming, until every
    // armed Alpaca market-data stream is live (`ready`, BACKLOG `F-36`). The
    // feeds above already run; only the routes and `/readyz` wait.
    let max_wait = Duration::from_secs(common::config::env_parse(
        "FEED_READY_MAX_WAIT_SECS",
        DEFAULT_READY_MAX_WAIT_SECS,
    ));
    common::server::run_service_deferred("feed-handlers", move || async move {
        let outcome = ready::wait_all(pending, max_wait).await;
        if outcome.late.is_empty() {
            tracing::info!(
                subscribed = ?outcome.subscribed,
                ended = ?outcome.ended,
                "every armed Alpaca market-data stream is live; ready"
            );
        } else {
            tracing::warn!(
                late = ?outcome.late,
                subscribed = ?outcome.subscribed,
                max_wait_secs = max_wait.as_secs(),
                "an Alpaca market-data stream did not subscribe in time; ready anyway, so a \
                 vendor outage or a refused socket cannot hold a deploy"
            );
        }
        let routes = status::router(board);
        Ok(match prints_routes {
            Some(book) => routes.merge(prints::router(book)),
            None => routes,
        })
    })
    .await
}

/// The prints book (W8), or `None` when `FEED_PRINTS_SYMBOLS` is unset or
/// empty.
fn prints_from_env() -> anyhow::Result<Option<Arc<prints::PrintBook>>> {
    let raw = common::config::env_or("FEED_PRINTS_SYMBOLS", "");
    let symbols: std::collections::BTreeSet<String> = raw
        .split(',')
        .map(|s| s.trim().to_ascii_uppercase())
        .filter(|s| !s.is_empty())
        .collect();
    if symbols.is_empty() {
        return Ok(None);
    }
    if symbols.len() > 60
        || symbols
            .iter()
            .any(|s| !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '.'))
    {
        anyhow::bail!("FEED_PRINTS_SYMBOLS must be at most 60 plain tickers");
    }
    let block_raw = common::config::env_or("FEED_PRINTS_BLOCK_NOTIONAL_USD", "1000000");
    let block: rust_decimal::Decimal = block_raw
        .trim()
        .parse()
        .ok()
        .filter(|d: &rust_decimal::Decimal| *d > rust_decimal::Decimal::ZERO)
        .ok_or_else(|| {
            anyhow::anyhow!(
                "FEED_PRINTS_BLOCK_NOTIONAL_USD={block_raw:?} is not a positive decimal"
            )
        })?;
    tracing::info!(symbols = symbols.len(), block_notional_usd = %block, "prints: counting the index's stocks (W8)");
    Ok(Some(prints::PrintBook::new(symbols, block)))
}

/// The Alpaca market-data sockets `DATA_SOURCE` governs (`F-15`), as recorded
/// on the board when it forbids them: the ones that spend the account's
/// connection slots. Not the broker's order-update stream, which is the order
/// path and which any environment that trades needs. Not the public crypto
/// venues, which hold no Alpaca slot.
const ALPACA_MARKET_DATA_FEEDS: [(&str, &str); 2] = [
    (name::ALPACA_EQUITIES, kind::EQUITY_TRADES),
    (name::ALPACA_CRYPTO_TRADES, kind::CRYPTO_TRADES),
];

/// Spawn the Alpaca trading `/stream` order-update feed (sub-project A) when it
/// is both enabled (`BROKER_STREAM_ENABLED`) and credentialed. Disabled by
/// default so an operator stop survives a restart (LESSONS §2); enabled-but-
/// uncredentialed is a misconfiguration we log and skip rather than crash on.
fn spawn_broker_stream(registry: &Arc<Registry>, board: &Arc<Board>) {
    match config::BrokerStreamConfig::from_env() {
        Ok(Some(config)) => {
            let row = board.record(FeedStatus::armed(
                name::ALPACA_TRADE_UPDATES,
                kind::BROKER_ORDER_UPDATES,
                Vec::new(),
            ));
            let guard = ExitGuard::new(board.clone(), row);
            let registry = registry.clone();
            tokio::spawn(async move {
                let mut guard = guard;
                if let Err(err) = broker_stream::run(config, registry).await {
                    guard.failed();
                    tracing::error!(error = %err, "broker stream task exited");
                }
            });
        }
        Ok(None) => {
            board.record(FeedStatus::disarmed(
                name::ALPACA_TRADE_UPDATES,
                kind::BROKER_ORDER_UPDATES,
                reason::FLAG_OFF,
                Some(flag::BROKER_STREAM_ENABLED),
            ));
            tracing::info!("BROKER_STREAM_ENABLED off; broker order feed disabled")
        }
        Err(disarm) => {
            board.record(FeedStatus::disarmed(
                name::ALPACA_TRADE_UPDATES,
                kind::BROKER_ORDER_UPDATES,
                disarm.reason,
                Some(disarm.flag),
            ));
            tracing::warn!(%disarm, "broker stream enabled but credentials absent; disabled")
        }
    }
}

/// Spawn one reconnect-with-backoff task per enabled crypto venue
/// (`CRYPTO_VENUES`). Unset/empty = crypto disabled, so equities-only
/// deployments (today's default) are unaffected.
fn spawn_crypto_venues(
    registry: &Arc<Registry>,
    board: &Arc<Board>,
    crypto_config: config::CryptoConfig,
) {
    if crypto_config.venues.is_empty() {
        board.record(FeedStatus::disarmed(
            name::CRYPTO_VENUES,
            kind::CRYPTO_QUOTES,
            reason::FLAG_OFF,
            Some(flag::CRYPTO_VENUES),
        ));
        tracing::info!("CRYPTO_VENUES unset/empty; crypto feed disabled");
        return;
    }

    for venue in crypto_config.venues {
        let Some((spec, _default_url)) = crypto::lookup(&venue.name) else {
            // The raw entry is never reported: it could be a URL.
            board.record(FeedStatus::disarmed(
                name::UNKNOWN_VENUE,
                kind::CRYPTO_QUOTES,
                reason::UNKNOWN_VENUE,
                Some(flag::CRYPTO_VENUES),
            ));
            tracing::warn!(venue = %venue.name, "unrecognized CRYPTO_VENUES entry; skipping");
            continue;
        };
        // A recognised venue's name is one of the fixed vocabulary.
        let venue_name = spec_name(&venue.name);
        let ids = config::instruments_for(registry, AssetClass::Crypto, &venue.name);
        if ids.is_empty() {
            board.record(FeedStatus::disarmed(
                venue_name,
                kind::CRYPTO_QUOTES,
                reason::NO_INSTRUMENTS,
                Some(flag::CRYPTO_VENUES),
            ));
            tracing::warn!(venue = %venue.name, "no registry instruments for this venue; not started");
            continue;
        }
        let symbols = config::crypto_symbols(registry, &venue.name);
        let producer = match Producer::connect(&crypto_config.brokers) {
            Ok(p) => p,
            Err(err) => {
                board.record(FeedStatus::disarmed(
                    venue_name,
                    kind::CRYPTO_QUOTES,
                    reason::BUS_CLIENT_INVALID,
                    Some(flag::KAFKA_BROKERS),
                ));
                tracing::error!(venue = %venue.name, error = %err, "connect kafka producer failed; crypto venue skipped");
                continue;
            }
        };
        let row = board.record(FeedStatus::armed(venue_name, kind::CRYPTO_QUOTES, ids));
        let guard = ExitGuard::new(board.clone(), row);
        let registry = registry.clone();
        let ws_url = venue.ws_url;
        tokio::spawn(async move {
            let _guard = guard;
            crypto::run_venue(spec, ws_url, symbols, registry, producer).await;
        });
    }
}

/// The report's name for a venue `crypto::lookup` recognised.
fn spec_name(venue: &str) -> &'static str {
    match venue {
        "coinbase" => name::COINBASE,
        "kraken" => name::KRAKEN,
        "binance" => name::BINANCE,
        _ => name::UNKNOWN_VENUE,
    }
}

/// Spawn the Alpaca crypto market-data feed when enabled (`ALPACA_CRYPTO_ENABLED`)
/// and credentialed. Disabled by default so an operator stop survives a restart
/// (LESSONS §2); enabled-but-uncredentialed is logged and skipped, not a crash.
fn spawn_crypto_trades(registry: &Arc<Registry>, board: &Arc<Board>) -> Option<ready::Pending> {
    match config::CryptoTradesConfig::from_env() {
        Ok(Some(config)) => {
            let row = board.record(FeedStatus::armed(
                name::ALPACA_CRYPTO_TRADES,
                kind::CRYPTO_TRADES,
                config::instruments_for(registry, AssetClass::Crypto, "alpaca"),
            ));
            let guard = ExitGuard::new(board.clone(), row);
            let registry = registry.clone();
            let (subscribed, waiting) = ready::pair(name::ALPACA_CRYPTO_TRADES);
            tokio::spawn(async move {
                let mut guard = guard;
                if let Err(err) = crypto_trades::run(config, registry, Some(subscribed)).await {
                    guard.failed();
                    tracing::error!(error = %err, "crypto trades feed task exited");
                }
            });
            Some(waiting)
        }
        Ok(None) => {
            board.record(FeedStatus::disarmed(
                name::ALPACA_CRYPTO_TRADES,
                kind::CRYPTO_TRADES,
                reason::FLAG_OFF,
                Some(flag::ALPACA_CRYPTO_ENABLED),
            ));
            tracing::info!("ALPACA_CRYPTO_ENABLED off; crypto trades feed disabled");
            None
        }
        Err(disarm) => {
            board.record(FeedStatus::disarmed(
                name::ALPACA_CRYPTO_TRADES,
                kind::CRYPTO_TRADES,
                disarm.reason,
                Some(disarm.flag),
            ));
            tracing::warn!(%disarm, "crypto trades feed enabled but credentials absent; disabled");
            None
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `F-15`: DATA_SOURCE governs the Alpaca market-data sockets, not the
    /// broker's order-update stream (the order path needs it) and not the
    /// public crypto venues.
    #[test]
    fn data_source_governs_alpaca_market_data_and_not_the_order_stream() {
        let names: Vec<&str> = ALPACA_MARKET_DATA_FEEDS.iter().map(|(n, _)| *n).collect();
        assert_eq!(names, [name::ALPACA_EQUITIES, name::ALPACA_CRYPTO_TRADES]);
        assert!(!names.contains(&name::ALPACA_TRADE_UPDATES));
        assert!(!names.contains(&name::CRYPTO_VENUES));
    }

    fn venues(names: &[&str]) -> config::CryptoConfig {
        config::CryptoConfig {
            brokers: "localhost:9092".into(),
            venues: names
                .iter()
                .map(|n| config::CryptoVenueConfig {
                    name: n.to_string(),
                    ws_url: String::new(),
                })
                .collect(),
        }
    }

    #[test]
    fn no_venues_is_one_flag_off_row() {
        let board = Board::new(1);
        let registry = Arc::new(Registry::load_default().unwrap());
        spawn_crypto_venues(&registry, &board, venues(&[]));
        let feeds = board.snapshot(2).feeds;
        assert_eq!(feeds.len(), 1);
        assert_eq!(feeds[0].name, name::CRYPTO_VENUES);
        assert_eq!(feeds[0].disarmed_reason.as_deref(), Some(reason::FLAG_OFF));
        assert_eq!(feeds[0].flag.as_deref(), Some(flag::CRYPTO_VENUES));
    }

    /// A URL typed where a venue name belongs is reported by role, never
    /// echoed.
    #[test]
    fn an_unknown_venue_is_reported_without_its_text() {
        let board = Board::new(1);
        let registry = Arc::new(Registry::load_default().unwrap());
        spawn_crypto_venues(&registry, &board, venues(&["wss://x.example/feed"]));
        let json = serde_json::to_string(&board.snapshot(2)).unwrap();
        assert!(json.contains("\"unknown_venue\""), "{json}");
        assert!(
            !json.contains("wss://") && !json.contains("example"),
            "{json}"
        );
    }

    #[test]
    fn a_venue_with_no_registry_instruments_is_not_started() {
        let board = Board::new(1);
        let registry = Arc::new(
            Registry::from_yaml(
                "instruments:\n  - id: AAPL.US\n    asset_class: us_equity\n    venues:\n      alpaca: { symbol: AAPL }\n",
            )
            .unwrap(),
        );
        spawn_crypto_venues(&registry, &board, venues(&["coinbase"]));
        let f = &board.snapshot(2).feeds[0];
        assert_eq!(f.name, name::COINBASE);
        assert!(!f.armed && !f.running);
        assert_eq!(f.disarmed_reason.as_deref(), Some(reason::NO_INSTRUMENTS));
    }
}
