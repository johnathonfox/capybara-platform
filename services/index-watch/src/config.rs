//! Every knob, from env. Off unless `INDEX_WATCH_ENABLED=true`, which only
//! the paper host's overlay sets (`scripts/check_overlay_policy.py`).

use std::collections::BTreeMap;
use std::time::Duration;

use anyhow::{bail, Context};
use context_sources::alpaca::{AlpacaConfig, Feed};
use context_sources::text::TextLimits;
use rust_decimal::Decimal;

/// Thresholds the detector judges by. Every one is a multiple of the
/// name's own 14-session ATR, so a quiet stock and SOXL are measured alike.
#[derive(Debug, Clone, PartialEq)]
pub struct Thresholds {
    /// A constituent moving this many ATRs inside the window is an event
    /// (`WATCH_MOVE_ATR`, 1.5).
    pub move_atr: Decimal,
    /// The same for the index composite (`WATCH_INDEX_MOVE_ATR`, 1.0): the
    /// whole group moving together. SOXL itself is never judged (operator
    /// 2026-11-30: everything about SOXL comes from the constituents).
    pub index_move_atr: Decimal,
    /// The window a move is measured over (`WATCH_MOVE_WINDOW_MINS`, 30).
    pub window_ns: i64,
    /// A move this many times its threshold pages rather than warns
    /// (`WATCH_SEVERE_MULT`, 2).
    pub severe_mult: Decimal,
    /// Volume running this many times its 20-session pace is an event
    /// (`WATCH_VOLUME_X`, 3).
    pub volume_x: Decimal,
    /// The same name and direction is not reported again inside this
    /// (`WATCH_COOLDOWN_MINS`, 60).
    pub cooldown_ns: i64,
}

/// FINRA's daily short-sale volume file: off-exchange trades only (the
/// TRFs and the ADF), posted by 6:00pm ET on the trade date.
#[derive(Debug, Clone)]
pub struct ShortVolumeConfig {
    /// `WATCH_SHORT_VOLUME_URL`, with `{date}` as YYYYMMDD.
    pub url_template: String,
    /// The New York minute of the day from which today's file is fetched
    /// (`WATCH_SHORT_VOLUME_AFTER_ET`, 18:15 → 1095).
    pub after_minute_et: u32,
    /// How many calendar days back to fill (`WATCH_SHORT_VOLUME_BACKFILL_DAYS`,
    /// 30: about 20 sessions for the average).
    pub backfill_days: i64,
    /// Files fetched in one tick, at most (`WATCH_SHORT_VOLUME_PER_TICK`, 3).
    pub per_tick: usize,
}

/// The constituents' earnings (operator 2026-11-30: earnings first).
#[derive(Debug, Clone)]
pub struct EarningsConfig {
    pub finnhub: context_sources::finnhub::FinnhubConfig,
    /// How often the calendar is read again (`WATCH_EARNINGS_REFRESH_MINS`,
    /// 120): actuals land after a report, estimates move before one.
    pub refresh_mins: i64,
    /// A heads-up notifies the phone only for a name at least this heavy in
    /// the index, percent (`WATCH_EARNINGS_NOTIFY_WEIGHT`, 2).
    pub notify_weight: Decimal,
    /// Fundamentals (W11) read per tick, once a New York day for every
    /// constituent (`WATCH_FUNDAMENTALS_PER_TICK`, 5; 0 turns them off).
    pub fundamentals_per_tick: usize,
    /// Per-stock earnings history (operator 2026-12-16): each constituent's
    /// own calendar (about a month back, every scheduled report ahead) and
    /// its last four quarters' EPS surprises, once a New York day, this many
    /// names a tick (`WATCH_EARNINGS_HISTORY_PER_TICK`, 3; 0 turns it off).
    /// Two Finnhub calls a name.
    pub history_per_tick: usize,
}

