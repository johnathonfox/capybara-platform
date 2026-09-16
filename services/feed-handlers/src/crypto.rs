//! Crypto venue websocket feeds: Coinbase, Kraken, Binance public
//! market-data streams -> normalized `Quote`s on `md.quotes.v1`.
//!
//! Public market-data websockets need no auth, so each venue's session is
//! just connect -> send subscribe -> stream — a strict subset of the Alpaca
//! equities handshake in `stream.rs`. The reconnect hardening is shared: a
//! timed handshake, a fresh socket per retry, `Backoff` reset only after a
//! clean connect+subscribe, and full resubscribe on every reconnect.

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use bus::Producer;
use contracts::proto::market::Quote;
use contracts::registry::Registry;
use futures_util::{SinkExt, StreamExt};
use serde::Serialize;
use tokio::net::TcpStream;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{connect_async, MaybeTlsStream, WebSocketStream};
use tracing::{info, warn};

use marketdata::quote_error::QuoteParseError;
use marketdata::{binance, coinbase, kraken};

use crate::backoff::Backoff;
use crate::liveness::{self, Liveness, Probed};

/// Default Coinbase Exchange `ticker` channel websocket URL.
pub const COINBASE_DEFAULT_URL: &str = "wss://ws-feed.exchange.coinbase.com";
/// Default Kraken v2 websocket URL.
pub const KRAKEN_DEFAULT_URL: &str = "wss://ws.kraken.com/v2";
/// Default Binance combined-stream websocket URL.
pub const BINANCE_DEFAULT_URL: &str = "wss://stream.binance.com:9443/ws";

/// How long connect + send-subscribe may take before we give up and back off,
/// mirroring `stream.rs`'s `HANDSHAKE_TIMEOUT`.
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(10);

const M_QUOTES: &str = "feed_crypto_quotes_produced_total";
const M_PARSE_ERR: &str = "feed_crypto_parse_errors_total";
const M_PRODUCE_ERR: &str = "feed_crypto_produce_errors_total";
const M_RECONNECTS: &str = "feed_crypto_reconnects_total";

type Ws = WebSocketStream<MaybeTlsStream<TcpStream>>;
type ParseQuoteFn = fn(&str, &Registry, i64) -> Result<Option<Quote>, QuoteParseError>;
type BuildSubscribeFn = fn(&[String]) -> String;

/// One crypto venue's wiring: the venue name (also its registry venue key
/// and metric label), the subscribe message builder, and the frame decoder.
/// Each parser already stamps the right `Source` on the `Quote`s it emits, so
/// this spec doesn't need to carry one separately.
#[derive(Clone, Copy)]
pub struct VenueSpec {
    pub name: &'static str,
    pub build_subscribe: BuildSubscribeFn,
    pub parse_quote: ParseQuoteFn,
}

pub const COINBASE: VenueSpec = VenueSpec {
    name: "coinbase",
    build_subscribe: coinbase_subscribe,
    parse_quote: coinbase::parse_quote,
};

pub const KRAKEN: VenueSpec = VenueSpec {
    name: "kraken",
    build_subscribe: kraken_subscribe,
    parse_quote: kraken::parse_quote,
};

pub const BINANCE: VenueSpec = VenueSpec {
    name: "binance",
    build_subscribe: binance_subscribe,
    parse_quote: binance::parse_quote,
};

/// Look up a venue's spec and default websocket URL by its `CRYPTO_VENUES`
/// name. `None` for an unrecognized name — the caller logs and skips it.
pub fn lookup(name: &str) -> Option<(VenueSpec, &'static str)> {
    match name {
        "coinbase" => Some((COINBASE, COINBASE_DEFAULT_URL)),
        "kraken" => Some((KRAKEN, KRAKEN_DEFAULT_URL)),
        "binance" => Some((BINANCE, BINANCE_DEFAULT_URL)),
        _ => None,
    }
}

#[derive(Serialize)]
struct CoinbaseSubscribe<'a> {
    #[serde(rename = "type")]
    kind: &'a str,
    product_ids: &'a [String],
    channels: [&'a str; 1],
}

/// `{"type":"subscribe","product_ids":[...],"channels":["ticker"]}`
fn coinbase_subscribe(symbols: &[String]) -> String {
    serde_json::to_string(&CoinbaseSubscribe {
        kind: "subscribe",
        product_ids: symbols,
        channels: ["ticker"],
    })
    .expect("coinbase subscribe serializes")
}

