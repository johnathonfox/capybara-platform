# Operator bootstrap (one-time, per deployment)

Creates the single operator account this platform runs as (CLAUDE.md
principle #9 — one broker account, one operator) and enrolls its TOTP
authenticator.

**Use the first-run wizard.** Since 2026-10-04, a deployment with no accounts
offers it in the UI: the sign-in page shows "Set up the first account", which
opens `/setup`. There you choose a username and password, scan a QR code with
your authenticator app, and confirm with the current code. It calls the same
`POST /auth/setup` and `POST /auth/mfa/confirm` endpoints described below.
core-api's public `GET /auth/setup-status` tells the UI whether to offer it
(`{"setup_required": true}` only while the `users` table is empty).

The curl procedure below remains for **recovery and headless setups**: a
setup that created the account but never confirmed it (the wizard will not
offer itself again once any row exists), or a deployment without the UI.

Every request/response shape and status code below is read directly off
`services/core-api/src/auth/http.rs` (and `auth/totp.rs`, `auth/ratelimit.rs`,
`auth/config.rs`) — not inferred from the old React client. Where this file
says a response looks a certain way, that's the handler, not a guess.

**Every credential below is a placeholder.** Do not paste a real password,
secret, or TOTP code into a terminal history, a chat log, or this file. Treat
your shell history as sensitive once you've run these commands for real —
`history -d` the setup/confirm lines afterward if your shell keeps one.

## Prerequisites

- core-api reachable at some base URL — `$CORE_API` below (e.g.
  `http://localhost:8080` for a local run, or the in-cluster/port-forwarded
  address for a k3d/k3s deployment).
- `AUTH_ENABLED` must be true on that core-api (it defaults to true — see
  `auth/config.rs`). If it's false, the entire `/auth/*` surface is **absent,
  not unguarded** — `main.rs`'s `(false, _)` arm never calls
  `auth_http::build_router` at all, so `/auth/setup` and friends 404 rather
  than answering unauthenticated. There is no bootstrap possible with auth
  disabled; every step below assumes it's on.
- **A 404 on `/auth/setup` has two causes, not one.** `main.rs` builds an empty
  router on *both* `(false, _)` — auth disabled, above — and `(true, None)`:
  auth **enabled** but no database reachable. The second is the more likely one
  in practice, because a fresh deployment is exactly when Postgres may not be
  up yet, and it looks identical from the client. If `AUTH_ENABLED` is already
  true and you still get a 404, check core-api's startup log for the database
  connection before touching the auth config — the log distinguishes the two
  arms even though the HTTP response does not.
- An authenticator app that accepts either a scanned QR code or a manually
  entered base32 secret (Google Authenticator, Authy, 1Password, etc.). This
  procedure has no QR code to scan — see "Enrolling the authenticator" below
  for both options.
- **Or, with no phone in the loop** (the usual case when you are bootstrapping
  over SSH on a headless host): any RFC 6238 TOTP tool works, because core-api
  uses stock parameters — SHA1, 6 digits, 30-second step (`auth/totp.rs`). For
  example `oathtool --totp -b '<BASE32-SECRET>'` prints the current code.
  A code produced this way is a real credential: do not leave it, or the
  secret, in shell history (see the credential warning above).
- `curl` and `jq` (jq is optional, just makes the JSON easier to read).
- **Direct access to core-api's Postgres** (a `psql` client or equivalent,
  and the deployment's `PGHOST`/`PGPORT`/`PGUSER`/`PGPASSWORD`/`PGDATABASE`).
  Not needed for a bootstrap that goes smoothly — only step 2's "lost the
  secret" recovery path needs it. Line it up before you start anyway: that
  recovery is exactly the thing you don't want to be locating credentials
  for in the middle of.
- Nothing else needs to be running for this specific procedure — no
  Redpanda, no Alpaca credentials, no bot-runtime. Bootstrapping only touches
  core-api's Postgres `users` table.

## Why this is a runbook and not a screen

Bootstrap happens **once per deployment, ever** — the first `/auth/setup`
call wins and every subsequent call 409s (see below), by design, because
this is a single-operator platform with no per-user registration flow. A
one-shot admin action that happens once and is done by whoever is standing
up the deployment doesn't earn a permanent UI surface; a documented curl
procedure is the appropriate weight. This is exactly how the operator for
SP4's live verification (`sp4op`) was created — see
`docs/verification/2026-07-31-sp4-factory.md:66-68`.

## Steps

### 1. Set your base URL

```sh
export CORE_API=http://localhost:8080   # adjust to your deployment
```

### 2. Call `POST /auth/setup`

Request body — `SetupReq` (`auth/http.rs`): `username` and `password`, both
plain strings, no other fields.

```sh
curl -i -X POST "$CORE_API/auth/setup" \
  -H 'Content-Type: application/json' \
  -d '{"username":"<operator-username>","password":"<strong-placeholder-password>"}'
```

**On success: `201 Created`**, body — `SetupResp`:

```json
{
  "otpauth_url": "otpauth://totp/capybara-platform:<operator-username>?secret=<BASE32>&issuer=capybara-platform",
  "secret_base32": "<BASE32-SECRET>"
}
```

That's the real shape, not an abbreviation: `totp-rs`'s `get_url()` (the
library `totp.rs::enroll` calls) only emits `digits=`, `algorithm=`, and
`period=` query params when the value differs from the library's own
default — and core-api's `totp.rs` uses exactly those defaults (SHA1,
6 digits, 30s step). So `digits`, `algorithm`, and `period` are all omitted
from the URL; only `secret` and `issuer` appear. If you see those extra
params in a real response, something about core-api's TOTP config has
changed and this doc is stale — don't assume the URL is malformed.