#[derive(Debug, Clone)]
pub struct WatchConfig {
    /// The index's constituents (`WATCH_SYMBOLS`, comma-separated).
    pub constituents: Vec<String>,
    /// The funds shown beside them for reference (`WATCH_FUND_SYMBOLS`,
    /// `SOXL`): on the board; their price is never judged and never an
    /// input. Their volume is (operator 2026-11-30: "it's fine to look at
    /// the trading volumes, and shorts").
    pub funds: Vec<String>,
    /// The inverse funds watched for their flows only
    /// (`WATCH_INVERSE_SYMBOLS`, none by default; SOXS on the paper host):
    /// volume and short-sale volume, never price. Never recommended.
    pub inverse: Vec<String>,
    /// Market markers shown on the board for the operator's eyes only
    /// (`WATCH_MARKET_SYMBOLS`, none by default; QQQ and SMH on the paper
    /// host, operator 2026-12-06: "qqq isn't the worst marker and smh"): no
    /// alert, no score, no sweep, no grade. Outside the sessions their last
    /// price comes from Alpaca's overnight feed when that is fresher, so a
    /// Sunday evening shows where they trade before the week opens.
    pub market: Vec<String>,
    /// FINRA's daily short-sale volume (`WATCH_SHORT_VOLUME_ENABLED`).
    pub short_volume: Option<ShortVolumeConfig>,
    /// The constituents' earnings from Finnhub's calendar
    /// (`WATCH_EARNINGS_ENABLED`).
    pub earnings: Option<EarningsConfig>,
    /// Each constituent's index weight, percent (`WATCH_WEIGHTS`,
    /// `SYM:weight,…`): SOXX's holdings, the stand-in for the index's own
    /// (DECISIONS 41), dated by `WATCH_WEIGHTS_AS_OF`. Every constituent
    /// needs one.
    pub weights: BTreeMap<String, Decimal>,
    pub weights_as_of: String,
    pub thresholds: Thresholds,
    /// Gaps outside regular hours (`gaps.rs`).
    pub gaps: crate::gaps::GapConfig,
    /// One tick: snapshots, detection, the board, the desk's scores, a news
    /// poll (`WATCH_TICK_SECS`, 60; a minute from 2026-12-04, operator:
    /// "update the pricing and direction on ticks once per minute").
    pub tick: Duration,
    /// How far back the first news poll reads (`WATCH_NEWS_BACKFILL_MINS`,
    /// 120), and how far each later poll overlaps the last
    /// (`WATCH_NEWS_OVERLAP_MINS`, 15): an article indexed late is still
    /// seen, and core-api deduplicates.
    pub news_backfill_mins: i64,
    pub news_overlap_mins: i64,
    pub core_api_url: String,
    pub service_token: String,
    pub core_timeout: Duration,
    pub alpaca: AlpacaConfig,
    pub desk: Option<DeskConfig>,
}

/// The desk on the watch (DECISIONS 45): scores, the stance and its
/// recommendations to the notification area, and their grading. Off unless
/// `WATCH_DESK_ENABLED=true`.
#[derive(Debug, Clone, PartialEq)]
pub struct DeskConfig {
    /// A direction score at or past this, either way, is a strong read
    /// (`WATCH_DIRECTION_STRONG`, 40).
    pub strong: Decimal,
    /// A new stance must hold this many ticks before it is recommended
    /// (`WATCH_STANCE_PERSIST_TICKS`, 4: four minutes at the one-minute
    /// tick, the hold the rules were registered with at two ticks of two).
    pub persist_ticks: u32,
}

impl WatchConfig {
    pub fn all_symbols(&self) -> Vec<String> {
        let mut v = self.constituents.clone();
        v.extend(self.funds.iter().cloned());
        v.extend(self.inverse.iter().cloned());
        v.extend(self.market.iter().cloned());
        v
    }

    pub fn is_fund(&self, symbol: &str) -> bool {
        self.funds.iter().any(|f| f == symbol)
    }

