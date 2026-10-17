//! `GET /feeds` (gap #56): what feed-handlers armed at boot, and whether each
//! task is still alive. Hand-written like `ws`, so this is the only
//! definition: changes are additive-only (CLAUDE.md principle #3). Serde only
//! and WASM-safe; unknown fields decode, and every optional field defaults.
//!
//! Configuration facts only: never a URL, host or credential value. "Armed"
//! means configured and the task is alive, not that the vendor accepted the
//! socket (connection state is a later slice).

use serde::{Deserialize, Serialize};

/// Distinct fresh venues `marketdata::crypto_mid` needs for a mid (pinned by
/// a test there).
pub const MID_QUORUM: usize = 2;
/// Venues whose quotes are not a USD touch (pinned by a test in the
/// gateway's ingest): they count toward the mid quorum, never the touch.
pub const NON_USD_TOUCH_VENUES: &[&str] = &["binance"];

pub mod name {
    pub const ALPACA_EQUITIES: &str = "alpaca_equities";
    pub const ALPACA_TRADE_UPDATES: &str = "alpaca_trade_updates";
    pub const ALPACA_CRYPTO_TRADES: &str = "alpaca_crypto_trades";
    pub const CRYPTO_VENUES: &str = "crypto_venues";
    pub const COINBASE: &str = "coinbase";
    pub const KRAKEN: &str = "kraken";
    pub const BINANCE: &str = "binance";
    pub const UNKNOWN_VENUE: &str = "unknown_venue";
}

pub mod kind {
    pub const EQUITY_TRADES: &str = "equity_trades";
    pub const CRYPTO_TRADES: &str = "crypto_trades";
    pub const CRYPTO_QUOTES: &str = "crypto_quotes";
    pub const BROKER_ORDER_UPDATES: &str = "broker_order_updates";
}

pub mod exit {
    pub const RETURNED: &str = "returned";
    pub const FAILED: &str = "failed";
    pub const PANICKED: &str = "panicked";
}

pub mod reason {
    pub const FLAG_OFF: &str = "flag_off";
    pub const CREDENTIALS_ABSENT: &str = "credentials_absent";
    pub const CONFIG_INVALID: &str = "config_invalid";
    pub const UNKNOWN_VENUE: &str = "unknown_venue";
    pub const NO_INSTRUMENTS: &str = "no_instruments";
    pub const BUS_CLIENT_INVALID: &str = "bus_client_invalid";
    /// `DATA_SOURCE` is not `live` or `live_paper`: this environment replays
    /// or runs without market data, so no Alpaca market-data socket is opened
    /// (`F-15`).
    pub const DATA_SOURCE: &str = "data_source";
}

pub mod flag {
    pub const ALPACA_DATA_FEED: &str = "ALPACA_DATA_FEED";
    pub const ALPACA_KEY_ID: &str = "ALPACA_KEY_ID";
    pub const ALPACA_SECRET_KEY: &str = "ALPACA_SECRET_KEY";
    pub const BROKER_STREAM_ENABLED: &str = "BROKER_STREAM_ENABLED";
    pub const CRYPTO_VENUES: &str = "CRYPTO_VENUES";
    pub const ALPACA_CRYPTO_ENABLED: &str = "ALPACA_CRYPTO_ENABLED";
    pub const KAFKA_BROKERS: &str = "KAFKA_BROKERS";
    pub const DATA_SOURCE: &str = "DATA_SOURCE";
}

pub mod tape {
    pub const IEX: &str = "iex";
    pub const SIP: &str = "sip";
    pub const DELAYED_SIP: &str = "delayed_sip";
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedsReport {
    pub generated_at_ns: i64,
    pub started_at_ns: i64,
    #[serde(default)]
    pub feeds: Vec<FeedStatus>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct FeedStatus {
    /// [`name`].
    pub name: String,
    /// [`kind`].
    pub kind: String,
    pub armed: bool,
    pub running: bool,
    /// [`exit`]: why a task that was armed is no longer running.
    #[serde(default)]
    pub exit: Option<String>,
    /// [`reason`]: why it was not armed.
    #[serde(default)]
    pub disarmed_reason: Option<String>,
    /// [`flag`]: the setting that decided it.
    #[serde(default)]
    pub flag: Option<String>,
    /// [`tape`], for the equities feed.
    #[serde(default)]
    pub tape: Option<String>,
    /// Registry ids it carries; empty unless armed.
    #[serde(default)]
    pub instrument_ids: Vec<String>,
    /// Followed equities (DECISIONS 23) it carries as well, as `SYM.US` ids:
    /// the equities stream only, as its socket subscribes them now.
    #[serde(default)]
    pub followed_ids: Vec<String>,
}

impl FeedStatus {
    /// An armed, running feed.
    pub fn armed(name: &str, kind: &str, instrument_ids: Vec<String>) -> Self {
        Self {
            name: name.into(),
            kind: kind.into(),
            armed: true,
            running: true,
            exit: None,
            disarmed_reason: None,
            flag: None,
            tape: None,
            instrument_ids,
            followed_ids: Vec::new(),
        }
    }

    /// A feed boot decided not to run.
    pub fn disarmed(name: &str, kind: &str, reason: &str, flag: Option<&str>) -> Self {
        Self {
            name: name.into(),
            kind: kind.into(),
            armed: false,
            running: false,
            exit: None,
            disarmed_reason: Some(reason.into()),
            flag: flag.map(str::to_string),
            tape: None,
            instrument_ids: Vec::new(),
            followed_ids: Vec::new(),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_and_tolerates_unknown_and_missing_fields() {
        let r = FeedsReport {
            generated_at_ns: 2,
            started_at_ns: 1,
            feeds: vec![
                FeedStatus {
                    tape: Some(tape::IEX.into()),
                    ..FeedStatus::armed(
                        name::ALPACA_EQUITIES,
                        kind::EQUITY_TRADES,
                        vec!["AAPL.US".into()],
                    )
                },
                FeedStatus::disarmed(
                    name::CRYPTO_VENUES,
                    kind::CRYPTO_QUOTES,
                    reason::FLAG_OFF,
                    Some(flag::CRYPTO_VENUES),
                ),
            ],
        };
        let json = serde_json::to_string(&r).unwrap();
        assert_eq!(serde_json::from_str::<FeedsReport>(&json).unwrap(), r);
        let minimal: FeedsReport = serde_json::from_str(
            r#"{"generated_at_ns":1,"started_at_ns":1,"later":true,
                "feeds":[{"name":"x","kind":"y","armed":false,"running":false,"new":1}]}"#,
        )
        .unwrap();
        assert_eq!(minimal.feeds[0].instrument_ids, Vec::<String>::new());
        assert_eq!(minimal.feeds[0].exit, None);
    }

    #[test]
    fn the_vocabulary_is_pinned() {
        assert_eq!(name::ALPACA_TRADE_UPDATES, "alpaca_trade_updates");
        assert_eq!(kind::BROKER_ORDER_UPDATES, "broker_order_updates");
        assert_eq!(reason::BUS_CLIENT_INVALID, "bus_client_invalid");
        assert_eq!(flag::ALPACA_CRYPTO_ENABLED, "ALPACA_CRYPTO_ENABLED");
        assert_eq!(tape::DELAYED_SIP, "delayed_sip");
        assert_eq!(exit::PANICKED, "panicked");
        assert_eq!(MID_QUORUM, 2);
        assert_eq!(NON_USD_TOUCH_VENUES, &["binance"]);
    }
}