Both fields come back from the *same* call — core-api generates a fresh TOTP
secret server-side and hands you both the ready-to-scan `otpauth://` URI
(`totp.rs::enroll`, which the handler returns verbatim as `otpauth_url`) and
the raw base32 secret, in case your authenticator can't consume a URI
directly. **This is the only time `secret_base32` is ever returned** — it is
stored (hashed nowhere; TOTP secrets are single-factor shared secrets, not
passwords) against the new user row, but never re-served by any other
endpoint.

**If you lose it before finishing enrollment** (closed the terminal, the
authenticator import failed, whatever): the row `/auth/setup` created is
now stuck — it exists (so a retried `/auth/setup` 409s with "already
initialized"), but you have no secret to enroll it with and
`/auth/mfa/confirm` can never succeed against it. There is no API to reset
or re-issue a secret for an existing row (by design — the setup response is
a one-time reveal, not a re-fetchable value). The fix is to delete that
stuck row directly in Postgres, then retry `/auth/setup` from scratch:

```sql
DELETE FROM users WHERE username = '<operator-username>';
```

Run that against core-api's Postgres (`psql` or any client, connected with
whatever credentials your deployment already exposes for its `PGHOST`/
`PGPORT`/`PGUSER`/`PGPASSWORD`/`PGDATABASE` — `oms/db.rs`'s defaults are
`localhost`/`5432`/`trading`/`trading`/`trading`, but a real deployment
should have these set explicitly; see the Prerequisites entry above). Confirm
first with `SELECT username, mfa_enabled FROM users;` that you're deleting the
stuck row and not a working operator account — `mfa_enabled` will be
`false` on the stuck one, since it never got past step 4. Once the row is
gone, `/auth/setup` succeeds again (the table is empty) and you restart
from step 2 with a fresh secret.

