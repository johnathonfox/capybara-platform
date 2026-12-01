//! Feed-handler configuration, read from the environment. Credentials never
//! live in code or manifests (CLAUDE.md) — Alpaca keys come from env only, and
//! their absence is a soft state (the service still boots health-only), not a
//! hard failure.

use contracts::feeds::{flag, reason};
use contracts::registry::{AssetClass, Registry};

/// Why boot did not arm a feed, and the setting that decided it: what
/// `GET /feeds` reports (gap #56). Fixed vocabulary from `contracts::feeds`;
/// never the setting's value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Disarm {
    pub reason: &'static str,
    pub flag: &'static str,
}

impl std::fmt::Display for Disarm {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{} ({})", self.reason, self.flag)
    }
}

const fn disarm(reason: &'static str, flag: &'static str) -> Disarm {
    Disarm { reason, flag }
}

/// The venue key equities resolve against in the instrument registry.
const VENUE: &str = "alpaca";

/// What this environment's market data comes from (`DATA_SOURCE`, BACKLOG
/// `F-15`). Read once, at boot, and nowhere else, so every vendor socket
/// agrees on it (`docs/superpowers/specs/2026-09-30-one-vendor-connection-per-account-design.md`).
///
/// An Alpaca account allows two concurrent market-data connections, and a
/// third is refused while the incumbent stays connected, so an environment
/// that opens one by accident starves another silently. The label used to be
/// set in every overlay and read by nothing (`local` declared `replay` while
/// holding a live SIP socket). Credentials cannot be the gate: a laptop that
/// runs `tools/promote` has them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DataSource {
    /// Vendor sockets on live credentials.
    Live,
    /// Vendor sockets on paper credentials.
    LivePaper,
    /// No Alpaca market-data socket: bars come from a capture.
    Replay,
    /// No Alpaca market-data socket: CI's golden fixtures.
    GoldenReplay,
    /// No market data at all.
    None,
}

impl DataSource {
    /// Parse `DATA_SOURCE`. Unset or unknown is an error, which stops the
    /// service at boot: guessing would open, or withhold, the account's
    /// scarce sockets on a typo.
    pub fn parse(raw: Option<&str>) -> anyhow::Result<Self> {
        match raw.map(str::trim) {
            Some("live") => Ok(Self::Live),
            Some("live_paper") => Ok(Self::LivePaper),
            Some("replay") => Ok(Self::Replay),
            Some("golden_replay") => Ok(Self::GoldenReplay),
            Some("none") => Ok(Self::None),
            Some(other) => anyhow::bail!(
                "DATA_SOURCE={other:?} is not one of live, live_paper, replay, golden_replay, none"
            ),
            None => anyhow::bail!(
                "DATA_SOURCE is not set; set it to one of live, live_paper, replay, \
                 golden_replay, none (every overlay does)"
            ),
        }
    }

    pub fn from_env() -> anyhow::Result<Self> {
        Self::parse(std::env::var("DATA_SOURCE").ok().as_deref())
    }

    /// Whether this environment may open an Alpaca market-data socket (the
    /// ones that spend the account's connection slots). Only a live label
    /// may, whatever flags or credentials are present. The public crypto
    /// venues are `CRYPTO_VENUES`'s alone.
    pub fn opens_alpaca_market_data(self) -> bool {
        matches!(self, Self::Live | Self::LivePaper)
    }
}

/// Which Alpaca equities feed the stream and its REST backfill read
/// (`ALPACA_DATA_FEED`). It decides the `Source` every produced trade — and so
/// every bar built from it — is filed under.
///
/// That label used to be `ALPACA_SIP` whatever the feed (#89). The default
/// feed is IEX, one exchange with no bars before 08:00 or after 17:00 ET,
/// while `tools/backfill` writes real SIP minutes under the same label, so
/// nothing in `md_bars_1m` could tell a backtest's tape from a live bot's.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EquityFeed {
    Iex,
    Sip,
    /// SIP delayed 15 minutes: the same tape as `Sip`, late.
    DelayedSip,
}

impl EquityFeed {
    /// Parse `ALPACA_DATA_FEED`. An unknown feed is an error rather than a
    /// guess: stamping a tape we cannot name is the defect this type exists to
    /// remove.
    pub fn parse(feed: &str) -> anyhow::Result<Self> {
        match feed {
            "iex" => Ok(Self::Iex),
            "sip" => Ok(Self::Sip),
            "delayed_sip" => Ok(Self::DelayedSip),
            other => anyhow::bail!(
                "ALPACA_DATA_FEED={other:?} is not a supported equities feed (iex, sip, delayed_sip)"
            ),
        }
    }

