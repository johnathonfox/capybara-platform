//! Nasdaq Trader's symbol directory (F-50 option B, DECISIONS 46): every
//! security listed on a US exchange, with its name and an ETF flag, as two
//! pipe-delimited files refreshed through the day. Free and keyless. It
//! replaces Massive's reference ticker list as the source of a security's
//! type.
//!
//! - `nasdaqlisted.txt`: `Symbol|Security Name|Market Category|Test Issue|
//!   Financial Status|Round Lot Size|ETF|NextShares`
//! - `otherlisted.txt`: `ACT Symbol|Security Name|Exchange|CQS Symbol|ETF|
//!   Round Lot Size|Test Issue|NASDAQ Symbol`
//!
//! Each ends in a `File Creation Time:` line. Test issues are dropped.
//!
//! The type is read from the security name, since the directory states no
//! type code; see [`classify`]. The codes are the ones Massive sent, so
//! every consumer of `asset_class` (the scanner's filter bar, idea-scout's
//! `IDEA_SWING_ASSET_CLASSES`) keeps working unchanged.

use std::collections::HashMap;
use std::time::Duration;

use crate::pace::Pacer;
use crate::{FailureKind, SourceError, SourceResult, Vendor};

/// One listed security.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Listing {
    /// The directory's own spelling: Nasdaq's symbol, or the ACT symbol for
    /// other venues (`BRK.A`, `ABR$D`, `NE.W`).
    pub symbol: String,
    /// The CQS spelling for other venues (`ABRpD`, `NE.WS.A`), `None` on
    /// Nasdaq's file.
    pub cqs_symbol: Option<String>,
    pub name: String,
    pub etf: bool,
}

/// Parse `nasdaqlisted.txt`.
pub fn parse_nasdaq_listed(text: &str) -> SourceResult<Vec<Listing>> {
    parse(text, "Symbol|Security Name|", |f| {
        let row = Listing {
            symbol: f.first()?.to_string(),
            cqs_symbol: None,
            name: f.get(1)?.to_string(),
            etf: *f.get(6)? == "Y",
        };
        Some((row, *f.get(3)? == "Y"))
    })
}

/// Parse `otherlisted.txt`.
pub fn parse_other_listed(text: &str) -> SourceResult<Vec<Listing>> {
    parse(text, "ACT Symbol|Security Name|", |f| {
        let row = Listing {
            symbol: f.first()?.to_string(),
            cqs_symbol: Some(f.get(3)?.to_string()).filter(|s| !s.is_empty()),
            name: f.get(1)?.to_string(),
            etf: *f.get(4)? == "Y",
        };
        Some((row, *f.get(6)? == "Y"))
    })
}

/// Shared parse: check the header, skip the trailer and test issues, and
/// refuse a body with no rows (an HTML error page answered with 200).
fn parse(
    text: &str,
    header: &str,
    row: impl Fn(&[&str]) -> Option<(Listing, bool)>,
) -> SourceResult<Vec<Listing>> {
    let mut lines = text.lines();
    match lines.next() {
        Some(h) if h.starts_with(header) => {}
        other => {
            return Err(SourceError::malformed(
                Vendor::NasdaqTrader,
                format!(
                    "symbol directory header is not '{header}...': {:?}",
                    other.unwrap_or("")
                ),
            ))
        }
    }
    let mut out = Vec::new();
    for line in lines {
        if line.starts_with("File Creation Time") || line.trim().is_empty() {
            continue;
        }
        let fields: Vec<&str> = line.split('|').collect();
        let Some((listing, test_issue)) = row(&fields) else {
            return Err(SourceError::malformed(
                Vendor::NasdaqTrader,
                format!("short symbol directory row: {line}"),
            ));
        };
        if !test_issue && !listing.symbol.is_empty() {
            out.push(listing);
        }
    }
    if out.is_empty() {
        return Err(SourceError::malformed(
            Vendor::NasdaqTrader,
            "symbol directory listed no securities",
        ));
    }
    Ok(out)
}