    /// A name's role on the board: `fund`, `inverse`, `market` or
    /// `constituent`.
    pub fn role(&self, symbol: &str) -> &'static str {
        if self.is_fund(symbol) {
            "fund"
        } else if self.inverse.iter().any(|f| f == symbol) {
            "inverse"
        } else if self.market.iter().any(|f| f == symbol) {
            "market"
        } else {
            "constituent"
        }
    }

    /// `Ok(None)` when the watch is off (the base default).
    pub fn from_env() -> anyhow::Result<Option<Self>> {
        Self::resolve(|k| std::env::var(k).ok())
    }

    pub fn resolve(get: impl Fn(&str) -> Option<String>) -> anyhow::Result<Option<Self>> {
        let get = &get;
        let flag = get("INDEX_WATCH_ENABLED").unwrap_or_default();
        if !flag.trim().eq_ignore_ascii_case("true") {
            return Ok(None);
        }
        let constituents = symbols(get("WATCH_SYMBOLS").as_deref());
        if constituents.is_empty() {
            bail!("INDEX_WATCH_ENABLED=true requires WATCH_SYMBOLS");
        }
        let funds = symbols(Some(get("WATCH_FUND_SYMBOLS").as_deref().unwrap_or("SOXL")));
        let inverse = symbols(get("WATCH_INVERSE_SYMBOLS").as_deref());
        if let Some(both) = inverse
            .iter()
            .find(|s| funds.contains(s) || constituents.contains(s))
        {
            bail!("WATCH_INVERSE_SYMBOLS: {both} is also a fund or a constituent");
        }
        let market = symbols(get("WATCH_MARKET_SYMBOLS").as_deref());
        if let Some(both) = market
            .iter()
            .find(|s| funds.contains(s) || inverse.contains(s) || constituents.contains(s))
        {
            bail!("WATCH_MARKET_SYMBOLS: {both} is also a fund, an inverse fund or a constituent");
        }
        let earnings = if get("WATCH_EARNINGS_ENABLED")
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("true")
        {
            Some(EarningsConfig {
                finnhub: context_sources::finnhub::FinnhubConfig {
                    api_key: secret(get, "FINNHUB_API_KEY")?,
                    base_url: get("FINNHUB_BASE_URL"),
                    // Free tier: 60/min.
                    min_interval: Duration::from_millis(parsed(
                        get,
                        "FINNHUB_MIN_INTERVAL_MS",
                        1_100,
                    )?),
                    text: TextLimits {
                        headline_chars: parsed(get, "IDEA_NEWS_HEADLINE_CHARS", 200)?,
                        summary_chars: parsed(get, "IDEA_NEWS_SUMMARY_CHARS", 600)?,
                    },
                },
                refresh_mins: parsed::<i64>(get, "WATCH_EARNINGS_REFRESH_MINS", 120)?
                    .clamp(15, 24 * 60),
                notify_weight: dec(get, "WATCH_EARNINGS_NOTIFY_WEIGHT", "2")?,
                fundamentals_per_tick: parsed::<usize>(get, "WATCH_FUNDAMENTALS_PER_TICK", 5)?,
                history_per_tick: parsed::<usize>(get, "WATCH_EARNINGS_HISTORY_PER_TICK", 3)?,
            })
        } else {
            None
        };
        let short_volume = if get("WATCH_SHORT_VOLUME_ENABLED")
            .unwrap_or_default()
            .trim()
            .eq_ignore_ascii_case("true")
        {
            let url_template = get("WATCH_SHORT_VOLUME_URL").unwrap_or_else(|| {
                "https://cdn.finra.org/equity/regsho/daily/CNMSshvol{date}.txt".into()
            });
            if !url_template.contains("{date}") {
                bail!("WATCH_SHORT_VOLUME_URL must hold {{date}}");
            }
            let after = get("WATCH_SHORT_VOLUME_AFTER_ET").unwrap_or_else(|| "18:15".into());
            let after_minute_et = after
                .split_once(':')
                .and_then(|(h, m)| {
                    Some(h.trim().parse::<u32>().ok()? * 60 + m.trim().parse::<u32>().ok()?)
                })
                .filter(|m| *m < 24 * 60)
                .ok_or_else(|| {
                    anyhow::anyhow!("WATCH_SHORT_VOLUME_AFTER_ET={after:?}: expected HH:MM")
                })?;
            Some(ShortVolumeConfig {
                url_template,
                after_minute_et,
                backfill_days: parsed::<i64>(get, "WATCH_SHORT_VOLUME_BACKFILL_DAYS", 30)?
                    .clamp(1, 90),
                per_tick: parsed::<usize>(get, "WATCH_SHORT_VOLUME_PER_TICK", 3)?.clamp(1, 10),
            })
        } else {
            None
        };
        let weights = weights(get("WATCH_WEIGHTS").as_deref().unwrap_or(""))?;
        let unweighted: Vec<&String> = constituents
            .iter()
            .filter(|c| !weights.contains_key(*c))
            .collect();
        if !unweighted.is_empty() {
            bail!("WATCH_WEIGHTS has no weight for {unweighted:?}");
        }
        let thresholds = Thresholds {
            move_atr: dec(get, "WATCH_MOVE_ATR", "1.5")?,
            index_move_atr: dec(get, "WATCH_INDEX_MOVE_ATR", "1.0")?,
            window_ns: parsed::<i64>(get, "WATCH_MOVE_WINDOW_MINS", 30)? * 60_000_000_000,
            severe_mult: dec(get, "WATCH_SEVERE_MULT", "2")?,
            volume_x: dec(get, "WATCH_VOLUME_X", "3")?,
            cooldown_ns: parsed::<i64>(get, "WATCH_COOLDOWN_MINS", 60)? * 60_000_000_000,
        };
        let gaps = crate::gaps::GapConfig {
            pct: dec(get, "WATCH_GAP_PCT", "2")?,
            check_ns: parsed::<i64>(get, "WATCH_GAP_CHECK_MINS", 15)? * 60_000_000_000,
            stale_ns: parsed::<i64>(get, "WATCH_GAP_STALE_MINS", 60)? * 60_000_000_000,
            overnight: get("WATCH_GAP_OVERNIGHT")
                .unwrap_or_else(|| "true".into())
                .trim()
                .eq_ignore_ascii_case("true"),
        };
        if gaps.pct <= Decimal::ZERO || gaps.check_ns <= 0 || gaps.stale_ns <= 0 {
            bail!("WATCH_GAP_PCT, WATCH_GAP_CHECK_MINS and WATCH_GAP_STALE_MINS must be positive");
        }
        if thresholds.window_ns <= 0 {
            bail!("WATCH_MOVE_WINDOW_MINS must be positive");
        }
        let token = secret(get, "BOT_SERVICE_TOKEN")?;
        let feed = match get("ALPACA_DATA_FEED")
            .unwrap_or_else(|| "sip".into())
            .to_ascii_lowercase()
            .as_str()
        {
            "sip" => Feed::Sip,
            "iex" => Feed::Iex,
            other => bail!("ALPACA_DATA_FEED={other:?}: expected sip or iex"),
        };
        let secs = |k: &str, d: u64| parsed::<u64>(get, k, d).map(Duration::from_secs);
        let alpaca = AlpacaConfig {
            key_id: secret(get, "ALPACA_KEY_ID")?,
            secret_key: secret(get, "ALPACA_SECRET_KEY")?,
            data_base_url: get("ALPACA_DATA_REST_URL")
                .unwrap_or_else(|| "https://data.alpaca.markets".into()),
            trading_base_url: get("ALPACA_TRADING_REST_URL")
                .unwrap_or_else(|| "https://paper-api.alpaca.markets".into()),
            feed,
            // The watch makes two or three calls a tick; 300 ms keeps any
            // burst far under paper's ~200 req/min.
            min_interval: Duration::from_millis(parsed(get, "ALPACA_MIN_INTERVAL_MS", 300)?),
            timeout: secs("VENDOR_HTTP_TIMEOUT_SECS", 30)?,
            connect_timeout: secs("VENDOR_CONNECT_TIMEOUT_SECS", 10)?,
            text: TextLimits {
                headline_chars: parsed(get, "IDEA_NEWS_HEADLINE_CHARS", 200)?,
                summary_chars: parsed(get, "IDEA_NEWS_SUMMARY_CHARS", 600)?,
            },
        };
        Ok(Some(Self {
            weights_as_of: get("WATCH_WEIGHTS_AS_OF").unwrap_or_else(|| "unknown".into()),
            constituents,
            funds,
            inverse,
            market,
            short_volume,
            earnings,
            weights,
            thresholds,
            gaps,
            tick: secs("WATCH_TICK_SECS", 60)?.max(Duration::from_secs(30)),
            news_backfill_mins: parsed(get, "WATCH_NEWS_BACKFILL_MINS", 120)?,
            news_overlap_mins: parsed(get, "WATCH_NEWS_OVERLAP_MINS", 15)?,
            core_api_url: get("CORE_API_URL").unwrap_or_else(|| "http://core-api:8080".into()),
            service_token: token,
            core_timeout: secs("WATCH_CORE_TIMEOUT_SECS", 15)?,
            alpaca,
            desk: if get("WATCH_DESK_ENABLED")
                .unwrap_or_default()
                .trim()
                .eq_ignore_ascii_case("true")
            {
                Some(DeskConfig {
                    strong: dec(get, "WATCH_DIRECTION_STRONG", "40")?.min(Decimal::ONE_HUNDRED),
                    persist_ticks: parsed(get, "WATCH_STANCE_PERSIST_TICKS", 4u32)?.max(1),
                })
            } else {
                None
            },
        }))
    }
}