    /// The websocket path segment, e.g. `v2/iex`.
    pub fn path(self) -> &'static str {
        match self {
            Self::Iex => "iex",
            Self::Sip => "sip",
            Self::DelayedSip => "delayed_sip",
        }
    }

    /// The `market.v1.Source` stamped on every trade from this feed.
    pub fn source(self) -> contracts::proto::market::Source {
        use contracts::proto::market::Source;
        match self {
            Self::Iex => Source::AlpacaIex,
            Self::Sip | Self::DelayedSip => Source::AlpacaSip,
        }
    }

    /// The REST `feed` parameter, so a backfilled gap comes from the same tape
    /// as the stream it fills rather than from Alpaca's per-plan default.
    pub fn data_feed(self) -> alpaca_rs_client::data::enums::DataFeed {
        use alpaca_rs_client::data::enums::DataFeed;
        match self {
            Self::Iex => DataFeed::Iex,
            Self::Sip => DataFeed::Sip,
            Self::DelayedSip => DataFeed::DelayedSip,
        }
    }
}

/// Alpaca market-data stream connection settings.
pub struct FeedConfig {
    /// Websocket URL. Defaults to the free IEX feed (phase 1 starts there).
    /// An `ALPACA_STREAM_URL` override must point at the same feed as
    /// `ALPACA_DATA_FEED`; `feed` is what labels the data.
    pub ws_url: String,
    /// The equities feed, which also names the `Source` of every trade.
    pub feed: EquityFeed,
    pub api_key: String,
    pub api_secret: String,
    /// Redpanda/Kafka bootstrap servers for the produced trades.
    pub brokers: String,
    /// Raw-payload capture: if set (`CAPTURE_PATH`), every vendor text frame
    /// is teed to this NDJSON file before decoding. Unset = capture disabled.
    pub capture_path: Option<String>,
    /// Base URL for Alpaca's REST market-data API, used by the disconnect-
    /// window backfill (`ALPACA_DATA_REST_URL`).
    pub rest_base_url: String,
    /// Minimum interval between outbound REST backfill calls
    /// (`REST_MIN_INTERVAL_MS`; LESSONS §4 — pace client-side, paper ≈
    /// 200 req/min ≈ 300ms).
    pub rest_min_interval_ms: u64,
    /// REST backfill is opt-in (`BACKFILL_ENABLED`, default `false`) — it's
    /// implicitly disabled anyway whenever Alpaca credentials are absent,
    /// since `FeedConfig::from_env` itself fails in that case.
    pub backfill_enabled: bool,
}

impl FeedConfig {
    /// Load from env. Errors if the Alpaca credentials are absent, which the
    /// caller treats as "run health-only" rather than crashing the pod. Var
    /// names follow the project convention (`ALPACA_*`), not the alpaca-py
    /// `APCA_*` defaults.
    pub fn from_env() -> Result<Self, Disarm> {
        Self::resolve(
            &common::config::env_or("ALPACA_DATA_FEED", "iex"),
            std::env::var("ALPACA_KEY_ID").ok(),
            std::env::var("ALPACA_SECRET_KEY").ok(),
        )
    }

    /// The arming decision given the deciding values, in today's order: the
    /// feed first, then the key, then the secret, each naming its own flag.
    /// An empty credential is accepted, as it always was (the vendor refuses
    /// it at connect).
    pub fn resolve(
        feed_env: &str,
        api_key: Option<String>,
        api_secret: Option<String>,
    ) -> Result<Self, Disarm> {
        // Feed segment: "iex" (free, phase-1 default), "sip" or "delayed_sip".
        // A full ALPACA_STREAM_URL, if set, overrides the derived URL.
        let feed = EquityFeed::parse(feed_env)
            .map_err(|_| disarm(reason::CONFIG_INVALID, flag::ALPACA_DATA_FEED))?;
        let api_key = api_key.ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_KEY_ID))?;
        let api_secret =
            api_secret.ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_SECRET_KEY))?;
        Ok(Self {
            ws_url: common::config::env_or(
                "ALPACA_STREAM_URL",
                &format!("wss://stream.data.alpaca.markets/v2/{}", feed.path()),
            ),
            feed,
            api_key,
            api_secret,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            capture_path: std::env::var("CAPTURE_PATH").ok(),
            rest_base_url: common::config::env_or(
                "ALPACA_DATA_REST_URL",
                "https://data.alpaca.markets",
            ),
            rest_min_interval_ms: common::config::env_parse("REST_MIN_INTERVAL_MS", 300u64),
            backfill_enabled: common::config::env_parse("BACKFILL_ENABLED", false),
        })
    }
}