/// The security type code for a listing, from its ETF flag and the words of
/// its name, in the codes Massive used: `ETF`, `ETN`, `UNIT`, `WARRANT`,
/// `RIGHT`, `PFD`, `NOTE`, `ADRC`, else `CS`.
///
/// Order matters: a SPAC unit's name mentions its warrant ("Units, each
/// consisting of one share and one-half of one warrant"), and a preferred
/// can be issued as depositary shares. Words, not substrings: "Community"
/// holds "unit".
///
/// A partnership's "Common Units" are its equity, so `CS`, not `UNIT`
/// (Massive typed MNR's `UNIT` and ET's `CS`; this is the consistent
/// reading). An exchange-traded fund whose flag is unset but whose name
/// says ETF is still `ETF`.
pub fn classify(name: &str, etf_flag: bool) -> &'static str {
    let lower = name.to_ascii_lowercase();
    let words: Vec<&str> = lower
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    let has = |w: &[&str]| words.iter().any(|x| w.contains(x));
    let equity_units = has(&["common", "limited", "partner", "partnership", "lp"]);
    if lower.contains("exchange traded note") || has(&["etn", "etns"]) {
        "ETN"
    } else if etf_flag || has(&["etf"]) {
        "ETF"
    } else if has(&["unit", "units"]) && !equity_units {
        "UNIT"
    } else if has(&["warrant", "warrants"]) {
        "WARRANT"
    } else if has(&["right", "rights"]) {
        "RIGHT"
    } else if has(&["preferred", "pfd", "preference"]) {
        "PFD"
    } else if has(&["notes", "note", "debentures", "debenture", "bonds"]) {
        "NOTE"
    } else if has(&["depositary", "ads", "adr", "adrs"]) {
        "ADRC"
    } else {
        "CS"
    }
}

/// A symbol in one spelling every source can be reduced to: upper case, with
/// the preferred markers spelled out (CQS `p`, ACT `$` -> `PR`), Alpaca's
/// rights suffix `.RT` read as CQS's `r`, and every separator dropped.
/// Alpaca's `ABR.PRD`, the directory's `ABRpD`/`ABR$D` and SEC's `BRK-B`
/// reduce to `ABRPRD` and `BRKB`; Alpaca's `AIIA.RT` and CQS's `AIIAr` to
/// `AIIAR`.
pub fn key(symbol: &str) -> String {
    let symbol = match symbol.strip_suffix(".RT") {
        Some(root) => format!("{root}r"),
        None => symbol.to_string(),
    };
    let mut out = String::with_capacity(symbol.len() + 2);
    for c in symbol.chars() {
        match c {
            'p' | '$' => out.push_str("PR"),
            c if c.is_ascii_alphanumeric() => out.push(c.to_ascii_uppercase()),
            _ => {}
        }
    }
    out
}

/// Every listing, indexed by [`key`]. Alpaca spells other venues' symbols
/// the CQS way (`NE.WSA` for CQS `NE.WS.A`), so a listing's CQS spelling is
/// its key; its ACT spelling (`NE.A`) is a fallback only where no listing
/// claims that key outright. Before this rule the 2026-12-08 run lost META,
/// GLD, BWA and 29 other common lines to ACT preferred and warrant spellings
/// that reduced to the same letters (`MET$A`, `GL$D`, `BW$A`, `NE.A`).
/// A key two listings claim at the same rank is dropped: an ambiguous match
/// is no match.
pub fn index(listings: &[Listing]) -> HashMap<String, &Listing> {
    fn claim<'a>(seen: &mut HashMap<String, Option<&'a Listing>>, k: String, l: &'a Listing) {
        seen.entry(k)
            .and_modify(|e| {
                if e.is_some_and(|x| x != l) {
                    *e = None;
                }
            })
            .or_insert(Some(l));
    }
    let mut primary: HashMap<String, Option<&Listing>> = HashMap::new();
    for l in listings {
        claim(
            &mut primary,
            key(l.cqs_symbol.as_deref().unwrap_or(&l.symbol)),
            l,
        );
    }
    let mut fallback: HashMap<String, Option<&Listing>> = HashMap::new();
    for l in listings.iter().filter(|l| l.cqs_symbol.is_some()) {
        let k = key(&l.symbol);
        if !primary.contains_key(&k) {
            claim(&mut fallback, k, l);
        }
    }
    primary
        .into_iter()
        .chain(fallback)
        .filter_map(|(k, l)| l.map(|l| (k, l)))
        .collect()
}

