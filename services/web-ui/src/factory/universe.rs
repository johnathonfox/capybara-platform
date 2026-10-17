//! The brief form's instrument picker (#259, DECISIONS 23): what a search
//! asks core-api, what each hit means in words, and which instrument the form
//! will send. Pure; the component in `components::brief_panel` stays thin.
//!
//! A hit is a stock from core-api's `universe_facts` or a registry crypto
//! pair (`GET /universe/search`). A brief on a stock outside the registry
//! follows it and waits for its history (core-api does both), so the label
//! says that before the operator submits.

use contracts::followed::{history_state, status, UniverseHit};
use contracts::registry::AssetClass;

use crate::components::ui::Tone;
use crate::order::ticket::{resolve_typed, InstrumentChoice, TypedInstrument};

/// The longest query core-api's search accepts (`followed::rules`).
pub const QUERY_MAX_CHARS: usize = 12;
/// How many hits the list shows.
pub const SHOWN: u32 = 10;
/// How long the typed text must hold still before it is searched.
pub const SETTLE_MS: u32 = 200;

/// `raw` as core-api's search takes it: trimmed, uppercased, 1 to
/// [`QUERY_MAX_CHARS`] letters, digits, dots or dashes. `None`: nothing to
/// search (empty, too long, or a character the search refuses), so no call
/// is made for it.
pub fn search_query(raw: &str) -> Option<String> {
    let q = raw.trim().to_ascii_uppercase();
    let ok = !q.is_empty()
        && q.chars().count() <= QUERY_MAX_CHARS
        && q.chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '.' || c == '-');
    ok.then_some(q)
}

pub fn is_crypto(hit: &UniverseHit) -> bool {
    hit.asset_class == "crypto"
}

/// What a brief on `hit` will do, as a tone and words.
pub fn hit_label(hit: &UniverseHit) -> (Tone, &'static str) {
    match (hit.status.as_str(), hit.history_state.as_deref()) {
        (status::REGISTRY, _) => (Tone::Good, "In the registry"),
        (status::FOLLOWED, Some(history_state::LOADED)) => {
            (Tone::Good, "Followed, history loaded")
        }
        (status::FOLLOWED, _) => (Tone::Info, "Followed, history loading"),
        (status::NONE, _) => (
            Tone::Neutral,
            "Not followed: a brief follows it and loads ~3 years of history first (about a minute), then authoring starts",
        ),
        // A status this build does not know: say so rather than guess.
        _ => (Tone::Warn, "Status unknown"),
    }
}

/// The hit's facts in one line: exchange, security type and cap tier, each
/// only when known ("NASDAQ · CS · large cap"; a crypto pair says so).
pub fn hit_detail(hit: &UniverseHit) -> String {
    if is_crypto(hit) {
        return "Crypto pair".into();
    }
    let tier = hit.cap_tier.as_deref().map(|t| format!("{t} cap"));
    [hit.exchange.clone(), hit.security_type.clone(), tier]
        .into_iter()
        .flatten()
        .collect::<Vec<_>>()
        .join(" · ")
}

/// The text the input shows once `hit` is picked: a stock's symbol, a
/// crypto pair's id (its venue symbol has a `/`, which the search refuses).
pub fn picked_text(hit: &UniverseHit) -> String {
    if is_crypto(hit) {
        hit.instrument_id.clone()
    } else {
        hit.symbol.clone()
    }
}

/// The instrument the form will send.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Instrument {
    /// Nothing typed.
    Empty,
    /// Exactly one instrument, picked from the list or named by the text.
    Resolved { id: String, crypto: bool },
    /// The text names more than one (`BTC`: the pair or the stock). Ids in
    /// the ticket's order: every pair, then the stock.
    Ambiguous(Vec<String>),
    /// The text names nothing a brief can take.
    Unknown(String),
}

impl Instrument {
    pub fn id(&self) -> Option<&str> {
        match self {
            Instrument::Resolved { id, .. } => Some(id),
            _ => None,
        }
    }

    pub fn is_crypto(&self) -> bool {
        matches!(self, Instrument::Resolved { crypto: true, .. })
    }
}

