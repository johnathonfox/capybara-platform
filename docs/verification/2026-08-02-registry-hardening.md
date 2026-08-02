# Registry hardening — live verification (2026-08-02)

Branch `registry-hardening`. Closes **R-BL1** (a non-admin human session could
forge a strategy approval), plus the copy half of **R-BL2** and the version
half of **F-BL5**.

## What this run is, and is not

**Not a paper-account run, and it did not need to be.** The `/strategies`
routes never reach Alpaca — the registry is independent of the submission arm
(`main.rs` mounts it on the pool alone), and the whole run booted with the
submission arm disabled. **Zero broker contact, zero orders, nothing to leave
flat.** CLAUDE.md's mandatory live-paper gate covers the order path, the broker
integration, and UI surfaces that mutate account state; this change is none of
those.

It *was* run live rather than trusted to tests, because the risky part is the
composition of `require_auth` → `require_registry_writer` inside the real
`main.rs` router — precisely the class of thing that passes `cargo test` and
fails on a real request. Two entire slices once shipped with every authed route
crashing on cold load while all offline gates were green.

## Rig

- Throwaway `postgres:16` (`docker run`, port 55432), destroyed afterwards.
- `cargo run -p core-api` on `127.0.0.1:8099`, `AUTH_ENABLED=true`,
  `COOKIE_SECURE=false`, a synthetic `BOT_SERVICE_TOKEN`. No Redpanda, no
  Redis, no k3d/Tilt/Compose. Kafka connection errors in the log are expected
  and irrelevant to these routes.
- Operator bootstrapped through the real flow: `POST /auth/setup` →
  `/auth/mfa/confirm` → `/auth/login`, with TOTP codes minted from the
  enrollment secret (stdlib SHA1/6/30, matching core-api's `totp-rs` defaults).
- The role was flipped in the database between rungs and the session
  re-established, so rungs 1 and 2 differ **only** in `users.role`.

Script: `scratchpad/verify.sh` (session-local, not committed). No credential
value was printed at any point; the cookie jars were deleted and the database
container destroyed at teardown.

## Rungs — 11 of 11 passed

| # | Rung | Expected | Got |
|---|------|----------|-----|
| 1 | `POST /strategies` as an **admin** session | 201 | 201 |
| 2 | `POST /strategies` as a **trader** session | 403 | 403 |
| 2 | `POST .../versions/1/promotion` `{"verdict":"Pass"}` as **trader** | 403 | 403 |
| 3 | `GET /strategies?status=candidate` as **trader** | 200 | 200 |
| 3 | `GET /strategies/btc-reversion-v1` as **trader** | 200 | 200 |
| 3 | `GET /strategies/btc-reversion-v1/promotions` as **trader** | 200 | 200 |
| 4 | `POST /strategies` with the **service token** | 201 | 201 |
| 4 | `POST .../promotion` with the **service token** | 200 | 200 |
| 5 | `POST /strategies` **unauthenticated** | 401 | 401 |

**Why rung 1 is the important one.** It is the control. Same session flow, same
CSRF token, same request body, same route — differing only in the role stored
in the database — and it answers 201 where rung 2 answers 403. Without it, a
403 in rung 2 would be equally consistent with the gate refusing *everything*.
Rung 4 closes the other side: the principal `agent-runner` and
`tools/promote --submit` actually present still writes, so the fix does not
break the legitimate caller.

Rung 5 confirms the layering order is right: an anonymous request is stopped by
`require_auth` with 401 and never reaches the writer gate, so the two guards
are not collapsed into one another.

## A false start worth recording

The first run reported 7 failures. **None of them were the gate.** `ConfirmReq`
requires `password` as well as `username` and `code`, which I had omitted, so
MFA enrollment 422'd, every login failed, and all six session-based rungs
returned 401 — which looks exactly like a gate refusing everyone. The seventh
was a 404 from using `btc-reversion` when the example spec's id is
`btc-reversion-v1`.

Both were harness bugs, and the table above is the corrected run. Recorded
because a 401 wall is easy to misread as evidence about the thing under test.

## Offline gates

- `cargo test --workspace` — **1362 passed**, exit 0.
- `cargo clippy --workspace --all-targets -- -D warnings` — exit 0.
- `cargo fmt --all --check` — exit 0 (run bare; a pipe would mask it).
- `cargo check -p web-ui --target wasm32-unknown-unknown` — exit 0.
- Postgres-gated: `cargo test -p core-api --test strategy_registry_http_it --
  --ignored --test-threads=1` — **10 passed**, including the 7 pre-existing
  tests now flowing through the gate as `service`.

That last suite matters more than its size suggests: it is `#[ignore]`d, so a
normal `cargo test --workspace` would have stayed green while every write in it
403'd. It was run explicitly.

## Not proven

- **The verdict is still self-asserted.** Rung 4 posts `{"verdict":"Pass"}`
  with the service token and it is accepted, because core-api parses only that
  string and stores the rest as opaque jsonb. `agent-runner` holds the same
  token as `tools/promote`. Filed as **R-BL4**; read it before treating the
  promotion gauntlet as unbypassable.
- **No browser was involved.** The R-BL2 copy note and the F-BL5 version chip
  compile and the workspace suite is green, but neither was rendered in a
  browser in this run — they sit behind T-BL1 (nothing renders an rsx tree in
  any test) like every other web-ui surface.
- **Role values beyond `admin`/`trader`/`service` were not exercised live.**
  `may_write` is exhaustively unit-tested, including case and whitespace
  near-misses; live coverage is the three roles above.
