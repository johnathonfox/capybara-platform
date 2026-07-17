//! Historical bar ingestion: the `BarSource` trait + the NDJSON file
//! reader. Bar rows ARE `spec_engine::Bar` directly — the backtester feeds
//! the interpreter the exact same type the live runtime does (no parallel
//! bar type, no conversion step). Money is never a float: NDJSON OHLCV
//! fields are decimal strings, parsed via `marketdata::decimal::parse_decimal`
//! at the boundary, never through `f64` (CLAUDE.md, docs/legacy/LESSONS.md).

use std::fs::File;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use marketdata::decimal::{parse_decimal, MoneyError};
use serde::Deserialize;
use spec_engine::Bar;
use thiserror::Error;

#[derive(Debug, Error)]
#[allow(dead_code)]
pub enum BarSourceError {
    #[error("opening bars file {path}: {source}")]
    Open {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("reading bars file: {0}")]
    Io(#[from] std::io::Error),
    #[error("line {line}: invalid bar JSON: {source}")]
    Json {
        line: usize,
        #[source]
        source: serde_json::Error,
    },
    #[error("line {line}: invalid decimal field {field}: {source}")]
    Decimal {
        line: usize,
        field: &'static str,
        #[source]
        source: MoneyError,
    },
}

/// Yields 1m `Bar` rows in timestamp order for one symbol. v1 has a single
/// file-backed impl (`NdjsonBarSource`); a Timescale-backed impl is a
/// documented fast-follow (design doc, "Out of scope").
#[allow(dead_code)]
pub trait BarSource {
    fn bars(&self) -> Result<Vec<Bar>, BarSourceError>;
}

/// Reads one JSON bar per line from a file:
/// `{"ts_ns":..,"open":"..","high":"..","low":"..","close":"..","volume":".."}`.
/// A blank line is skipped; any other malformed line is a hard error — a
/// backtest over silently-dropped bars would misrepresent the strategy.
#[allow(dead_code)]
pub struct NdjsonBarSource {
    path: PathBuf,
}

impl NdjsonBarSource {
    #[allow(dead_code)]
    pub fn new(path: impl AsRef<Path>) -> Self {
        Self {
            path: path.as_ref().to_path_buf(),
        }
    }
}

impl BarSource for NdjsonBarSource {
    fn bars(&self) -> Result<Vec<Bar>, BarSourceError> {
        let file = File::open(&self.path).map_err(|source| BarSourceError::Open {
            path: self.path.display().to_string(),
            source,
        })?;
        parse_ndjson(BufReader::new(file))
    }
}

/// One raw NDJSON bar row — OHLCV fields are decimal strings on the wire,
/// never JSON numbers, so the parse path never touches `f64`.
#[derive(Debug, Deserialize)]
#[allow(dead_code)]
struct RawBar {
    ts_ns: i64,
    open: String,
    high: String,
    low: String,
    close: String,
    volume: String,
}

impl RawBar {
    fn into_bar(self, line: usize) -> Result<Bar, BarSourceError> {
        Ok(Bar {
            open: parse_field(&self.open, "open", line)?,
            high: parse_field(&self.high, "high", line)?,
            low: parse_field(&self.low, "low", line)?,
            close: parse_field(&self.close, "close", line)?,
            volume: parse_field(&self.volume, "volume", line)?,
            ts_ns: self.ts_ns,
        })
    }
}

fn parse_field(
    raw: &str,
    field: &'static str,
    line: usize,
) -> Result<rust_decimal::Decimal, BarSourceError> {
    parse_decimal(raw).map_err(|source| BarSourceError::Decimal {
        line,
        field,
        source,
    })
}

/// Parse NDJSON bar rows from any buffered reader — split out from
/// `NdjsonBarSource::bars` so tests can feed an in-memory `&[u8]` (which
/// implements `BufRead`) instead of touching the filesystem.
#[allow(dead_code)]
pub(crate) fn parse_ndjson(reader: impl BufRead) -> Result<Vec<Bar>, BarSourceError> {
    let mut out = Vec::new();
    for (idx, line) in reader.lines().enumerate() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let raw: RawBar = serde_json::from_str(&line).map_err(|source| BarSourceError::Json {
            line: idx + 1,
            source,
        })?;
        out.push(raw.into_bar(idx + 1)?);
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_ndjson_bars_into_spec_engine_bar_rows_skipping_blank_lines() {
        let ndjson = "{\"ts_ns\":1000,\"open\":\"10.00\",\"high\":\"10.50\",\"low\":\"9.90\",\"close\":\"10.25\",\"volume\":\"100\"}\n\
                       \n\
                       {\"ts_ns\":2000,\"open\":\"10.25\",\"high\":\"10.75\",\"low\":\"10.10\",\"close\":\"10.60\",\"volume\":\"150\"}\n";

        let bars = parse_ndjson(ndjson.as_bytes()).unwrap();

        assert_eq!(bars.len(), 2);
        assert_eq!(bars[0].ts_ns, 1000);
        assert_eq!(bars[0].open, parse_decimal("10.00").unwrap());
        assert_eq!(bars[0].high, parse_decimal("10.50").unwrap());
        assert_eq!(bars[0].low, parse_decimal("9.90").unwrap());
        assert_eq!(bars[0].close, parse_decimal("10.25").unwrap());
        assert_eq!(bars[0].volume, parse_decimal("100").unwrap());
        assert_eq!(bars[1].ts_ns, 2000);
        assert_eq!(bars[1].close, parse_decimal("10.60").unwrap());
    }

    #[test]
    fn rejects_a_line_with_an_invalid_decimal_field() {
        let ndjson = "{\"ts_ns\":0,\"open\":\"not-a-number\",\"high\":\"1\",\"low\":\"1\",\"close\":\"1\",\"volume\":\"1\"}\n";
        let err = parse_ndjson(ndjson.as_bytes()).unwrap_err();
        assert!(matches!(
            err,
            BarSourceError::Decimal {
                line: 1,
                field: "open",
                ..
            }
        ));
    }
}
