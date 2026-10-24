//! F-44 D slice 3: the scan dry run, both funnels replayed over past
//! sessions with no core-api and no order path, and `compare` against the
//! stored ideas. A second binary in the idea-scout package, so its vendor
//! reads stay behind context-sources as the scout's do; it ships in
//! idea-scout's image (`deploy/build/Dockerfile.services` SERVICE_BINS,
//! ci.yml's `images` matrix) for the paper-run harness's idea-scout mode.
//!
//! Placeholder: the image builds with this name before the tool exists.
//! It reads no argument and no environment, makes no call, and exits 2
//! with its usage.

use std::process::ExitCode;

fn main() -> ExitCode {
    eprintln!(
        "usage: idea_scan_dryrun run --from DATE --to DATE [--twice] [--explain SESSION:SYMBOL]... | compare --log FILE --ideas FILE [--out FILE] (not built yet)"
    );
    ExitCode::from(2)
}