#[derive(Serialize)]
struct KrakenParams<'a> {
    channel: &'a str,
    symbol: &'a [String],
}

#[derive(Serialize)]
struct KrakenSubscribe<'a> {
    method: &'a str,
    params: KrakenParams<'a>,
}

/// `{"method":"subscribe","params":{"channel":"ticker","symbol":[...]}}`
fn kraken_subscribe(symbols: &[String]) -> String {
    serde_json::to_string(&KrakenSubscribe {
        method: "subscribe",
        params: KrakenParams {
            channel: "ticker",
            symbol: symbols,
        },
    })
    .expect("kraken subscribe serializes")
}

#[derive(Serialize)]
struct BinanceSubscribe {
    method: &'static str,
    params: Vec<String>,
    id: u32,
}

/// `{"method":"SUBSCRIBE","params":["btcusdt@bookTicker",...],"id":1}`
fn binance_subscribe(symbols: &[String]) -> String {
    let params = symbols
        .iter()
        .map(|s| format!("{}@bookTicker", s.to_lowercase()))
        .collect();
    serde_json::to_string(&BinanceSubscribe {
        method: "SUBSCRIBE",
        params,
        id: 1,
    })
    .expect("binance subscribe serializes")
}

/// Run one crypto venue forever: reconnect-with-backoff around a single
/// connected session. `symbols` is this venue's full demanded set (venue
/// symbols, e.g. Coinbase `BTC-USD`), re-subscribed after every reconnect. An
/// empty `symbols` (no registry instrument lists this venue) is a no-op.
pub async fn run_venue(
    spec: VenueSpec,
    url: String,
    symbols: Vec<String>,
    registry: Arc<Registry>,
    producer: Producer,
) {
    describe_metrics();
    liveness::describe_metrics();
    let liveness = Liveness::from_env();
    if symbols.is_empty() {
        warn!(
            venue = spec.name,
            "no registry symbols resolve for this venue; nothing to subscribe"
        );
        return;
    }
    info!(venue = spec.name, symbol_count = symbols.len(), url = %url, "crypto venue starting");

    let mut backoff = Backoff::new();
    loop {
        match session(
            &spec,
            &url,
            &symbols,
            &registry,
            &producer,
            &mut backoff,
            liveness,
        )
        .await
        {
            Ok(()) => warn!(venue = spec.name, "crypto session ended; reconnecting"),
            Err(err) => {
                warn!(venue = spec.name, error = %err, "crypto session failed; reconnecting")
            }
        }
        metrics::counter!(M_RECONNECTS, "venue" => spec.name).increment(1);
        let delay = backoff.next_delay();
        tokio::time::sleep(delay).await;
    }
}

/// One connected session: connect, send subscribe under a timeout, then
/// stream until the socket drops. A fresh connect every call — the previous
/// socket is dropped before we get here, never reused half-open.
async fn session(
    spec: &VenueSpec,
    url: &str,
    symbols: &[String],
    registry: &Registry,
    producer: &Producer,
    backoff: &mut Backoff,
    liveness: Liveness,
) -> anyhow::Result<()> {
    // Connect AND subscribe under the handshake timeout. The connect used to sit
    // outside it, so a TCP or TLS handshake that black-holed hung the task
    // forever (#108).
    let mut ws = tokio::time::timeout(HANDSHAKE_TIMEOUT, async {
        let (mut ws, _) = connect_async(url).await.context("websocket connect")?;
        let subscribe_msg = (spec.build_subscribe)(symbols);
        ws.send(Message::Text(subscribe_msg))
            .await
            .context("send subscribe")?;
        Ok::<_, anyhow::Error>(ws)
    })
    .await
    .context("connect/subscribe timed out")??;

    // A clean send is this venue's "clean connect" — no auth/ack step to wait
    // on for public market data — so the backoff resets here.
    backoff.reset();
    info!(venue = spec.name, "crypto venue subscribed");

    stream_frames(spec, &mut ws, liveness, registry, producer).await
}

/// A venue socket probes with a websocket Ping, which every RFC 6455 peer must
/// answer with a Pong — a frame, so it satisfies the liveness read (#108).
impl Probed for Ws {
    type Frame = Message;

    async fn next_frame(&mut self) -> anyhow::Result<Option<Message>> {
        self.next().await.transpose().context("read frame")
    }

    async fn probe(&mut self) -> anyhow::Result<()> {
        self.send(Message::Ping(Vec::new()))
            .await
            .context("liveness ping")
    }
}

