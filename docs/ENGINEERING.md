# How this repo is engineered

The codebase is written almost entirely by AI coding agents working in
parallel sessions, directed by one engineer. This file describes the process
that makes that safe for software that moves money — what gates machine-written
code, where the truth lives, and what has gone wrong. It is a description, not
a rulebook: the binding rules are in `CLAUDE.md`.

## The shape

- **One engineer, many sessions.** Work is sliced into tasks small enough for
  a session to carry end to end (design → implementation → live verification
  → record). Sessions run concurrently on independent slices. The repo, not
  any session's memory, is the shared state.
- **A constitution file.** `CLAUDE.md` is loaded into every session. It holds
  the non-negotiable principles, the legacy lessons, the stack, the test
  gates, and a "Do not" list. Decisions recorded there are records, not
  suggestions: a session does not re-derive them. When a decision changes,
  the edit lands there first.
- **Design before code.** Non-trivial work gets a spec in
  `docs/superpowers/specs/` (the design and its reasoning) and a plan in
  `docs/superpowers/plans/` (ordered tasks, each with its global constraints
  restated, so an executing session cannot drift from them). The decision log
  `docs/architecture/DECISIONS.md` records the durable outcomes.
- **Prompts and configuration are data.** Agent prompts are hot-reloaded files
  under `services/agent-runner/prompts/`, never compiled in; LLM providers are
  config behind an internal router; arming is an overlay value, never a code
  branch.

## What gates machine-written code

Machine-generated code is treated as untrusted until it passes gates that do
not depend on the generator's judgment.

1. **The compiler and the lints.** `clippy -D warnings` is the CI gate; money
   is `rust_decimal` everywhere; errors are `thiserror` in libraries and
   `anyhow` only at binary edges. A large share of what an agent gets wrong is
   a type error here.
2. **Contracts first.** `contracts/` (protos, the strategy-spec JSON Schema,
   the instrument registry) is the source of truth. Changes within a topic
   version are additive-only; CI checks it (`scripts/check_proto_additive.py`,
   `scripts/validate_contracts.py`).
3. **Structural invariants checked by scripts.** The broker client can be
   linked from exactly three crates; `scripts/check_vendor_isolation.py`
   fails CI if a fourth gains it. Writing that check found `agent-runner`
   already linking the broker client transitively through the backtester.
   `scripts/assert_disarmed.py` and `scripts/check_overlay_policy.py` hold
   the arming invariants on the overlays.
4. **Golden replay from captured real wire frames.** Fixtures are recorded
   vendor payloads, never hand-written. The old system's fabricated fixtures
   stayed green while real frames failed; this one's CI refuses to regenerate
   a capture on its own.
5. **Property tests on the risk engine**, and determinism tests that a spec
   decides identically in backtest and live.
6. **Live paper verification, mandatory.** Any change to the order path, the
   broker integration, or a UI surface that can mutate account state is not
   done until it has run against the live Alpaca paper account, with the
   account left flat. A green test suite is explicitly *not* evidence: all
   of `cargo test`, clippy and the WASM build passed while every authed route
   crashed on a cold page load, for two entire slices. Sessions without broker
   keys drive this through the `paper-run` workflow: a push to the `paper-run`
   branch runs named scenarios on the paper host, as the service principal,
   with broker truth read from the paper API.

## Where the truth lives, in order

1. **A verification record** (`docs/verification/`, ~95 of them). Each is a
   dated account of a live run: what was measured, the exact evidence, what
   failed, what was left. When a record and a doc disagree, the record wins —
   it is the only one of them that is evidence rather than a summary.
2. **The code and its tests.**
3. **`CLAUDE.md`, `PLAN.md`, `docs/BACKLOG.md`** — maintained summaries. Every
   defect in the backlog has an id (`F-23`, `SB-1`), what breaks, how it is
   reached, and either a fix with a verification record or an explicit
   operator decision to accept it and why.
4. **The architecture docs** — the shape and reasoning. Corrected in place
   with a dated note when found wrong, so the correction and the old claim
   are both visible.

## What has gone wrong, and what changed

The process is shaped by its own failures, several of which are recorded in
the files above rather than smoothed over.

- **The status line lied for 881 commits.** `CLAUDE.md` said "fresh scaffold,
  no phase 0 work has started" from July to October while four phases
  shipped. Any session that believed it would have re-scaffolded work that
  existed. The fix was a correction in place with the dates and the count,
  and a standing instruction to keep the line current.
- **A rule asserted something five reports repeated and none re-tested.**
  `CLAUDE.md` said the account was not short-enabled and told every report
  to say so; a live check showed it was. The rule now carries the evidence,
  the date, and an instruction not to reinstate the old claim.
- **Two sources of truth, repeatedly.** The legacy system's ledger quantity
  exceeded what the broker would sell, because crypto buys are fee-shaved in
  kind; fabricated fixtures carried an `event_id` the real stream never
  sends, so every non-fill order event was silently dropped while tests were
  green; a backlog grew three contradictory entries in one session. The responses
  are structural: one order path, one interpreter, one fold for the ledger,
  additive-only contracts, captured fixtures, and a backlog rule that a
  closed entry moves rather than lingers.
- **Green CI while the product was broken.** Hence the live-paper gate above,
  and the `paper-run` workflow so that a session without credentials can
  still meet it.
- **The architecture doc described a guarantee that did not exist.**
  `docs/architecture/OVERVIEW.md` said NetworkPolicies kept bots from the broker; there were
  none. The invariant actually held at build time through the dependency
  graph. The doc was corrected in place, the build-time check was made a CI
  script, and the runtime half was then built (`F-16`) and is proven on every
  devbox deploy.

## Why Rust, why this much ceremony

This is a swing-trading platform, not an HFT one: the hot path budgets tens
of milliseconds tick-to-bot and a conflated ~250 ms tick-to-pixel, and bots
act on 1-minute bars. Rust was chosen for determinism, explicit money types,
and the compiler as a gate on machine-written code, not for microseconds.
The ceremony — contracts,
goldens, property tests, live records — is what lets one engineer direct
parallel AI sessions on a system that holds real positions without reading
every line they write.
