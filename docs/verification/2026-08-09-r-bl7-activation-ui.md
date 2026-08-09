# R-BL7 — activation UI: verification record

**Date:** 2026-08-09
**Rig:** throwaway `postgres:16` (55432) + `cargo run -p core-api`
(`127.0.0.1:8099`, `AUTH_ENABLED=true`, `COOKIE_SECURE=false`,
`SUBMIT_ENABLED=false`) + `dx serve --port 8100`. Real admin session with TOTP.
No broker involved — activation touches no order path.

## The defect this run found

`ActivationPanel` gated its controls on `capabilities.admin_available`. On a
disarmed deployment the panel rendered:

> **Activation is admin-only. Sign in as an admin to change what runs.**

…two lines below a nav header reading **`rbl7admin (admin)`**. The operator was
an admin, and the control was hidden anyway.

**Cause.** `capabilities::admin_available` is `submit_enabled && role == "admin"`
— it describes the **emergency-control surface** (panic, flatten), which is
gated on the submission arm. Activation is not: it lives in the registry router
behind `require_admin` and is mounted independently of `SUBMIT_ENABLED`.

Proven independently by curl during this run — v2 activated successfully with
`SUBMIT_ENABLED=false`, while the UI was hiding the button for it. A working
control, hidden, with a message telling the operator to do the thing they had
already done.

**Fix.** `may_change_activation(role)` reads the **role** from
`GET /auth/me`, never `admin_available`. Pinned by
`activation_rights_come_from_the_role_not_the_submission_arm`.

This is the recurring shape: a guarantee that is real in the code, with nothing
forcing its INPUT to mean what the code assumes.

## Server contract — curl, real admin session

The assumptions the UI encodes, checked against the running server:

| # | Call | Result |
|---|---|---|
| 1 | `GET /strategies/rbl7-demo/active` | `{"version":null}` |
| 2 | `POST .../versions/3/activate` (**Rejected**) | **409** `"version 3 of rbl7-demo is not approved"` |
| 3 | `POST .../versions/2/activate` (Approved) | `200 {"active":true,"version":2}` |
| 4 | `GET .../active` | `{"version":2}` |
| 5 | `POST .../deactivate` | `200 {"active":false,"was_active":true}` |
| 6 | `GET .../active` | `{"version":null}` |

Row 2 is the one that matters: `can_activate` hides the control for
non-Approved versions, and core-api independently refuses with 409. The UI's
rule and the server's rule agree — they were written separately and now they are
known to match.

Every call without the session cookie returned **401**, so the gate is real and
hiding a control is convenience rather than the boundary.

## Through the browser

Seeded `rbl7-demo` with **v3 Rejected, v2 Approved, v1 Approved** — a case that
discriminates.

| Step | Observed |
|---|---|
| Load `/factory/rbl7-demo` | "No version is active. Nothing is running for this strategy." |
| Controls offered | **Activate v2**, **Activate v1** — and **no Activate v3** |
| Click Activate v2 | "Activate rbl7-demo v2? This starts live trading: bot-runtime will run this version and place real orders on the account." |
| Confirm | "v2 is active and will be run by bot-runtime." **Activate v2 disappears**, **Activate v1 remains**, **Deactivate appears** |
| Click Deactivate | "Deactivate rbl7-demo v2? … Any open position is LEFT OPEN, still protected by its broker-held stop — deactivating does not flatten anything." |
| Confirm | Back to "No version is active", Activate v2 returns |

Both confirmation strings rendered verbatim as their unit tests pin them.

## Also verified in passing

**F-BL2** — selecting v1 in the version selector changed the label to "showing
v1 (Approved)" **and** `spec_version` from `0.2` to `0.1`, so it renders a
genuinely different spec rather than relabelling the same one.

**R-BL6's drift alarm**, live against `GET /strategies/drift`:

| State | Response |
|---|---|
| Active, no beat ever | `kind: never_deployed` — the defect R-BL6 exists to catch |
| Beat recorded | `drifted: []` |
| Beat aged past 180s | `kind: stale`, `last_beat_age_secs: 3600` — the died-pod case |

## Not a defect, though it looked like one

Before the client bundle was built, the login form submitted as a **native GET**
and put the password in the URL. That was entirely an artifact of `dx serve`
having built only the server — `public/` had no `index.html` and no wasm, so
nothing hydrated. Once `dx build --platform web` produced the client, the button
disabled itself client-side and no navigation occurred. **The form is fine.**
Recorded because it looked alarming and cost time twice.

## Rig gotchas worth keeping

- `dx serve` can start with a **server-only** build ("Build completed
  successfully in 680ms", `public/` holding only `assets`). Run
  `dx build --platform web` first, or every page is an un-hydrated SSR shell.
- A dying `dx` instance makes the next one fail to bind its internal port; dx
  retries and recovers, but the first `ERROR ... Address already in use` in the
  log is a red herring.
- Zsh does not word-split unquoted `$VARS`, so building curl flags in a variable
  silently sends one mangled argument — every call came back `401` until the
  flags were passed explicitly.

## Still not verified

**R-BL6's controller on a cluster** — untouched by this run, which used no k3d.
That remains the single open engineering item.