/// The steady-state read loop: decode each text frame through the venue's
/// parser, produce quotes, answer pings, and return when the server closes
/// so the caller reconnects.
async fn stream_frames(
    spec: &VenueSpec,
    ws: &mut Ws,
    liveness: Liveness,
    registry: &Registry,
    producer: &Producer,
) -> anyhow::Result<()> {
    while let Some(message) = liveness::next_frame(ws, liveness, spec.name).await? {
        match message {
            Message::Text(text) => handle_text(spec, text.as_str(), registry, producer).await,
            // Answer server pings so the venue doesn't drop us as idle.
            Message::Ping(payload) => ws.send(Message::Pong(payload)).await.context("pong")?,
            Message::Close(frame) => {
                warn!(venue = spec.name, ?frame, "venue closed the stream");
                return Ok(());
            }
            _ => {}
        }
    }
    Ok(())
}

/// Decode one text frame through the venue's parser and produce the result.
async fn handle_text(spec: &VenueSpec, text: &str, registry: &Registry, producer: &Producer) {
    match (spec.parse_quote)(text, registry, common::time::now_unix_ns()) {
        Ok(Some(quote)) => match producer.send(&quote).await {
            Ok(()) => metrics::counter!(M_QUOTES, "venue" => spec.name).increment(1),
            Err(err) => {
                warn!(venue = spec.name, error = %err, "produce quote failed");
                metrics::counter!(M_PRODUCE_ERR, "venue" => spec.name).increment(1);
            }
        },
        Ok(None) => {}
        Err(err) => {
            warn!(venue = spec.name, error = %err, "quote parse error");
            metrics::counter!(M_PARSE_ERR, "venue" => spec.name).increment(1);
        }
    }
}

fn describe_metrics() {
    metrics::describe_counter!(
        M_QUOTES,
        "normalized crypto quotes produced to md.quotes.v1"
    );
    metrics::describe_counter!(M_PARSE_ERR, "crypto venue frames that failed to parse");
    metrics::describe_counter!(
        M_PRODUCE_ERR,
        "crypto quotes that failed to produce to the bus"
    );
    metrics::describe_counter!(M_RECONNECTS, "crypto venue reconnect attempts");
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::Value;

    fn symbols(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn coinbase_subscribe_message_shape() {
        let v: Value =
            serde_json::from_str(&coinbase_subscribe(&symbols(&["BTC-USD", "ETH-USD"]))).unwrap();
        assert_eq!(v["type"], "subscribe");
        assert_eq!(v["product_ids"], serde_json::json!(["BTC-USD", "ETH-USD"]));
        assert_eq!(v["channels"], serde_json::json!(["ticker"]));
    }

    #[test]
    fn kraken_subscribe_message_shape() {
        let v: Value = serde_json::from_str(&kraken_subscribe(&symbols(&["XBT/USD"]))).unwrap();
        assert_eq!(v["method"], "subscribe");
        assert_eq!(v["params"]["channel"], "ticker");
        assert_eq!(v["params"]["symbol"], serde_json::json!(["XBT/USD"]));
    }

    #[test]
    fn binance_subscribe_message_shape() {
        let v: Value =
            serde_json::from_str(&binance_subscribe(&symbols(&["BTCUSDT", "ETHUSDT"]))).unwrap();
        assert_eq!(v["method"], "SUBSCRIBE");
        assert_eq!(
            v["params"],
            serde_json::json!(["btcusdt@bookTicker", "ethusdt@bookTicker"])
        );
        assert_eq!(v["id"], 1);
    }

    #[test]
    fn binance_subscribe_lowercases_regardless_of_input_case() {
        let v: Value = serde_json::from_str(&binance_subscribe(&symbols(&["BtcUsdt"]))).unwrap();
        assert_eq!(v["params"], serde_json::json!(["btcusdt@bookTicker"]));
    }

    #[test]
    fn lookup_resolves_known_venues_to_their_default_url() {
        let (spec, url) = lookup("coinbase").unwrap();
        assert_eq!(spec.name, "coinbase");
        assert_eq!(url, COINBASE_DEFAULT_URL);

        let (spec, url) = lookup("kraken").unwrap();
        assert_eq!(spec.name, "kraken");
        assert_eq!(url, KRAKEN_DEFAULT_URL);

        let (spec, url) = lookup("binance").unwrap();
        assert_eq!(spec.name, "binance");
        assert_eq!(url, BINANCE_DEFAULT_URL);
    }

    #[test]
    fn lookup_rejects_unknown_venue_name() {
        assert!(lookup("bogus").is_none());
    }
}