/// What the form sends: the picked hit while the text still reads as it
/// was picked, otherwise what the typed text names by the ticket's own rule
/// (`order::ticket::resolve_typed`: a registry id, a crypto pair by base or
/// pair, or a US stock symbol as its `SYM.US` id).
pub fn resolve(
    choices: &[InstrumentChoice],
    picked: Option<&UniverseHit>,
    typed: &str,
) -> Instrument {
    if let Some(hit) = picked {
        if picked_text(hit).eq_ignore_ascii_case(typed.trim()) {
            return Instrument::Resolved {
                id: hit.instrument_id.clone(),
                crypto: is_crypto(hit),
            };
        }
    }
    if typed.trim().is_empty() {
        return Instrument::Empty;
    }
    match resolve_typed(choices, typed) {
        TypedInstrument::Resolved { choice, .. } => Instrument::Resolved {
            crypto: choice.asset_class == AssetClass::Crypto,
            id: choice.id,
        },
        TypedInstrument::Ambiguous(c) => {
            Instrument::Ambiguous(c.into_iter().map(|c| c.id).collect())
        }
        TypedInstrument::Unknown => Instrument::Unknown(typed.trim().to_string()),
    }
}

/// The line under the input saying what will be sent. `known` are the hits
/// on hand (the picked one first): an id among them borrows its label.
/// `answered`: the search has answered for the text as it is now, so an id
/// missing from `known` is not a listed stock as typed (`nv` is `NV.US`,
/// which no stock is) and the line says so rather than promise it.
pub fn resolution_line(
    instrument: &Instrument,
    known: &[UniverseHit],
    answered: bool,
) -> Option<(Tone, String)> {
    match instrument {
        Instrument::Empty => None,
        Instrument::Resolved { id, .. } => Some(match known.iter().find(|h| &h.instrument_id == id) {
            Some(h) => (
                Tone::Neutral,
                format!("The brief will be for {id}: {}.", hit_label(h).1),
            ),
            None if answered => (
                Tone::Warn,
                format!("As typed, the brief would be for {id}, but no listed stock matches it exactly; pick one from the list."),
            ),
            None => (Tone::Neutral, format!("The brief will be for {id}.")),
        }),
        Instrument::Ambiguous(ids) => Some((
            Tone::Warn,
            format!(
                "That names more than one instrument ({}); pick one from the list.",
                ids.join(", ")
            ),
        )),
        Instrument::Unknown(t) => Some((
            Tone::Bad,
            format!("\"{t}\" is not a US stock symbol or a registry instrument."),
        )),
    }
}

/// What the open list says instead of hits.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ListState {
    Searching,
    Hits,
    /// `query` matched nothing.
    NoMatch(String),
    /// The query was refused, in core-api's words.
    BadQuery(String),
    /// core-api, or its stock list, could not answer. Never shown as "no
    /// match": that would read as a symbol that does not exist.
    Unavailable,
}

pub fn list_message(state: &ListState) -> Option<String> {
    match state {
        ListState::Searching => Some("Searching…".into()),
        ListState::Hits => None,
        ListState::NoMatch(q) => Some(format!(
            "No US stock or registry instrument starts with {q}."
        )),
        ListState::BadQuery(m) => Some(m.clone()),
        ListState::Unavailable => {
            Some("Search is unavailable right now. You can still type a symbol.".into())
        }
    }
}

/// The highlighted row after a key: Down and Up move within `0..len`,
/// wrapping; with nothing highlighted, Down starts at the top and Up at the
/// bottom. `None` when the list is empty.
pub fn move_highlight(current: Option<usize>, len: usize, down: bool) -> Option<usize> {
    if len == 0 {
        return None;
    }
    Some(match (current, down) {
        (None, true) => 0,
        (None, false) => len - 1,
        (Some(i), true) => (i + 1) % len,
        (Some(i), false) => (i + len - 1) % len,
    })
}

