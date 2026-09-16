# One CAPTURE_PATH, several feeds, an intact capture (#111)

**Date:** 2026-09-16 · **Issue:** #111

## Defect

The equity trade feed, the crypto trade feed and the broker order stream each
read `CAPTURE_PATH` and each called `CaptureWriter::create`, which is
`File::create`: every open truncated the file and kept its own write offset.
The feeds overwrote each other's frames, so a capture taken with more than one
feed enabled — the PROVENANCE.md broker recipe also starts the equity feed —
came out with lines lost and lines spliced into each other.

## Fix

`CaptureWriter::open` (renamed from `create`, whose name no longer describes
it) keeps one process-wide append-mode handle per path. Every writer for the
path shares it, and a frame is written as one whole line under its lock and
flushed. An existing file is appended to rather than truncated, so a restart no
longer wipes the previous run's capture.

## Evidence

Unit test `writers_sharing_one_path_never_clobber_or_interleave` (3 writers ×
200 frames of ~20 KiB, i.e. past `BufWriter`'s buffer) on origin/main:

```
left: [0, 0, 200]   right: [200, 200, 200]
```

`reopening_a_capture_appends_rather_than_truncates` on origin/main: `left: 1,
right: 2`. Both pass on this branch; switching `append` back to `truncate`
fails the second.

Real `feed-handlers` binary, equity and crypto feeds both pointed at a local
fake Alpaca websocket (`ws://127.0.0.1`, dummy credentials, no vendor
connection), one `CAPTURE_PATH`, a throwaway Redpanda, 15 s:

```
origin/main: intact lines per source: {'alpaca': 292, 'alpaca_crypto': 18}  corrupt lines: 3
this branch: intact lines per source: {'alpaca_crypto': 300, 'alpaca': 300}  corrupt lines: 0
```

## Review follow-up: the handle is keyed by the file

The shared-handle map is keyed by `std::fs::canonicalize(path)` (after opening,
so the file exists), not by the spelling the caller passed: a relative path, a
`./`-laden path and a symlink reach one handle.
`every_spelling_of_one_file_shares_one_handle` fails when the key is the path as
given.