/// `SYM:weight,…`, upper-cased; every weight a positive decimal.
fn weights(raw: &str) -> anyhow::Result<BTreeMap<String, Decimal>> {
    let mut out = BTreeMap::new();
    for part in raw.split(',').map(str::trim).filter(|p| !p.is_empty()) {
        let (sym, w) = part
            .split_once(':')
            .ok_or_else(|| anyhow::anyhow!("WATCH_WEIGHTS entry {part:?} is not SYM:weight"))?;
        let w: Decimal = w
            .trim()
            .parse()
            .ok()
            .filter(|w: &Decimal| *w > Decimal::ZERO)
            .ok_or_else(|| anyhow::anyhow!("WATCH_WEIGHTS weight for {sym} is not positive"))?;
        out.insert(sym.trim().to_ascii_uppercase(), w);
    }
    Ok(out)
}

/// Upper-cased, trimmed, de-duplicated, order kept.
fn symbols(raw: Option<&str>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for s in raw.unwrap_or("").split(',') {
        let s = s.trim().to_ascii_uppercase();
        if !s.is_empty() && !out.contains(&s) {
            out.push(s);
        }
    }
    out
}

fn parsed<T: std::str::FromStr>(
    get: &dyn Fn(&str) -> Option<String>,
    key: &str,
    default: T,
) -> anyhow::Result<T> {
    match get(key) {
        None => Ok(default),
        Some(v) => v
            .trim()
            .parse()
            .map_err(|_| anyhow::anyhow!("{key}={v:?} does not parse")),
    }
}