/// The `id` of hit `i`'s option element, for `aria-activedescendant`.
pub fn option_id(i: usize) -> String {
    format!("brief-instrument-option-{i}")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::order::ticket::instrument_choices;

    fn hit(id: &str, status: &str, history: Option<&str>) -> UniverseHit {
        let crypto = id.ends_with(".X");
        UniverseHit {
            instrument_id: id.into(),
            symbol: if crypto {
                "BTC/USD".into()
            } else {
                id.trim_end_matches(".US").into()
            },
            asset_class: if crypto {
                "crypto".into()
            } else {
                "us_equity".into()
            },
            exchange: (!crypto).then(|| "NASDAQ".into()),
            security_type: (!crypto).then(|| "CS".into()),
            cap_tier: (!crypto).then(|| "large".into()),
            adv20: None,
            status: status.into(),
            history_state: history.map(Into::into),
        }
    }

    /// The same allow-list core-api applies, so no call is made for a query
    /// it would refuse.
    #[test]
    fn a_query_is_trimmed_uppercased_and_allow_listed() {
        assert_eq!(search_query(" nv "), Some("NV".into()));
        assert_eq!(search_query("brk.b"), Some("BRK.B".into()));
        assert_eq!(search_query("btc-usd"), Some("BTC-USD".into()));
        for bad in ["", "   ", "btc/usd", "a%", "nv_", "ABCDEFGHIJKLM"] {
            assert_eq!(search_query(bad), None, "{bad:?}");
        }
        assert_eq!(
            search_query("ABCDEFGHIJKL"),
            Some("ABCDEFGHIJKL".into()),
            "12 is the limit"
        );
    }

    #[test]
    fn every_status_and_history_state_has_its_own_words() {
        let label = |s, h| hit_label(&hit("NVDA.US", s, h)).1;
        assert_eq!(label(status::REGISTRY, None), "In the registry");
        assert_eq!(
            label(status::FOLLOWED, Some(history_state::LOADED)),
            "Followed, history loaded"
        );
        for h in [
            Some(history_state::NONE),
            Some(history_state::LOADING),
            None,
        ] {
            assert_eq!(
                label(status::FOLLOWED, h),
                "Followed, history loading",
                "{h:?}"
            );
        }
        assert!(label(status::NONE, None).starts_with("Not followed: a brief follows it"));
        assert_eq!(label("retired", None), "Status unknown");
    }

    #[test]
    fn a_hit_says_its_facts_and_a_pair_says_it_is_one() {
        assert_eq!(
            hit_detail(&hit("NVDA.US", status::NONE, None)),
            "NASDAQ · CS · large cap"
        );
        let mut bare = hit("ZZZ.US", status::NONE, None);
        (bare.exchange, bare.security_type, bare.cap_tier) = (Some("NYSE".into()), None, None);
        assert_eq!(hit_detail(&bare), "NYSE");
        assert_eq!(
            hit_detail(&hit("BTC-USD.X", status::REGISTRY, None)),
            "Crypto pair"
        );
    }

    /// A picked hit is sent while the text still reads as it was picked; a
    /// pair is crypto (long only, as the form forces).
    #[test]
    fn a_picked_hit_is_sent_until_the_text_changes() {
        let c = instrument_choices();
        let nvda = hit("NVDA.US", status::NONE, None);
        assert_eq!(
            resolve(&c, Some(&nvda), "NVDA"),
            Instrument::Resolved {
                id: "NVDA.US".into(),
                crypto: false
            }
        );
        let btc = hit("BTC-USD.X", status::REGISTRY, None);
        assert_eq!(picked_text(&btc), "BTC-USD.X");
        let r = resolve(&c, Some(&btc), "btc-usd.x");
        assert!(r.is_crypto() && r.id() == Some("BTC-USD.X"));
        // Picking settles what the text alone cannot: `BTC` typed is the
        // pair or the stock, `BTC` picked from the stock's row is the stock.
        let btc_stock = hit("BTC.US", status::NONE, None);
        assert!(matches!(resolve(&c, None, "BTC"), Instrument::Ambiguous(_)));
        assert_eq!(
            resolve(&c, Some(&btc_stock), "BTC"),
            Instrument::Resolved {
                id: "BTC.US".into(),
                crypto: false
            }
        );
        // Edited after the pick: the text decides.
        assert_eq!(
            resolve(&c, Some(&nvda), "AMD"),
            Instrument::Resolved {
                id: "AMD.US".into(),
                crypto: false
            }
        );
    }

    /// Submitting typed text without picking works by the ticket's rule.
    #[test]
    fn typed_text_resolves_by_the_tickets_rule() {
        let c = instrument_choices();
        assert_eq!(resolve(&c, None, ""), Instrument::Empty);
        assert_eq!(
            resolve(&c, None, " nvda "),
            Instrument::Resolved {
                id: "NVDA.US".into(),
                crypto: false
            }
        );
        assert_eq!(
            resolve(&c, None, "aapl"),
            Instrument::Resolved {
                id: "AAPL.US".into(),
                crypto: false
            }
        );
        assert_eq!(
            resolve(&c, None, "eth-usd.x"),
            Instrument::Resolved {
                id: "ETH-USD.X".into(),
                crypto: true
            }
        );
        assert!(
            matches!(resolve(&c, None, "BTC"), Instrument::Ambiguous(ids) if ids.contains(&"BTC-USD.X".to_string()) && ids.contains(&"BTC.US".to_string()))
        );
        assert_eq!(
            resolve(&c, None, "AB CD"),
            Instrument::Unknown("AB CD".into())
        );
    }

    #[test]
    fn the_resolution_line_borrows_a_matching_hits_label() {
        let r = Instrument::Resolved {
            id: "NVDA.US".into(),
            crypto: false,
        };
        let hits = [hit(
            "NVDA.US",
            status::FOLLOWED,
            Some(history_state::LOADED),
        )];
        assert_eq!(
            resolution_line(&r, &hits, true).unwrap().1,
            "The brief will be for NVDA.US: Followed, history loaded."
        );
        // Still searching: no claim either way.
        assert_eq!(
            resolution_line(&r, &[], false).unwrap(),
            (Tone::Neutral, "The brief will be for NVDA.US.".into())
        );
        assert_eq!(resolution_line(&Instrument::Empty, &[], true), None);
        assert_eq!(
            resolution_line(&Instrument::Unknown("x".into()), &[], true)
                .unwrap()
                .0,
            Tone::Bad
        );
    }

    /// `nv` while NVDA and NVO are listed: NV.US is no listed stock, so the
    /// line warns instead of promising it.
    #[test]
    fn a_typed_id_the_answered_search_does_not_list_is_a_warning() {
        let r = Instrument::Resolved {
            id: "NV.US".into(),
            crypto: false,
        };
        let hits = [
            hit("NVDA.US", status::NONE, None),
            hit("NVO.US", status::NONE, None),
        ];
        let (tone, line) = resolution_line(&r, &hits, true).unwrap();
        assert_eq!(tone, Tone::Warn);
        assert!(
            line.contains("NV.US") && line.contains("pick one from the list"),
            "{line}"
        );
    }

    /// An outage is never "no match".
    #[test]
    fn the_list_tells_no_match_from_an_outage() {
        assert_eq!(list_message(&ListState::Hits), None);
        assert_eq!(list_message(&ListState::Searching).unwrap(), "Searching…");
        assert!(list_message(&ListState::NoMatch("ZZ".into()))
            .unwrap()
            .contains("starts with ZZ"));
        let down = list_message(&ListState::Unavailable).unwrap();
        assert!(down.starts_with("Search is unavailable") && !down.contains("starts with"));
    }

    #[test]
    fn the_highlight_moves_and_wraps() {
        assert_eq!(move_highlight(None, 0, true), None);
        assert_eq!(move_highlight(None, 3, true), Some(0));
        assert_eq!(move_highlight(None, 3, false), Some(2));
        assert_eq!(move_highlight(Some(2), 3, true), Some(0));
        assert_eq!(move_highlight(Some(0), 3, false), Some(2));
        assert_eq!(move_highlight(Some(1), 3, true), Some(2));
    }
}
