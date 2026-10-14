//! Deterministic random-walk trade generator. A given seed reproduces the exact
//! same trade stream so synthetic data is replayable in tests. Prices are exact
//! decimals (never float), tagged `Source::Synth`, with a monotonic per-
//! instrument `seq`.

use contracts::proto::market::{Source, Trade};
use rust_decimal::Decimal;

/// Cents as an exact decimal (`n` hundredths).
fn cents(n: i64) -> Decimal {
    Decimal::new(n, 2)
}

/// SplitMix64 — a tiny, fast, deterministic PRNG. Seeding it fixes the whole
/// generated stream.
pub struct Rng {
    state: u64,
}

impl Rng {
    pub fn new(seed: u64) -> Self {
        Self { state: seed }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A value in `0..n`.
    fn below(&mut self, n: u64) -> u64 {
        self.next_u64() % n
    }
}

/// One instrument's walk state.
struct Walker {
    instrument_id: String,
    price: Decimal,
    seq: u64,
}

/// Random-walk generator over a fixed set of instruments.
pub struct Generator {
    rng: Rng,
    walkers: Vec<Walker>,
    min_price: Decimal,
}

impl Generator {
    /// Seed the generator; every instrument starts at `base_price`.
    pub fn new(
        seed: u64,
        instruments: impl IntoIterator<Item = String>,
        base_price: Decimal,
    ) -> Self {
        let walkers = instruments
            .into_iter()
            .map(|instrument_id| Walker {
                instrument_id,
                price: base_price,
                seq: 0,
            })
            .collect();
        Self {
            rng: Rng::new(seed),
            walkers,
            min_price: cents(100), // floor at 1.00 so a walk can't go non-positive
        }
    }

    /// Advance every instrument one step and return the batch of trades stamped
    /// `ts_ns`. Deterministic in `(seed, call sequence)`.
    pub fn tick(&mut self, ts_ns: i64) -> Vec<Trade> {
        let rng = &mut self.rng;
        let min_price = self.min_price;
        self.walkers
            .iter_mut()
            .map(|walker| {
                // Step ±0.05 in cents, floored at min_price.
                walker.price += cents(rng.below(11) as i64 - 5);
                if walker.price < min_price {
                    walker.price = min_price;
                }
                let size = rng.below(100) + 1;
                walker.seq += 1;
                Trade {
                    instrument_id: walker.instrument_id.clone(),
                    source: Source::Synth as i32,
                    ts_event_ns: ts_ns,
                    ts_recv_ns: ts_ns,
                    price: walker.price.to_string(),
                    size: size.to_string(),
                    seq: walker.seq,
                    exchange: String::new(),
                    conditions: Vec::new(),
                    tape: String::new(),
                }
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gen(seed: u64) -> Generator {
        Generator::new(
            seed,
            ["AAPL.US".to_string(), "SPY.US".to_string()],
            cents(10000),
        )
    }

    #[test]
    fn same_seed_reproduces_the_same_stream() {
        let (mut a, mut b) = (gen(42), gen(42));
        for ts in [1, 2, 3] {
            assert_eq!(a.tick(ts), b.tick(ts));
        }
    }

    #[test]
    fn different_seeds_diverge() {
        assert_ne!(gen(1).tick(0), gen(2).tick(0));
    }

    #[test]
    fn tick_emits_one_trade_per_instrument_tagged_synth() {
        let trades = gen(7).tick(1_704_187_800_000_000_000);
        assert_eq!(trades.len(), 2);
        assert!(trades.iter().all(|t| t.source == Source::Synth as i32));
        assert_eq!(trades[0].instrument_id, "AAPL.US");
        assert_eq!(trades[1].instrument_id, "SPY.US");
    }

    #[test]
    fn seq_increments_per_instrument_across_ticks() {
        let mut g = gen(7);
        assert_eq!(g.tick(0)[0].seq, 1);
        assert_eq!(g.tick(1)[0].seq, 2);
        assert_eq!(g.tick(2)[0].seq, 3);
    }

    #[test]
    fn price_never_falls_below_the_floor() {
        // Walk many steps; the floor (1.00) must hold and prices stay valid 2dp.
        let mut g = Generator::new(123, ["X.US".to_string()], cents(101));
        for ts in 0..10_000 {
            let trade = g.tick(ts).pop().unwrap();
            let price: Decimal = trade.price.parse().unwrap();
            assert!(price >= cents(100), "price {price} fell below floor");
        }
    }
}
