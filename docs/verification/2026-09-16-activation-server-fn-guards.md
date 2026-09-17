# Activation server functions get the origin guard and id validation (#118)

**Date:** 2026-09-16 · **Issue:** #118 · **Branch:** `fix/118-activation-guards`

## The defect, confirmed on main (e2580f2)

`services/web-ui/src/api.rs`:

- `activate_version` and `deactivate_strategy` were the only mutating
  `#[server]` functions with no `require_same_origin`. Every other one
  (`login`, `place_order`, `close_position`, `cancel_orders_for_instrument`,
  `admin_panic`, `logout`, and the `bars` GET) calls it first.
- Both spliced the caller-supplied `id` into the core-api path with
  `format!` and no `is_registry_shaped` check, although `strategy` and
  `strategy_promotions` check the same id.

A sweep of the file for other caller-supplied values spliced into a core-api
URL found two more:

- `active_version` (GET) spliced `id` into `/strategies/{id}/active` unchecked.
- `portfolio_history` spliced `period` and `timeframe` into a query string
  unchecked. Its only caller passes the constants `1A` / `1D`.

`strategies` (`is_known_status`), `strategy`, `strategy_promotions`,
`close_position` and `cancel_orders_for_instrument` were already validated.

## Fix

- `activate_version` and `deactivate_strategy` call
  `require_same_origin` first, then build their path through `activate_path` /
  `deactivate_path`. Those use `registry_shaped_strategy_id`, which trims and
  applies the existing `is_registry_shaped`, and error with
  `invalid strategy id`.
- `active_version` validates `id` the same way.
- `portfolio_history` requires both parameters to be non-empty ASCII
  alphanumerics (`invalid portfolio history range`).

core-api's own gates (admin role, CSRF token) are unchanged and remain the
real authority; this restores the outer layer every other mutating proxy has.

## Tests (written first, all failed on the unguarded code)

`api::activation_guard_tests`, following `logout_tests`' pattern:
`CORE_API_URL` is pinned unroutable and the assertion is on the guard's own
message, so a regressed guard's fallthrough can't pass or reach anything.

| Test | On unguarded code |
|---|---|
| `activate_version_refuses_without_a_request_context` | FAILED (fell through to `Ok(Unreachable)`) |
| `deactivate_strategy_refuses_without_a_request_context` | FAILED |
| `a_traversal_id_never_becomes_an_activation_path` | FAILED |
| `active_version_rejects_a_traversal_id_before_any_network_call` | FAILED |
| `portfolio_history_rejects_query_metacharacters_before_any_network_call` | FAILED |

Mutation check on the fix: removing each guard in turn (either origin guard,
the id check, `active_version`'s check, the history check) turns its test red.
All 591 web-ui server tests pass; `cargo fmt --check`, workspace
`clippy -D warnings` and the wasm32 `--features web` clippy are clean.

## Before/after on a real running server

Rig: real `core-api` (`AUTH_ENABLED=false`, no broker credentials, throwaway
Postgres `g118-pg`), the real web-ui server binary built from each tree, and
a logging stand-in between web-ui and core-api that records every request
web-ui forwards. It passes only `/strategies/*` on to core-api and answers
418 to anything else, so a traversal never reached core-api in either run.
Only a nonexistent strategy id was used; core-api answered 403 (admin-only),
so nothing was activated. No paper account was involved. md5 of the two
web-ui binaries differs, and only the branch binary contains the new
`invalid portfolio history range` string.

Requests imitate a cross-site `<form enctype="text/plain">`
(`content-type: text/plain`, `sec-fetch-site: cross-site`,
`origin: https://evil.example`), and this app's own page
(`sec-fetch-site: same-origin`).

**main:**

```
== cross-site activate, unknown id
   web-ui answered: {"Refused":{"status":403,"message":"forbidden"}} [http 200]
   reached proxy: FORWARDED-BY-WEBUI POST /strategies/g118-no-such-strategy/versions/1/activate
   reached proxy:   core-api -> 403 {"error":"forbidden"}
== cross-site deactivate, unknown id
   reached proxy: FORWARDED-BY-WEBUI POST /strategies/g118-no-such-strategy/deactivate
== cross-site activate, traversal id  ("../../admin/panic?")
   reached proxy: FORWARDED-BY-WEBUI POST /admin/panic?/versions/1/activate
== same-origin deactivate, traversal id
   reached proxy: FORWARDED-BY-WEBUI POST /admin/panic?/deactivate
```

The traversal arrives as path `/admin/panic` (the rest is a query string):
exactly the issue's scenario.

**branch:**

```
== cross-site activate, unknown id
   web-ui answered: ... "request rejected" [http 500]
   reached proxy: NOTHING (refused inside web-ui)
== cross-site deactivate, unknown id        -> request rejected, NOTHING forwarded
== cross-site activate, traversal id        -> request rejected, NOTHING forwarded
== same-origin activate, traversal id       -> invalid strategy id, NOTHING forwarded
== same-origin deactivate, traversal id     -> invalid strategy id, NOTHING forwarded
== same-origin activate, unknown id (control)
   reached proxy: FORWARDED-BY-WEBUI POST /strategies/g118-no-such-strategy/versions/1/activate
   reached proxy:   core-api -> 403 {"error":"forbidden"}
```

web-ui's log on the branch:
`rejected cross-origin server-fn call function="activate_version" reason="sec-fetch-site not same-origin"`.

Also on the branch, same-origin: `active_version` with `../../admin/panic?`
→ `invalid strategy id`, nothing forwarded; `portfolio_history` with
`1A&x=y` → `invalid portfolio history range`, nothing forwarded; with
`1A`/`1D` → forwarded as `GET /account/portfolio-history?period=1A&timeframe=1D`
(the control).

## Not changed

- core-api's own admin-role and CSRF checks, which already refused these
  requests when auth is on (why the issue rated exploitability low).
- The screen: a guard refusal is an `Err`, which `strategy_detail.rs` already
  renders as `Failed: …` and follows with a re-read of the active pointer.
