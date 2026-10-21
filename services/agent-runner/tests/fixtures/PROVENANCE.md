# agent-runner fixtures: provenance

Captured from core-api on the paper host (`capybara-paper`), never written
by hand (CLAUDE.md: golden fixtures are captured real frames).

| File | Captured | Request | Status | How |
|---|---|---|---|---|
| `idea_run_saiq.json` | 2026-10-21T14:18:23Z | `GET /ideas/idea_b4d026cac67a4a75b84f20fe0cae59f5` | 200 | paper-run `idea-runs`, run 39615707726 (job 119276030634) |
| `idea_run_gm.json` | 2026-10-21T14:18:23Z | `GET /ideas/idea_0a31bb5c7d824403b3cfd585531b72bf` | 200 | same run |

Each file is a whole response body, exactly as sent, plus the newline the log
adds. The host printed each body on one line with the sha256 of those bytes,
and each file matched before it was committed:
`0068dd7c…d57c57` (SAIQ, 11,916 bytes) and `29d95059…710430` (GM,
11,055 bytes).

Both are committee runs from the 2026-10-21 scan (session 2026-10-20), and
the research manager rejected both with `no_trade` (F-44):

- **SAIQ**: run 120, context 121, not shortable. The worker had no macro
  note for the session yet, so this run wrote one: its transcript holds an
  `idea_macro` turn.
- **GM**: run 123, context 120, shortable. It reused the session's cached
  macro note, so its transcript has no macro turn (`committee::MacroCache`).

The tests use them through `ideas::replay` (`tests/ideas_committee.rs`). The
body carries the context's columns but not its `payload`, which only the
claim returns, so a test's `Claimed` has an empty payload. The header's
price-source line then differs from the one the committee read (`brief::price_source`
falls back when the snapshot is absent); the tests check the reports and the
debate, which the transcript holds whole.