/// Alpaca trading `/stream` (order-update ingestion, sub-project A) settings.
/// This is a read-only vendor socket that publishes normalized broker order
/// updates onto `broker.order_updates.v1`; order *submission* is a separate
/// write path (core-api, sub-project D).
pub struct BrokerStreamConfig {
    /// Trading-stream websocket URL. Paper default
    /// `wss://paper-api.alpaca.markets/stream`.
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    /// Redpanda/Kafka bootstrap servers for the produced updates.
    pub brokers: String,
    /// Raw-payload capture: if set (`CAPTURE_PATH`), every vendor text frame is
    /// teed to this NDJSON file (tagged `source = "alpaca_orders"`) before
    /// decoding. Unset = capture disabled. Shared format with the equities feed.
    pub capture_path: Option<String>,
}

impl BrokerStreamConfig {
    /// Load from env, gated on `BROKER_STREAM_ENABLED` (default **false**) so an
    /// operator stop survives a restart (LESSONS §2 / CLAUDE.md §7). Returns:
    /// - `Ok(None)` when disabled — the caller boots without the broker feed.
    /// - `Err` when enabled but the Alpaca credentials are absent — a
    ///   misconfiguration the caller logs, then boots without the feed.
    /// - `Ok(Some(_))` when enabled and credentialed.
    pub fn from_env() -> Result<Option<Self>, Disarm> {
        Self::resolve(
            common::config::env_parse("BROKER_STREAM_ENABLED", false),
            std::env::var("ALPACA_KEY_ID").ok(),
            std::env::var("ALPACA_SECRET_KEY").ok(),
        )
    }

    /// `Ok(None)`: the flag is off. An empty credential is accepted, as it
    /// always was.
    pub fn resolve(
        enabled: bool,
        api_key: Option<String>,
        api_secret: Option<String>,
    ) -> Result<Option<Self>, Disarm> {
        if !enabled {
            return Ok(None);
        }
        let api_key = api_key.ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_KEY_ID))?;
        let api_secret =
            api_secret.ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_SECRET_KEY))?;
        Ok(Some(Self {
            ws_url: common::config::env_or(
                "ALPACA_TRADING_STREAM_URL",
                "wss://paper-api.alpaca.markets/stream",
            ),
            api_key,
            api_secret,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            capture_path: std::env::var("CAPTURE_PATH").ok(),
        }))
    }
}

/// Alpaca crypto market-data stream settings. Separate socket/endpoint from
/// the equity feed (SIP/IEX is an equities-only distinction); reuses the same
/// Alpaca credentials. Gated by `ALPACA_CRYPTO_ENABLED` (default false).
pub struct CryptoTradesConfig {
    pub ws_url: String,
    pub api_key: String,
    pub api_secret: String,
    pub brokers: String,
    pub capture_path: Option<String>,
}

impl CryptoTradesConfig {
    pub fn from_env() -> Result<Option<Self>, Disarm> {
        Self::resolve(
            common::config::env_parse("ALPACA_CRYPTO_ENABLED", false),
            std::env::var("ALPACA_KEY_ID").ok(),
            std::env::var("ALPACA_SECRET_KEY").ok(),
        )
    }

    /// Pure resolution given already-read env values — no `std::env`, so the
    /// gate/credential logic is hermetically testable.
    pub fn resolve(
        enabled: bool,
        api_key: Option<String>,
        api_secret: Option<String>,
    ) -> Result<Option<Self>, Disarm> {
        if !enabled {
            return Ok(None);
        }
        let api_key = api_key
            .filter(|k| !k.is_empty())
            .ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_KEY_ID))?;
        let api_secret = api_secret
            .filter(|s| !s.is_empty())
            .ok_or(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_SECRET_KEY))?;
        Ok(Some(Self {
            ws_url: common::config::env_or(
                "ALPACA_CRYPTO_STREAM_URL",
                "wss://stream.data.alpaca.markets/v1beta3/crypto/us",
            ),
            api_key,
            api_secret,
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            capture_path: std::env::var("CAPTURE_PATH").ok(),
        }))
    }
}

