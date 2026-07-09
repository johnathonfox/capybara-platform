//! NDJSON raw-payload capture format shared by the feed-handler tee and
//! `tools/replay`. One [`CapturedFrame`] per line: the raw vendor websocket
//! Text frame verbatim, our receive clock, and the source that selects the
//! normalizer on replay. Capture favors durability over throughput — every
//! frame is flushed as it's written, never batched.

use std::fs::File;
use std::io::{BufWriter, Write};
use std::path::Path;

use serde::{Deserialize, Serialize};

/// One captured vendor frame. `payload` is the raw websocket Text frame
/// verbatim (not re-serialized); `ts_recv_ns` is our receive clock at capture
/// time, which replay stamps back as `ts_recv_ns` so replayed messages match
/// and it can drive 1x pacing; `source` selects the normalizer on replay
/// (e.g. `"alpaca"`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CapturedFrame {
    pub source: String,
    pub ts_recv_ns: i64,
    pub payload: String,
}

impl CapturedFrame {
    /// Serialize to one NDJSON line (no trailing newline).
    pub fn to_ndjson_line(&self) -> String {
        // A `CapturedFrame` is always representable as JSON (plain String/i64
        // fields), so this cannot fail in practice.
        serde_json::to_string(self).expect("CapturedFrame always serializes")
    }

    /// Parse a single NDJSON line back into a `CapturedFrame`.
    pub fn from_ndjson_line(line: &str) -> Result<Self, serde_json::Error> {
        serde_json::from_str(line)
    }
}

/// Appends [`CapturedFrame`]s as NDJSON to a file, flushing after every write
/// so a crash loses at most the in-flight frame, never a buffered batch.
pub struct CaptureWriter {
    writer: BufWriter<File>,
}

impl CaptureWriter {
    /// Create (or truncate) the capture file at `path`.
    pub fn create(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let file = File::create(path)?;
        Ok(Self {
            writer: BufWriter::new(file),
        })
    }

    /// Write one frame as an NDJSON line and flush immediately.
    pub fn write_frame(&mut self, frame: &CapturedFrame) -> std::io::Result<()> {
        self.writer.write_all(frame.to_ndjson_line().as_bytes())?;
        self.writer.write_all(b"\n")?;
        self.writer.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{BufRead, BufReader};
    use std::sync::atomic::{AtomicU64, Ordering};

    fn scratch_path(name: &str) -> std::path::PathBuf {
        static COUNTER: AtomicU64 = AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!(
            "marketdata-capture-test-{name}-{}-{n}.ndjson",
            std::process::id()
        ))
    }

    #[test]
    fn round_trips_a_frame_through_ndjson() {
        let frame = CapturedFrame {
            source: "alpaca".to_string(),
            ts_recv_ns: 1_704_187_800_500_000_000,
            payload: r#"[{"T":"t","S":"AAPL","p":140.5}]"#.to_string(),
        };
        let line = frame.to_ndjson_line();
        assert!(!line.contains('\n'));
        let parsed = CapturedFrame::from_ndjson_line(&line).unwrap();
        assert_eq!(parsed, frame);
    }

    #[test]
    fn writer_produces_a_readable_ndjson_file() {
        let path = scratch_path("writer");
        let frames = vec![
            CapturedFrame {
                source: "alpaca".to_string(),
                ts_recv_ns: 1,
                payload: r#"[{"T":"success","msg":"connected"}]"#.to_string(),
            },
            CapturedFrame {
                source: "alpaca".to_string(),
                ts_recv_ns: 2,
                payload: r#"[{"T":"t","S":"AAPL","p":140.5,"s":10}]"#.to_string(),
            },
        ];

        {
            let mut writer = CaptureWriter::create(&path).unwrap();
            for frame in &frames {
                writer.write_frame(frame).unwrap();
            }
        }

        let file = File::open(&path).unwrap();
        let lines: Vec<String> = BufReader::new(file)
            .lines()
            .collect::<std::io::Result<_>>()
            .unwrap();
        assert_eq!(lines.len(), frames.len());
        for (line, expected) in lines.iter().zip(&frames) {
            let parsed = CapturedFrame::from_ndjson_line(line).unwrap();
            assert_eq!(&parsed, expected);
        }

        std::fs::remove_file(&path).unwrap();
    }
}
