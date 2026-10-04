//! Asset classes and the net-worth arithmetic. Pure, so it is unit-tested.
//!
//! The class mapping is the legacy dashboard's (`map_plaid_asset_class`),
//! carried over unchanged so totals mean the same thing they did.

use std::collections::BTreeMap;

use rust_decimal::Decimal;
use serde::Serialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum AssetClass {
    Cash,
    Investments,
    Retirement,
    Crypto,
    Credit,
    Loans,
    Other,
}

impl AssetClass {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cash => "cash",
            Self::Investments => "investments",
            Self::Retirement => "retirement",
            Self::Crypto => "crypto",
            Self::Credit => "credit",
            Self::Loans => "loans",
            Self::Other => "other",
        }
    }

    pub fn parse(s: &str) -> Self {
        match s {
            "cash" => Self::Cash,
            "investments" => Self::Investments,
            "retirement" => Self::Retirement,
            "crypto" => Self::Crypto,
            "credit" => Self::Credit,
            "loans" => Self::Loans,
            _ => Self::Other,
        }
    }

    /// Credit cards and loans are owed, not owned. Plaid reports their
    /// `current` balance as a positive amount owed.
    pub fn is_liability(self) -> bool {
        matches!(self, Self::Credit | Self::Loans)
    }
}

/// Investment subtypes that mean a retirement vehicle, matched as
/// substrings so `roth 401k` or `sep ira` land here too.
const RETIREMENT_KEYWORDS: &[&str] = &[
    "401k",
    "403b",
    "457b",
    "ira",
    "roth",
    "sep",
    "simple",
    "pension",
    "retirement",
    "keogh",
    "profit sharing",
    "sarsep",
    "thrift savings",
];

pub fn classify(plaid_type: &str, subtype: Option<&str>) -> AssetClass {
    let t = plaid_type.trim().to_ascii_lowercase();
    let st = subtype.unwrap_or("").trim().to_ascii_lowercase();
    if st.contains("crypto") {
        return AssetClass::Crypto;
    }
    match t.as_str() {
        "depository" => AssetClass::Cash,
        "credit" => AssetClass::Credit,
        "loan" => AssetClass::Loans,
        "investment" if RETIREMENT_KEYWORDS.iter().any(|k| st.contains(k)) => {
            AssetClass::Retirement
        }
        "investment" => AssetClass::Investments,
        _ => AssetClass::Other,
    }
}

/// What the totals need from one account.
#[derive(Debug, Clone)]
pub struct Balance {
    pub class: AssetClass,
    pub current: Option<Decimal>,
    pub currency: Option<String>,
}

/// Why an account is listed but left out of the totals. Saying so beats
/// a total that quietly omits it or adds euros to dollars.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Excluded {
    NoBalance,
    NotUsd,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Totals {
    pub assets: Decimal,
    pub liabilities: Decimal,
    pub net_worth: Decimal,
    /// Signed contribution per class: liabilities negative.
    pub by_class: BTreeMap<&'static str, Decimal>,
    pub excluded: BTreeMap<&'static str, u32>,
}

pub fn excluded_reason(b: &Balance) -> Option<Excluded> {
    if b.current.is_none() {
        Some(Excluded::NoBalance)
    } else if b.currency.as_deref() != Some("USD") {
        Some(Excluded::NotUsd)
    } else {
        None
    }
}

pub fn totals(balances: &[Balance]) -> Totals {
    let mut t = Totals::default();
    for b in balances {
        if let Some(reason) = excluded_reason(b) {
            let key = match reason {
                Excluded::NoBalance => "no_balance",
                Excluded::NotUsd => "not_usd",
            };
            *t.excluded.entry(key).or_default() += 1;
            continue;
        }
        let amount = b.current.unwrap_or_default();
        let signed = if b.class.is_liability() {
            // Owed amounts are positive on the wire; a negative one is a
            // credit balance in the operator's favour, which is an asset.
            t.liabilities += amount;
            -amount
        } else {
            t.assets += amount;
            amount
        };
        *t.by_class.entry(b.class.as_str()).or_default() += signed;
    }
    t.net_worth = t.assets - t.liabilities;
    t
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::str::FromStr;

    fn d(s: &str) -> Decimal {
        Decimal::from_str(s).unwrap()
    }
    fn usd(class: AssetClass, v: &str) -> Balance {
        Balance {
            class,
            current: Some(d(v)),
            currency: Some("USD".into()),
        }
    }

    #[test]
    fn classes_match_the_legacy_mapping() {
        assert_eq!(classify("depository", Some("checking")), AssetClass::Cash);
        assert_eq!(classify("credit", Some("credit card")), AssetClass::Credit);
        assert_eq!(classify("loan", Some("mortgage")), AssetClass::Loans);
        assert_eq!(
            classify("investment", Some("roth 401k")),
            AssetClass::Retirement
        );
        assert_eq!(classify("investment", Some("ira")), AssetClass::Retirement);
        assert_eq!(
            classify("investment", Some("brokerage")),
            AssetClass::Investments
        );
        assert_eq!(
            classify("investment", Some("crypto exchange")),
            AssetClass::Crypto
        );
        assert_eq!(classify("other", None), AssetClass::Other);
        assert_eq!(classify("Depository", None), AssetClass::Cash);
    }

    #[test]
    fn net_worth_is_assets_minus_owed_exactly() {
        let t = totals(&[
            usd(AssetClass::Cash, "1000.10"),
            usd(AssetClass::Retirement, "50000.05"),
            usd(AssetClass::Credit, "410.50"),
            usd(AssetClass::Loans, "20000"),
        ]);
        assert_eq!(t.assets, d("51000.15"));
        assert_eq!(t.liabilities, d("20410.50"));
        assert_eq!(t.net_worth, d("30589.65"));
        assert_eq!(t.by_class["credit"], d("-410.50"));
        assert!(t.excluded.is_empty());
    }

    #[test]
    fn missing_balances_and_other_currencies_are_counted_not_summed() {
        let t = totals(&[
            usd(AssetClass::Cash, "10"),
            Balance {
                class: AssetClass::Cash,
                current: None,
                currency: Some("USD".into()),
            },
            Balance {
                class: AssetClass::Cash,
                current: Some(d("99")),
                currency: Some("EUR".into()),
            },
            Balance {
                class: AssetClass::Crypto,
                current: Some(d("1")),
                currency: None,
            },
        ]);
        assert_eq!(t.net_worth, d("10"));
        assert_eq!(t.excluded["no_balance"], 1);
        assert_eq!(t.excluded["not_usd"], 2);
    }
}
