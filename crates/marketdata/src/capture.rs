//! NDJSON raw-payload capture format shared by the feed-handler tee and
//! `tools/replay`. One [`CapturedFrame`] per line: the raw vendor websocket
//! Text frame verbatim, our receive clock, and the source that selects the
//! normalizer on replay. Capture favors durability over throughput — every
//! frame is flushed as it's written, never batched.

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};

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
///
/// One `CAPTURE_PATH` is shared by every feed in the process (equities,
/// crypto trades, the broker stream — told apart by `source`). Each used to
/// `File::create` it: every open truncated the file and wrote at its own
/// offset, so the feeds overwrote each other's frames (#111). Now every
/// writer for a path shares ONE append-mode handle, and a frame is written
/// under its lock as a whole line, so lines neither clobber nor interleave.
#[derive(Clone)]
pub struct CaptureWriter {
    file: SharedFile,
}

type SharedFile = Arc<Mutex<BufWriter<File>>>;

/// The process-wide open handle per capture path. Keyed by the path as given:
/// every feed reads the same `CAPTURE_PATH` string.
fn shared_handles() -> &'static Mutex<HashMap<PathBuf, SharedFile>> {
    static HANDLES: OnceLock<Mutex<HashMap<PathBuf, SharedFile>>> = OnceLock::new();
    HANDLES.get_or_init(Default::default)
}

impl CaptureWriter {
    /// Open the capture file at `path` for appending, creating it if absent.
    /// Opening a path this process already has open returns a writer onto the
    /// same handle. An existing file is appended to, never truncated, so a
    /// restart keeps what the previous run captured.
    pub fn open(path: impl AsRef<Path>) -> std::io::Result<Self> {
        let mut handles = shared_handles().lock().unwrap_or_else(|e| e.into_inner());
        // Open (creating) first, so the path exists to be canonicalized: the
        // map is keyed by the file, not by how a caller spelled it, so
        // `./cap.ndjson`, `cap.ndjson` and a symlink to it share one handle.
        let opened = OpenOptions::new()
            .create(true)
            .append(true)
            .open(path.as_ref())?;
        let key = std::fs::canonicalize(path.as_ref())?;
        if let Some(file) = handles.get(&key) {
            return Ok(Self { file: file.clone() });
        }
        let file = Arc::new(Mutex::new(BufWriter::new(opened)));
        handles.insert(key, file.clone());
        Ok(Self { file })
    }

    /// Write one frame as an NDJSON line and flush immediately.
    pub fn write_frame(&self, frame: &CapturedFrame) -> std::io::Result<()> {
        let mut line = frame.to_ndjson_line();
        line.push('\n');
        // A poisoned lock means another feed panicked mid-write; the handle
        // itself is still a valid file, and capture is best-effort telemetry.
        let mut file = self.file.lock().unwrap_or_else(|e| e.into_inner());
        file.write_all(line.as_bytes())?;
        file.flush()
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
            let writer = CaptureWriter::open(&path).unwrap();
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

    /// #111: the equity, crypto and broker feeds each open `CAPTURE_PATH`.
    /// Every frame any of them writes must come back out as its own intact
    /// line, including frames larger than a `BufWriter`'s buffer, which reach
    /// the file in their own `write` rather than inside a buffered batch.
    #[test]
    fn writers_sharing_one_path_never_clobber_or_interleave() {
        const WRITERS: usize = 3;
        const FRAMES: usize = 200;
        let path = scratch_path("shared");
        let writers: Vec<CaptureWriter> = (0..WRITERS)
            .map(|_| CaptureWriter::open(&path).unwrap())
            .collect();

        std::thread::scope(|s| {
            for (w, writer) in writers.into_iter().enumerate() {
                s.spawn(move || {
                    for i in 0..FRAMES {
                        let frame = CapturedFrame {
                            source: format!("feed{w}"),
                            ts_recv_ns: i as i64,
                            // ~20 KiB: well past BufWriter's 8 KiB buffer.
                            payload: format!("[{}]", "x".repeat(20_000)),
                        };
                        writer.write_frame(&frame).unwrap();
                    }
                });
            }
        });

        let file = File::open(&path).unwrap();
        let mut per_writer = [0usize; WRITERS];
        for line in BufReader::new(file).lines() {
            let frame = CapturedFrame::from_ndjson_line(&line.unwrap())
                .expect("every line is one intact frame");
            let w: usize = frame.source.trim_start_matches("feed").parse().unwrap();
            per_writer[w] += 1;
        }
        assert_eq!(per_writer, [FRAMES; WRITERS]);
        std::fs::remove_file(&path).unwrap();
    }

    fn forget_shared(path: &Path) {
        let key = std::fs::canonicalize(path).unwrap();
        shared_handles().lock().unwrap().remove(&key);
    }

    /// The shared handle is keyed by the file, not the spelling: a relative
    /// path, a `./`-laden one and a symlink all reach the same handle.
    #[test]
    fn every_spelling_of_one_file_shares_one_handle() {
        let path = scratch_path("spellings");
        let dir = path.parent().unwrap();
        let name = path.file_name().unwrap();
        let dotted = dir.join(".").join(name);
        let link = scratch_path("spellings-link");
        let a = CaptureWriter::open(&path).unwrap();
        std::os::unix::fs::symlink(&path, &link).unwrap();
        let b = CaptureWriter::open(&dotted).unwrap();
        let c = CaptureWriter::open(&link).unwrap();
        assert!(Arc::ptr_eq(&a.file, &b.file), "./ spelling");
        assert!(Arc::ptr_eq(&a.file, &c.file), "symlink");
        std::fs::remove_file(&link).unwrap();
        std::fs::remove_file(&path).unwrap();
    }

    /// A restart must not wipe what an earlier run captured.
    #[test]
    fn reopening_a_capture_appends_rather_than_truncates() {
        let path = scratch_path("reopen");
        let frame = |n| CapturedFrame {
            source: "alpaca".into(),
            ts_recv_ns: n,
            payload: "[]".into(),
        };
        CaptureWriter::open(&path)
            .unwrap()
            .write_frame(&frame(1))
            .unwrap();
        // Forget the process-wide handle, as a restarted process would.
        forget_shared(&path);
        CaptureWriter::open(&path)
            .unwrap()
            .write_frame(&frame(2))
            .unwrap();
        let lines = BufReader::new(File::open(&path).unwrap()).lines().count();
        assert_eq!(lines, 2);
        std::fs::remove_file(&path).unwrap();
    }
}