fn dec(get: &dyn Fn(&str) -> Option<String>, key: &str, default: &str) -> anyhow::Result<Decimal> {
    let raw = get(key).unwrap_or_else(|| default.to_string());
    raw.trim()
        .parse::<Decimal>()
        .ok()
        .filter(|d| *d > Decimal::ZERO)
        .ok_or_else(|| anyhow::anyhow!("{key}={raw:?} is not a positive decimal"))
}

fn secret(get: &dyn Fn(&str) -> Option<String>, key: &str) -> anyhow::Result<String> {
    let v = get(key)
        .ok_or(std::env::VarError::NotPresent)
        .with_context(|| format!("{key} not set"))?;
    if v.trim().is_empty() {
        bail!("{key} is empty");
    }
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use rust_decimal_macros::dec;
    use std::collections::HashMap;

    fn env(pairs: &[(&str, &str)]) -> impl Fn(&str) -> Option<String> {
        let m: HashMap<String, String> = pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect();
        move |k| m.get(k).cloned()
    }

    const ARMED: &[(&str, &str)] = &[
        ("INDEX_WATCH_ENABLED", "true"),
        ("WATCH_SYMBOLS", " nvda, AMD,NVDA ,,"),
        ("WATCH_WEIGHTS", "NVDA:8.21, amd:9.22"),
        ("BOT_SERVICE_TOKEN", "t"),
        ("ALPACA_KEY_ID", "k"),
        ("ALPACA_SECRET_KEY", "s"),
    ];

    #[test]
    fn off_unless_armed() {
        assert!(WatchConfig::resolve(env(&[])).unwrap().is_none());
        assert!(WatchConfig::resolve(env(&[("INDEX_WATCH_ENABLED", "1")]))
            .unwrap()
            .is_none());
    }

    #[test]
    fn market_markers_are_their_own_role_and_never_a_watched_name_twice() {
        let mut armed = ARMED.to_vec();
        armed.push(("WATCH_MARKET_SYMBOLS", "qqq, smh"));
        let c = WatchConfig::resolve(env(&armed)).unwrap().unwrap();
        assert_eq!(c.all_symbols(), vec!["NVDA", "AMD", "SOXL", "QQQ", "SMH"]);
        assert_eq!(c.role("QQQ"), "market");
        assert_eq!(c.role("SMH"), "market");
        assert!(WatchConfig::resolve(env(ARMED))
            .unwrap()
            .unwrap()
            .market
            .is_empty());
        let mut clash = ARMED.to_vec();
        clash.push(("WATCH_MARKET_SYMBOLS", "NVDA"));
        assert!(WatchConfig::resolve(env(&clash)).is_err());
    }

    #[test]
    fn the_inverse_fund_is_its_own_role_and_short_volume_is_opt_in() {
        let mut armed = ARMED.to_vec();
        armed.push(("WATCH_INVERSE_SYMBOLS", "soxs"));
        let c = WatchConfig::resolve(env(&armed)).unwrap().unwrap();
        assert_eq!(c.all_symbols(), vec!["NVDA", "AMD", "SOXL", "SOXS"]);
        assert_eq!(c.role("SOXS"), "inverse");
        assert_eq!(c.role("SOXL"), "fund");
        assert_eq!(c.role("AMD"), "constituent");
        assert_eq!(c.role("NVDA"), "constituent");
        assert!(!c.is_fund("SOXS"), "never taken for SOXL's reference price");
        assert!(c.short_volume.is_none());
        assert!(c.earnings.is_none(), "earnings are opt-in");
        let mut e = armed.clone();
        e.push(("WATCH_EARNINGS_ENABLED", "true"));
        assert!(
            WatchConfig::resolve(env(&e)).is_err(),
            "needs FINNHUB_API_KEY"
        );
        e.push(("FINNHUB_API_KEY", "k"));
        let ec = WatchConfig::resolve(env(&e))
            .unwrap()
            .unwrap()
            .earnings
            .unwrap();
        assert_eq!(ec.refresh_mins, 120);
        assert_eq!(ec.notify_weight, dec!(2));
        armed.push(("WATCH_SHORT_VOLUME_ENABLED", "true"));
        let c = WatchConfig::resolve(env(&armed)).unwrap().unwrap();
        let sv = c.short_volume.unwrap();
        assert_eq!(sv.after_minute_et, 18 * 60 + 15);
        assert!(sv.url_template.contains("{date}"));
        // An inverse fund that is also a fund or constituent is refused.
        let mut clash = ARMED.to_vec();
        clash.push(("WATCH_INVERSE_SYMBOLS", "SOXL"));
        assert!(WatchConfig::resolve(env(&clash)).is_err());
        let mut bad = armed.clone();
        bad.push(("WATCH_SHORT_VOLUME_URL", "https://x/no-date.txt"));
        assert!(WatchConfig::resolve(env(&bad)).is_err());
    }

    #[test]
    fn armed_with_the_defaults() {
        let c = WatchConfig::resolve(env(ARMED)).unwrap().unwrap();
        assert_eq!(c.constituents, vec!["NVDA", "AMD"]);
        assert_eq!(c.funds, vec!["SOXL"]);
        assert_eq!(c.all_symbols(), vec!["NVDA", "AMD", "SOXL"]);
        assert!(c.is_fund("SOXL") && !c.is_fund("NVDA"));
        assert_eq!(c.thresholds.move_atr, dec!(1.5));
        assert_eq!(c.thresholds.index_move_atr, dec!(1.0));
        assert_eq!(c.weights.get("AMD"), Some(&dec!(9.22)));
        assert_eq!(c.thresholds.window_ns, 30 * 60_000_000_000);
        assert_eq!(c.tick, Duration::from_secs(60));
        assert_eq!(c.desk, None, "the desk is off unless armed");
        let mut armed = ARMED.to_vec();
        armed.push(("WATCH_DESK_ENABLED", "true"));
        let c = WatchConfig::resolve(env(&armed)).unwrap().unwrap();
        assert_eq!(
            c.desk,
            Some(DeskConfig {
                strong: dec!(40),
                persist_ticks: 4
            })
        );
    }

    #[test]
    fn armed_without_its_symbols_or_keys_fails_by_name() {
        let e = WatchConfig::resolve(env(&[("INDEX_WATCH_ENABLED", "true")])).unwrap_err();
        assert!(e.to_string().contains("WATCH_SYMBOLS"));
        let mut no_key = ARMED.to_vec();
        no_key.retain(|(k, _)| *k != "ALPACA_KEY_ID");
        let e = WatchConfig::resolve(env(&no_key)).unwrap_err();
        assert!(e.to_string().contains("ALPACA_KEY_ID"));
        let mut bad = ARMED.to_vec();
        bad.push(("WATCH_MOVE_ATR", "-1"));
        assert!(WatchConfig::resolve(env(&bad)).is_err());
        let mut short: Vec<(&str, &str)> = ARMED
            .iter()
            .copied()
            .filter(|(k, _)| *k != "WATCH_WEIGHTS")
            .collect();
        short.push(("WATCH_WEIGHTS", "NVDA:8.21"));
        let e = WatchConfig::resolve(env(&short)).unwrap_err();
        assert!(e.to_string().contains("AMD"), "{e}");
    }
}