/// The equity venue symbols to demand from Alpaca: every `us_equity`
/// instrument's `alpaca` venue symbol, in registry order. This is the full
/// demanded set that must be re-subscribed after every reconnect (LESSONS §2).
pub fn demanded_symbols(registry: &Registry) -> Vec<String> {
    registry
        .iter()
        .filter(|inst| inst.asset_class == AssetClass::UsEquity)
        .filter_map(|inst| inst.venues.get(VENUE).map(|v| v.symbol.clone()))
        .collect()
}

/// The crypto venue symbols to demand from `venue` (e.g. `"coinbase"`): every
/// `crypto` instrument's symbol for that venue, in registry order. Mirrors
/// `demanded_symbols` above, but scoped to crypto and parameterized per venue
/// since each crypto venue websocket is a separate task (`crypto::run_venue`).
pub fn crypto_symbols(registry: &Registry, venue: &str) -> Vec<String> {
    registry
        .iter()
        .filter(|inst| inst.asset_class == AssetClass::Crypto)
        .filter_map(|inst| inst.venues.get(venue).map(|v| v.symbol.clone()))
        .collect()
}

/// The registry ids of every `class` instrument with a `venue` symbol: what
/// a feed on that venue carries, as `GET /feeds` lists it.
pub fn instruments_for(registry: &Registry, class: AssetClass, venue: &str) -> Vec<String> {
    registry
        .iter()
        .filter(|inst| inst.asset_class == class && inst.venues.contains_key(venue))
        .map(|inst| inst.id.clone())
        .collect()
}

/// Crypto venue feed configuration, read independently of the Alpaca
/// credentials above: public crypto market-data websockets need no auth, so
/// `CRYPTO_VENUES` works even when Alpaca equities credentials are absent.
pub struct CryptoConfig {
    pub brokers: String,
    /// One entry per name in `CRYPTO_VENUES`. Unset/empty env var = no
    /// entries = crypto disabled, leaving equities-only behavior unchanged.
    pub venues: Vec<CryptoVenueConfig>,
}

pub struct CryptoVenueConfig {
    pub name: String,
    pub ws_url: String,
}

impl CryptoConfig {
    pub fn from_env() -> Self {
        let raw = common::config::env_or("CRYPTO_VENUES", "");
        let venues = split_venue_names(&raw)
            .into_iter()
            .map(|name| {
                let ws_url = venue_ws_url(&name);
                CryptoVenueConfig { name, ws_url }
            })
            .collect();
        Self {
            brokers: common::config::env_or("KAFKA_BROKERS", "localhost:9092"),
            venues,
        }
    }
}

