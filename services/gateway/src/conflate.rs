//! Per-connection quote conflation: keep only the latest quote per instrument
//! between flushes. `offer` layers each update over the pending one; `drain`
//! returns one update per symbol and clears. Pure — the ws send loop drives it
//! with a tick.
//!
//! Conflating is dropping *superseded* data, never *other* data. `offer` used
//! to overwrite outright, so when a `md.quotes.v1` update and a
//! `md.crypto_mid.v1` update for the same instrument landed inside one
//! conflation window, the loser was not merely delayed — it was discarded
//! having never been sent, because each carries only its own half of the row
//! (see [`QuoteUpdate::merged_over`]).

use std::collections::HashMap;

use crate::events::QuoteUpdate;

#[derive(Default)]
pub struct Conflator {
    pending: HashMap<String, QuoteUpdate>,
}

impl Conflator {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn offer(&mut self, q: QuoteUpdate) {
        let key = q.instrument_id.clone();
        let merged = match self.pending.get(&key) {
            Some(prior) => q.merged_over(prior),
            None => q,
        };
        self.pending.insert(key, merged);
    }

    pub fn drain(&mut self) -> Vec<QuoteUpdate> {
        self.pending.drain().map(|(_, v)| v).collect()
    }

    pub fn is_empty(&self) -> bool {
        self.pending.is_empty()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::events::QuoteUpdate;

    fn q(inst: &str, bid: &str) -> QuoteUpdate {
        QuoteUpdate {
            instrument_id: inst.into(),
            bid_px: bid.into(),
            bid_sz: "1".into(),
            ask_px: "1".into(),
            ask_sz: "1".into(),
            mid: String::new(),
            ts_ns: 0,
        }
    }

    #[test]
    fn latest_quote_per_symbol_wins() {
        let mut c = Conflator::new();
        c.offer(q("AAPL.US", "1"));
        c.offer(q("AAPL.US", "2")); // overwrites — this is the conflation
        c.offer(q("BTC-USD.X", "9"));
        let mut out = c.drain();
        out.sort_by(|a, b| a.instrument_id.cmp(&b.instrument_id));
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].bid_px, "2");
        assert_eq!(out[1].bid_px, "9");
        assert!(c.is_empty()); // drain clears
    }
}
