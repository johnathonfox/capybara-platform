//! Where the bar aggregator may safely resume after a restart (#88).
//!
//! The open bar lives only in memory, so the consumer must not commit past the
//! first trade of any bar it has not emitted yet: that bar is rebuilt on
//! restart by re-reading from there. The consumer group used to auto-commit
//! everything it had read, so a redeploy at 14:30:40 rebuilt the 14:30 bar from
//! the 14:30:40–59 trades alone and published it as if it were whole.
//!
//! Re-reading from an open bar's first trade also re-reads trades of OTHER
//! instruments on that partition whose bars were already emitted. Those must
//! not be emitted again — a replay can start mid-minute and produce a partial
//! copy. So each commit carries, as offset metadata, the newest bucket emitted
//! per instrument on that partition; on restart the aggregator is seeded with
//! it and refuses those minutes (`AggError::AlreadyEmitted`).
//!
//! What can still repeat after a crash: a bar emitted after the last commit.
//! Its first trade is at or past the committed offset, so it is rebuilt from
//! its first trade — an identical bar, which `md_bars_1m`'s
//! `ON CONFLICT DO NOTHING` and bot-runtime's bar gate both absorb.

use std::collections::HashMap;

use bus::{PartitionCommit, Position};

/// Positions of everything the aggregator has read, and of every open bar's
/// first trade, per partition.
#[derive(Debug, Default)]
pub struct Checkpoint {
    /// One past the newest record read, per partition.
    next_offset: HashMap<i32, i64>,
    /// Instrument -> position of the first trade of its open bar.
    open_first: HashMap<String, Position>,
    /// Instrument -> the partition its trades arrive on (the partition key is
    /// `instrument_id`, so this never changes).
    partition_of: HashMap<String, i32>,
}

impl Checkpoint {
    /// Record that the trade at `pos` for `instrument_id` was read, and whether
    /// it opened a new bar. Call for every record, including ones the
    /// aggregator refused, so the committed offset can pass them.
    pub fn observe(&mut self, instrument_id: &str, pos: Position, opened_bar: bool) {
        self.advance(pos);
        self.partition_of
            .insert(instrument_id.to_string(), pos.partition);
        if opened_bar {
            self.open_first.insert(instrument_id.to_string(), pos);
        }
    }

    fn advance(&mut self, pos: Position) {
        let next = self
            .next_offset
            .entry(pos.partition)
            .or_insert(pos.offset + 1);
        *next = (*next).max(pos.offset + 1);
    }

    /// `instrument_id`'s open bar was emitted; its trades no longer hold the
    /// committed offset back.
    pub fn bar_emitted(&mut self, instrument_id: &str) {
        self.open_first.remove(instrument_id);
    }

    /// Forget every open bar for which `is_open` no longer holds: a minute the
    /// aggregator closed WITHOUT a bar (`F-25`: no print in it set a price)
    /// never reaches [`bar_emitted`](Self::bar_emitted), and would otherwise
    /// hold the committed offset back until the instrument next traded.
    pub fn retain_open(&mut self, is_open: impl Fn(&str) -> bool) {
        self.open_first.retain(|id, _| is_open(id));
    }

    /// Remember an instrument's partition from a recovered checkpoint, so its
    /// watermark is re-committed even before it trades again.
    pub fn seed_partition(&mut self, instrument_id: &str, partition: i32) {
        self.partition_of
            .entry(instrument_id.to_string())
            .or_insert(partition);
    }

    /// Partitions on which some bar is open.
    pub fn open_partitions(&self) -> Vec<i32> {
        let mut ps: Vec<i32> = self.open_first.values().map(|p| p.partition).collect();
        ps.sort_unstable();
        ps.dedup();
        ps
    }

    /// The partition `instrument_id`'s trades arrive on, once one was read.
    pub fn partition_of(&self, instrument_id: &str) -> Option<i32> {
        self.partition_of.get(instrument_id).copied()
    }

    /// One past the newest record read on `partition`, if any was read.
    pub fn next_offset(&self, partition: i32) -> Option<i64> {
        self.next_offset.get(&partition).copied()
    }

    /// What to commit: per partition read so far, the earlier of "everything
    /// read" and "the first trade of any open bar", carrying the emitted
    /// watermarks of that partition's instruments.
    pub fn commits<'a>(
        &self,
        emitted: impl Iterator<Item = (&'a str, i64)>,
    ) -> Vec<PartitionCommit> {
        let mut marks: HashMap<i32, Vec<(&str, i64)>> = HashMap::new();
        for (id, bucket) in emitted {
            if let Some(p) = self.partition_of.get(id) {
                marks.entry(*p).or_default().push((id, bucket));
            }
        }
        let mut commits: Vec<PartitionCommit> = self
            .next_offset
            .iter()
            .map(|(&partition, &read)| {
                let held = self
                    .open_first
                    .values()
                    .filter(|pos| pos.partition == partition)
                    .map(|pos| pos.offset)
                    .min();
                let mut entries = marks.remove(&partition).unwrap_or_default();
                entries.sort();
                PartitionCommit {
                    partition,
                    next_offset: held.map_or(read, |h| h.min(read)),
                    metadata: encode(&entries),
                }
            })
            .collect();
        commits.sort_by_key(|c| c.partition);
        commits
    }
}