/// Parse the comma-separated `CRYPTO_VENUES` value, trimming whitespace and
/// dropping blank entries (so a trailing comma or extra spaces don't produce
/// a spurious empty venue name).
fn split_venue_names(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

/// The websocket URL for a named venue: `<VENUE>_WS_URL` env override, else
/// the venue's documented default. An unrecognized name falls back to itself
/// (empty string via `crypto::lookup` returning `None`) — the caller
/// (`main.rs`) logs and skips venues `crypto::lookup` doesn't recognize.
fn venue_ws_url(name: &str) -> String {
    match name {
        "coinbase" => {
            common::config::env_or("COINBASE_WS_URL", crate::crypto::COINBASE_DEFAULT_URL)
        }
        "kraken" => common::config::env_or("KRAKEN_WS_URL", crate::crypto::KRAKEN_DEFAULT_URL),
        "binance" => common::config::env_or("BINANCE_WS_URL", crate::crypto::BINANCE_DEFAULT_URL),
        other => other.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `F-15`: only a live label opens an Alpaca market-data socket; unset
    /// and unknown are errors, never a default.
    #[test]
    fn data_source_is_parsed_strictly_and_only_live_labels_open_sockets() {
        for (raw, want, opens) in [
            ("live", DataSource::Live, true),
            ("live_paper", DataSource::LivePaper, true),
            (" live_paper ", DataSource::LivePaper, true),
            ("replay", DataSource::Replay, false),
            ("golden_replay", DataSource::GoldenReplay, false),
            ("none", DataSource::None, false),
        ] {
            let ds = DataSource::parse(Some(raw)).unwrap();
            assert_eq!(ds, want, "{raw}");
            assert_eq!(ds.opens_alpaca_market_data(), opens, "{raw}");
        }
        for bad in [None, Some(""), Some("LIVE"), Some("sip"), Some("paper")] {
            assert!(DataSource::parse(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn each_equity_disarm_names_its_own_flag_in_order() {
        let ok = |s: &str| Some(s.to_string());
        assert_eq!(
            FeedConfig::resolve("ultra", None, None).err(),
            Some(disarm(reason::CONFIG_INVALID, flag::ALPACA_DATA_FEED)),
            "the feed is judged first"
        );
        assert_eq!(
            FeedConfig::resolve("iex", None, ok("s")).err(),
            Some(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_KEY_ID))
        );
        assert_eq!(
            FeedConfig::resolve("sip", ok("k"), None).err(),
            Some(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_SECRET_KEY))
        );
        // An empty credential is accepted, as it always was.
        assert!(FeedConfig::resolve("iex", ok(""), ok("")).is_ok());
    }

    #[test]
    fn broker_and_crypto_flags_off_are_not_errors() {
        assert!(matches!(
            BrokerStreamConfig::resolve(false, None, None),
            Ok(None)
        ));
        assert_eq!(
            BrokerStreamConfig::resolve(true, None, None).err(),
            Some(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_KEY_ID))
        );
        assert!(matches!(
            BrokerStreamConfig::resolve(true, Some(String::new()), Some(String::new())),
            Ok(Some(_))
        ));
        assert_eq!(
            CryptoTradesConfig::resolve(true, Some("k".into()), Some(String::new())).err(),
            Some(disarm(reason::CREDENTIALS_ABSENT, flag::ALPACA_SECRET_KEY))
        );
    }

    #[test]
    fn instruments_for_lists_registry_ids_by_class_and_venue() {
        let r = Registry::load_default().unwrap();
        let eq = instruments_for(&r, AssetClass::UsEquity, "alpaca");
        assert!(eq.contains(&"AAPL.US".to_string()), "{eq:?}");
        assert!(eq.iter().all(|id| id.ends_with(".US")), "{eq:?}");
        let cb = instruments_for(&r, AssetClass::Crypto, "coinbase");
        assert!(cb.iter().all(|id| id.ends_with(".X")), "{cb:?}");
        assert!(instruments_for(&r, AssetClass::Crypto, "nowhere").is_empty());
    }

    #[test]
    fn equity_feed_names_its_own_source() {
        use contracts::proto::market::Source;
        assert_eq!(
            EquityFeed::parse("iex").unwrap().source(),
            Source::AlpacaIex
        );
        assert_eq!(
            EquityFeed::parse("sip").unwrap().source(),
            Source::AlpacaSip
        );
        assert_eq!(
            EquityFeed::parse("delayed_sip").unwrap().source(),
            Source::AlpacaSip
        );
        for feed in ["iex", "sip", "delayed_sip"] {
            assert_eq!(EquityFeed::parse(feed).unwrap().path(), feed);
        }
    }

    #[test]
    fn unknown_equity_feed_is_refused_not_guessed() {
        let err = EquityFeed::parse("IEX").unwrap_err().to_string();
        assert!(err.contains("ALPACA_DATA_FEED"), "{err}");
        assert!(EquityFeed::parse("boats").is_err());
    }

    #[test]
    fn demands_only_equity_alpaca_symbols() {
        let registry = Registry::load_default().unwrap();
        let mut symbols = demanded_symbols(&registry);
        symbols.sort();
        // AAPL + MSFT + SOXL + SOXS + SPY are the us_equity instruments;
        // BTC/ETH are crypto, excluded.
        //
        // This list is derived from the registry, so ADDING AN INSTRUMENT
        // SUBSCRIBES THE LIVE FEED TO IT — SOXS arrived here purely because a
        // strategy brief needed it, and the equity stream picked it up with no
        // separate decision. That coupling is intended (one registry, one
        // truth) but it is not obvious, which is why this test names every
        // symbol rather than counting them.
        assert_eq!(
            symbols,
            vec![
                "AAPL".to_string(),
                "MSFT".to_string(),
                "SOXL".to_string(),
                "SOXS".to_string(),
                "SOXX".to_string(), // the index watch's chart, 2026-12-01
                "SPY".to_string()
            ]
        );
    }

    #[test]
    fn crypto_symbols_resolve_coinbase_venue() {
        let registry = Registry::load_default().unwrap();
        let mut symbols = crypto_symbols(&registry, "coinbase");
        symbols.sort();
        assert_eq!(symbols, vec!["BTC-USD".to_string(), "ETH-USD".to_string()]);
    }

    /// Kraken v2 spells bitcoin `BTC/USD`. This test used to be named
    /// `..._includes_xbt_usd` and assert `XBT/USD` — the classic v1 spelling,
    /// which the v2 socket rejects outright with "Currency pair not supported"
    /// (live capture 2026-08-11). It was the third place that value was
    /// asserted, alongside the registry entry and marketdata::kraken's
    /// fixture; all three agreed with each other and none with Kraken, so the
    /// suite stayed green while BTC-USD.X never subscribed on the venue at all.
    #[test]
    fn crypto_symbols_kraken_venue_uses_the_v2_btc_spelling() {
        let registry = Registry::load_default().unwrap();
        let symbols = crypto_symbols(&registry, "kraken");
        assert!(symbols.contains(&"BTC/USD".to_string()));
        assert!(symbols.contains(&"ETH/USD".to_string()));
        assert!(
            !symbols.contains(&"XBT/USD".to_string()),
            "XBT/USD is the v1 spelling and is rejected by Kraken v2"
        );
    }

    #[test]
    fn crypto_symbols_resolve_binance_venue() {
        let registry = Registry::load_default().unwrap();
        let mut symbols = crypto_symbols(&registry, "binance");
        symbols.sort();
        assert_eq!(symbols, vec!["BTCUSDT".to_string(), "ETHUSDT".to_string()]);
    }

    #[test]
    fn crypto_symbols_excludes_equities_even_on_a_shared_venue_key() {
        let registry = Registry::load_default().unwrap();
        // Both AAPL.US (us_equity) and BTC-USD.X (crypto) list an "alpaca"
        // venue entry — the asset-class filter must keep AAPL/SPY out even
        // though they share the venue key with the crypto instruments.
        let mut symbols = crypto_symbols(&registry, "alpaca");
        symbols.sort();
        assert_eq!(symbols, vec!["BTC/USD".to_string(), "ETH/USD".to_string()]);
    }

    #[test]
    fn crypto_symbols_unknown_venue_is_empty() {
        let registry = Registry::load_default().unwrap();
        assert!(crypto_symbols(&registry, "bogus_venue").is_empty());
    }

    #[test]
    fn split_venue_names_empty_string_yields_no_venues() {
        assert_eq!(split_venue_names(""), Vec::<String>::new());
    }

    #[test]
    fn split_venue_names_trims_and_drops_blank_entries() {
        assert_eq!(
            split_venue_names(" coinbase, kraken ,,binance "),
            vec![
                "coinbase".to_string(),
                "kraken".to_string(),
                "binance".to_string()
            ]
        );
    }

    #[test]
    fn venue_ws_url_falls_back_to_documented_defaults() {
        assert_eq!(
            venue_ws_url("coinbase"),
            crate::crypto::COINBASE_DEFAULT_URL
        );
        assert_eq!(venue_ws_url("kraken"), crate::crypto::KRAKEN_DEFAULT_URL);
        assert_eq!(venue_ws_url("binance"), crate::crypto::BINANCE_DEFAULT_URL);
    }

    #[test]
    fn crypto_trades_config_disabled_by_default() {
        // ALPACA_CRYPTO_ENABLED unset => None, regardless of creds. Pure parse of
        // an explicitly-passed flag keeps this hermetic (no std::env mutation).
        assert!(
            CryptoTradesConfig::resolve(false, Some("k".into()), Some("s".into()))
                .unwrap()
                .is_none()
        );
    }

    #[test]
    fn crypto_trades_config_enabled_and_credentialed_yields_some_with_crypto_url() {
        let cfg = CryptoTradesConfig::resolve(true, Some("k".into()), Some("s".into()))
            .unwrap()
            .expect("enabled + credentialed => Some");
        assert_eq!(
            cfg.ws_url,
            "wss://stream.data.alpaca.markets/v1beta3/crypto/us"
        );
        assert_eq!(cfg.api_key, "k");
    }

    #[test]
    fn crypto_trades_config_enabled_without_creds_is_err() {
        assert!(CryptoTradesConfig::resolve(true, None, Some("s".into())).is_err());
    }
}