/// Everything the adapter needs; universe-facts fills it from env.
#[derive(Debug, Clone)]
pub struct SymbolDirectoryConfig {
    /// `https://www.nasdaqtrader.com/dynamic/SymDir`
    pub base_url: String,
    pub min_interval: Duration,
    pub timeout: Duration,
}

pub struct SymbolDirectory {
    http: reqwest::Client,
    base: String,
    pacer: Pacer,
}

impl SymbolDirectory {
    pub fn new(cfg: &SymbolDirectoryConfig) -> SourceResult<Self> {
        let http = reqwest::Client::builder()
            .timeout(cfg.timeout)
            .build()
            .map_err(|e| SourceError::malformed(Vendor::NasdaqTrader, e.to_string()))?;
        Ok(Self {
            http,
            base: cfg.base_url.trim_end_matches('/').to_string(),
            pacer: Pacer::new(cfg.min_interval),
        })
    }

    /// Both files, Nasdaq's first.
    pub async fn listings(&self) -> SourceResult<Vec<Listing>> {
        let mut out = parse_nasdaq_listed(&self.get("nasdaqlisted.txt").await?)?;
        out.extend(parse_other_listed(&self.get("otherlisted.txt").await?)?);
        Ok(out)
    }

    async fn get(&self, file: &str) -> SourceResult<String> {
        self.pacer.slot().await;
        let resp = self
            .http
            .get(format!("{}/{file}", self.base))
            .send()
            .await
            .map_err(|e| upstream(Vendor::NasdaqTrader, e))?;
        let status = resp.status().as_u16();
        let body = resp
            .text()
            .await
            .map_err(|e| upstream(Vendor::NasdaqTrader, e))?;
        if status != 200 {
            return Err(SourceError::from_status(Vendor::NasdaqTrader, status, body));
        }
        Ok(body)
    }
}

pub(crate) fn upstream(vendor: Vendor, e: reqwest::Error) -> SourceError {
    SourceError::new(vendor, FailureKind::Upstream, None, e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_classify_in_order() {
        let cases = [
            ("Colombier Acquisition Corp. III Units, each consisting of one Class A ordinary share and one-eighth of one warrant", false, "UNIT"),
            ("Colombier Acquisition Corp. III Warrants, each whole warrant exercisable for one Class A ordinary share", false, "WARRANT"),
            ("AI Infrastructure Acquisition Corp. Rights, each entitling the holder to receive one-fifth (1/5) of one Class A Ordinary Share", false, "RIGHT"),
            ("Arbor Realty Trust 6.375% Series D Cumulative Redeemable Preferred Stock", false, "PFD"),
            ("Bank Depositary Shares, each representing a 1/1000th interest in a share of Series L Preferred Stock", false, "PFD"),
            ("Zai Lab Limited American Depositary Shares", false, "ADRC"),
            ("Energy Transfer LP Common Units representing limited partner interests", false, "CS"),
            ("First Community Bankshares Inc Common Stock", false, "CS"),
            ("Pacer Barings CLO Market Flex ETF", true, "ETF"),
            ("iPath Series B S&P 500 VIX Short-Term Futures ETN", false, "ETN"),
            ("Acme Corp 6.50% Senior Notes due 2030", false, "NOTE"),
            ("Bright Horizons Family Solutions Inc. Common Stock", false, "CS"),
            ("Brown Forman Inc Class B Common Stock", false, "CS"),
        ];
        for (name, etf, want) in cases {
            assert_eq!(classify(name, etf), want, "{name}");
        }
    }

    #[test]
    fn spellings_reduce_to_one_key() {
        assert_eq!(key("ABR.PRD"), key("ABRpD"));
        assert_eq!(key("BRK.B"), key("BRK-B"));
        assert_eq!(key("NE.WSA"), key("NE.WS.A"));
        assert_eq!(key("CLBR.U"), key("CLBR.U"));
        assert_ne!(key("ABR.PRD"), key("ABR.D"));
        assert_eq!(key("ABR.PRD"), key("ABR$D"));
        assert_ne!(key("META"), key("MET$A"));
        assert_eq!(key("AIIA.RT"), key("AIIAr"));
    }
}