/// `AAPL.US=1704187800000000000;BTC-USD.X=…`. Instrument ids never contain
/// `=` or `;` (see `contracts/registry/instruments.yaml`), so no escaping.
/// One entry is ~30 bytes and entries are bounded by the registry, against the
/// broker's 4096-byte offset-metadata default: roughly 130 instruments per
/// partition before a commit would be refused (and counted).
fn encode(entries: &[(&str, i64)]) -> String {
    entries
        .iter()
        .map(|(id, bucket)| format!("{id}={bucket}"))
        .collect::<Vec<_>>()
        .join(";")
}

/// Parse a commit's metadata back into `(instrument_id, bucket_ns)` pairs.
/// Anything unparseable is skipped: a lost watermark costs at most a repeated
/// bar, while refusing to start would stop every bar.
pub fn decode(metadata: &str) -> Vec<(String, i64)> {
    metadata
        .split(';')
        .filter_map(|entry| {
            let (id, bucket) = entry.split_once('=')?;
            Some((id.to_string(), bucket.parse().ok()?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(partition: i32, offset: i64) -> Position {
        Position { partition, offset }
    }

    #[test]
    fn commit_is_held_at_the_first_trade_of_an_open_bar() {
        let mut cp = Checkpoint::default();
        cp.observe("AAPL.US", at(0, 10), true);
        cp.observe("AAPL.US", at(0, 11), false);
        cp.observe("MSFT.US", at(0, 12), true);
        let c = cp.commits(std::iter::empty());
        assert_eq!(c.len(), 1);
        assert_eq!(c[0].next_offset, 10);

        cp.bar_emitted("AAPL.US");
        assert_eq!(cp.commits(std::iter::empty())[0].next_offset, 12);
        cp.bar_emitted("MSFT.US");
        assert_eq!(cp.commits(std::iter::empty())[0].next_offset, 13);
    }

    /// `F-25`: a minute closed with no bar releases its hold like an emitted
    /// one; a bar still open keeps it.
    #[test]
    fn a_minute_closed_without_a_bar_releases_the_commit() {
        let mut cp = Checkpoint::default();
        cp.observe("AAPL.US", at(0, 10), true);
        cp.observe("MSFT.US", at(0, 12), true);
        cp.retain_open(|id| id == "MSFT.US");
        assert_eq!(cp.commits(std::iter::empty())[0].next_offset, 12);
        cp.retain_open(|_| false);
        assert_eq!(cp.commits(std::iter::empty())[0].next_offset, 13);
    }

    #[test]
    fn partitions_are_independent_and_carry_their_own_watermarks() {
        let mut cp = Checkpoint::default();
        cp.observe("AAPL.US", at(0, 5), true);
        cp.observe("BTC-USD.X", at(1, 40), false);
        cp.seed_partition("ETH-USD.X", 1);
        let emitted = [("BTC-USD.X", 120), ("ETH-USD.X", 60), ("AAPL.US", 60)];
        let c = cp.commits(emitted.into_iter());
        assert_eq!(
            c,
            vec![
                PartitionCommit {
                    partition: 0,
                    next_offset: 5,
                    metadata: "AAPL.US=60".into()
                },
                PartitionCommit {
                    partition: 1,
                    next_offset: 41,
                    metadata: "BTC-USD.X=120;ETH-USD.X=60".into()
                },
            ]
        );
    }

    #[test]
    fn refused_records_still_advance_the_offset() {
        // A trade the aggregator refused (late, replayed) opens no bar but is
        // handled: the commit may pass it.
        let mut cp = Checkpoint::default();
        cp.observe("AAPL.US", at(2, 7), false);
        assert_eq!(cp.next_offset(2), Some(8));
        assert_eq!(cp.commits(std::iter::empty())[0].next_offset, 8);
    }

    #[test]
    fn metadata_round_trips_and_tolerates_garbage() {
        let encoded = encode(&[("AAPL.US", 1_704_187_800_000_000_000), ("BTC-USD.X", -1)]);
        assert_eq!(
            decode(&encoded),
            vec![
                ("AAPL.US".to_string(), 1_704_187_800_000_000_000),
                ("BTC-USD.X".to_string(), -1)
            ]
        );
        assert!(decode("").is_empty());
        assert_eq!(
            decode("x;AAPL.US=nope;MSFT.US=5"),
            vec![("MSFT.US".to_string(), 5)]
        );
    }
}