**If you get `409 Conflict`** with body `{"error":"already initialized"}`: a
user already exists in this deployment's database. `create_admin_if_first`
checks the *total* row count in `users`, not whether your chosen username is
taken — so this fires even if you pick a brand-new username. This platform
supports exactly one operator (CLAUDE.md principle #9); if you're seeing
this and did not expect an existing operator, you're pointed at the wrong
database, not looking at a name collision.

**If you get `429 Too Many Requests`** — see "Rate limiting" below.

Copy `otpauth_url` and `secret_base32` out of the response now; you'll need
one of them in the next step and neither is retrievable afterward.

### 3. Enroll the authenticator

You have two ways to load the secret into an authenticator app — pick
whichever your app supports:

**A — from the `otpauth://` URI.** Some authenticator apps let you paste or
open an `otpauth://` URI directly (e.g. via a "restore/import" flow, or by
turning it into a QR code yourself with any offline QR-generator tool and
scanning that). Do this on a machine/device you trust — the URI embeds the
raw secret in cleartext.

**B — manual entry from `secret_base32`.** Every authenticator app supports
"enter setup key manually." When it asks for the algorithm/digits/period,
use exactly what core-api generates (`auth/totp.rs`):

| Parameter | Value |
|---|---|
| Secret | `secret_base32` from the setup response |
| Algorithm | SHA1 |
| Digits | 6 |
| Period | 30 seconds |
| Issuer | `capybara-platform` |
| Account name | the `username` you sent to `/auth/setup` |

Most apps default to SHA1/6-digits/30s already, so in practice you usually
only need to paste the secret and the account/issuer labels.

### 4. Call `POST /auth/mfa/confirm`

This proves you actually captured a working secret before the account can
log in at all. Request body — `ConfirmReq`: `username`, `password` (the same
ones from step 2), and `code` — the current 6-digit code your authenticator
app is showing.

```sh
curl -i -X POST "$CORE_API/auth/mfa/confirm" \
  -H 'Content-Type: application/json' \
  -d '{"username":"<operator-username>","password":"<strong-placeholder-password>","code":"<6-digit-code-from-app>"}'
```

**On success: `204 No Content`**, empty body. This flips `mfa_enabled` to
true on the user row (`auth/db.rs::activate_mfa`) — until this call
succeeds, the account exists but cannot log in (see next section).

**On failure: `401 Unauthorized`**, body `{"error":"invalid credentials"}`.
This same response covers three distinct causes the handler does not
distinguish for you: unknown username, wrong password, or a wrong/expired
TOTP code. If you get a 401 here, check all three — most commonly it's a
stale code (codes roll over every 30s; the check allows ±1 step, so roughly
a 90-second window) or a typo in the password.

**If you get `429 Too Many Requests`** — see "Rate limiting" below.

You can call `/auth/mfa/confirm` again with a fresh code if a code expires
between generating it and sending the request — the account isn't consumed
or locked by a failed confirm attempt, only rate-limited.

### 5. Verify with a real login

```sh
curl -i -X POST "$CORE_API/auth/login" \
  -H 'Content-Type: application/json' \
  -d '{"username":"<operator-username>","password":"<strong-placeholder-password>","code":"<fresh-6-digit-code-from-app>"}'
```

**On success: `200 OK`**, body `LoginResp` (`{"username":..., "role":"admin",
"csrf_token":"..."}`), plus two `Set-Cookie` headers: an `HttpOnly` session
cookie and a JS-readable `csrf_token` cookie. That's a working session —
bootstrap is done.

Once this returns 200, the same username/password/code work at the web UI's
**`/login`** screen (`services/web-ui`), which is the only interactive entry
point to the application — there is no other sign-in surface, and no screen
anywhere repeats this procedure. Point the browser at whatever origin serves
web-ui for this deployment; web-ui must be configured with `CORE_API_URL`
pointing at the same core-api you just bootstrapped against.

**Important: until step 4 succeeds, login answers `403 Forbidden`, not
401.** The handler checks `user.mfa_enabled` before it even looks at the
TOTP code (`auth/http.rs::login`): a user who exists and has the right
password but never completed `/auth/mfa/confirm` gets `403` with body
`{"error":"mfa enrollment incomplete"}`. A `403` at login is therefore a
signal to go back to step 3/4, not a credentials problem. Once MFA is
active, a genuinely wrong password or code at login answers the ordinary
`401 Unauthorized` / `{"error":"invalid credentials"}` instead.

## Rate limiting

`/auth/setup`, `/auth/mfa/confirm`, and `/auth/login` share **one** rate
limiter instance, keyed by the `username` field in the request body
(`auth/http.rs::rate_ok`, backed by `auth/ratelimit.rs`). Default limit:
**5 attempts per 60-second window** per username
(`AUTH_RATE_MAX=5`, `AUTH_RATE_WINDOW_SECS=60` — `auth/config.rs`), fixed-window
(it resets 60s after the first attempt in the window, not on a rolling
basis).

Because the limiter is shared across all three endpoints, five failed
`/auth/setup` calls for `<operator-username>` count against confirm/login
attempts for that same username too, inside the same window. If you hit
`429 Too Many Requests` (body `{"error":"rate limited"}`) while working
through this runbook: **wait for the window to elapse (up to 60s from your
first attempt in it) and retry** — there is no manual reset endpoint. If
you're bootstrapping in an environment where `AUTH_RATE_MAX`/
`AUTH_RATE_WINDOW_SECS` are set to something tighter, adjust your pacing (or
the env vars, for a throwaway/dev deployment) accordingly.

## Security notes

- core-api never logs `secret_base32`, `otpauth_url`, the password, or the
  TOTP code (`auth/totp.rs`'s own doc: "Never logs the secret").
- The setup response is the **only** place the raw secret ever appears. Do
  not paste it into a ticket, a Slack message, or a long-lived file. Once
  it's in the authenticator app, the on-disk value only needs to exist in
  Postgres.
- **core-api enforces no password policy.** `auth/http.rs::setup` hashes
  whatever string you send and stores it; there is no length, complexity, or
  dictionary check anywhere in the path, and no way to change the password
  afterward through the API. The strength of the only account on the platform
  is entirely your choice at step 2 — choose accordingly, and generate it with
  a password manager rather than by hand.
- This procedure creates a `role: "admin"` user — every account bootstrapped
  this way is an admin; there is no lesser role to request (single-operator
  platform, CLAUDE.md principle #9).
- If you need to re-bootstrap (new deployment, or a wiped database), there's
  nothing to "undo" first — a fresh, empty `users` table is all
  `/auth/setup` needs to succeed again.
