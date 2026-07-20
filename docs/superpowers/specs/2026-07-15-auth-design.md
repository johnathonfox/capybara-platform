# Phase 2 Slice F — Auth backend (design)

**Status:** approved design (2026-07-15). Branch `phase-2-auth`, stacked on
`phase-2-reconcile`.

**Goal.** Put a real authentication surface in front of the one order path.
Session login with mandatory MFA/TOTP, CSRF double-submit (webhook paths
exempt), and inbound brute-force rate limiting — the backend + middleware that
the D submission routes sit behind and that H's React UI will consume. This
slice ships the JSON API and middleware only; H builds the login/setup pages.

This mirrors the legacy split (`routers/api/v1_auth.py` server side vs
`auth/*.tsx` pages) and discharges the binding legacy lessons:
- LESSONS §7: **server-to-server webhooks must be CSRF-exempt** — a cookieless
  POST can never satisfy double-submit, and CSRF (a cookie-auth attack) doesn't
  apply. The mandated test: a cookieless POST to an exempt path is *not* 403'd.
- FEATURES: session auth, TOTP enrollment+verify, double-submit CSRF with a
  scheme-aware `Secure` flag, endpoint rate limiting — all tagged `[core]`.

## Structural decisions (settled)

1. **Sessions: server-side, opaque, in Postgres.** A random 32-byte cookie
   value; the DB stores only its SHA-256 (never the raw token) plus username,
   CSRF token, and expiry. Revocable (logout/rotate genuinely kills the
   session), reuses the Postgres we already run. Not JWT (revocation needs a
   denylist anyway on a money-moving surface), not `tower-sessions` (keeps the
   cookie/CSRF coupling under our control).
2. **Rate limiting: in-process, clock-injected token bucket.** Per-key buckets
   in memory; deterministic and unit-testable with an injected `now_ns` (same
   pattern as `reconcile::keep_update` and `risk::evaluate`). No new infra;
   correct at single-instance dev scale. Redis-backed limiting is a
   horizontal-scale concern deferred to when it's real.
3. **TOTP: the `totp-rs` crate** (RFC 6238), features `otpauth` (issuer/account
   + `otpauth://` provisioning URL) and `gen_secret` (CSPRNG secret). Reuse a
   well-audited primitive rather than own crypto-adjacent code.
4. **Password hashing: `argon2` 0.5 (Argon2id), PHC strings.** Salt per hash
   via `OsRng`.
5. **Single operator, single `admin` role.** YAGNI on RBAC; the `role` column
   exists for forward parity but only `admin` is issued.
6. **No proto/contract change.** Auth is HTTP-only; nothing touches the bus or
   `contracts/`.

## New dependencies (all workspace-pinned)

`argon2 = "0.5"`, `totp-rs = { version = "5", features = ["otpauth",
"gen_secret"] }`, `rand = "0.8"`, `sha2 = "0.10"`, `base64 = "0.22"`,
`cookie = "0.18"`. Constant-time compare is a ~5-line local helper (no `subtle`
dep). Cookies are built with the `cookie` crate directly and read/written via
the `Cookie`/`Set-Cookie` headers (no `axum-extra`, avoiding an axum-version
pin dance).

## Data model — migration `0003_auth.sql`

```sql
CREATE TABLE IF NOT EXISTS users (
    username      TEXT PRIMARY KEY,
    password_hash TEXT    NOT NULL,          -- argon2 PHC string
    totp_secret   TEXT    NOT NULL,          -- base32 (RFC 4648)
    mfa_enabled   BOOLEAN NOT NULL DEFAULT FALSE,
    role          TEXT    NOT NULL DEFAULT 'admin',
    created_at    BIGINT  NOT NULL           -- unix ns
);

CREATE TABLE IF NOT EXISTS sessions (
    token_hash TEXT   PRIMARY KEY,           -- sha256(raw cookie value), base64
    username   TEXT   NOT NULL REFERENCES users(username) ON DELETE CASCADE,
    csrf_token TEXT   NOT NULL,              -- random, base64url
    created_at BIGINT NOT NULL,              -- unix ns
    expires_at BIGINT NOT NULL               -- unix ns
);
CREATE INDEX IF NOT EXISTS sessions_expires_at_idx ON sessions (expires_at);
```

Money is untouched here, so no NUMERIC columns. Timestamps are unix-ns `BIGINT`
consistent with the rest of the schema.

## HTTP surface

All bodies JSON. Two routers merged in `main.rs`:

**Public (no session; rate-limited; CSRF-exempt — these *establish* the
session, so there is no session token to double-submit against):**

- `POST /auth/setup` — first-run bootstrap. Body `{username, password}`.
  Rejects with 409 if any user already exists. Creates the user
  (`mfa_enabled=false`), generates + stores a TOTP secret, returns
  `{otpauth_url, secret_base32}` for enrollment. Rate-limited by username.
- `POST /auth/mfa/confirm` — proves enrollment before login is possible. Body
  `{username, password, code}`. Re-verifies the password, verifies the TOTP
  code against the stored secret, sets `mfa_enabled=true`. Guards against
  lockout (you cannot log in until this succeeds). Rate-limited by username.
- `POST /auth/login` — body `{username, password, code}`. Verifies password
  (argon2); **rejects with 403 if `mfa_enabled=false`** (enrollment
  incomplete); verifies the TOTP code; creates a session; sets two cookies (see
  below); returns `{username, role, csrf_token}`. On any credential failure:
  401 and a rate-limit increment keyed by username. Username-not-found still
  runs one argon2 verify against a fixed dummy hash to avoid a timing oracle.

**Protected (session-guarded; unsafe methods CSRF-checked):**

- `POST /auth/logout` — deletes the session row; expires both cookies. 204.
- `GET  /auth/me` — `{username, role}` from the session.
- `GET  /auth/csrf` — returns the session's `csrf_token` (SPA convenience after
  a reload; the token also lives in the cookie).
- `POST /orders`, `POST /positions/{id}/close` — the existing D routes, now
  behind the session + CSRF gate.

Health endpoints (mounted by `common::run_service`) stay open — the auth layer
wraps only the protected sub-router.

## Cookies (scheme-aware)

- `session`: the raw opaque token. `HttpOnly`, `SameSite=Strict`, `Path=/`,
  `Secure` iff `COOKIE_SECURE=true` (default true; set false for local http).
  Config-driven `Secure` is the reliable form behind a TLS-terminating ingress,
  where the app sees http; documented as the scheme-aware knob.
- `csrf_token`: the session's CSRF token. **Not** `HttpOnly` (the SPA reads it
  to echo in the `X-CSRF-Token` header), `SameSite=Strict`, `Secure` per the
  same flag.

## Middleware

One `from_fn` layer on the protected router does, in order:
1. Resolve the session: hash the `session` cookie value, look it up, 401 if
   absent or `expires_at <= now`.
2. If the method is unsafe (POST/PUT/PATCH/DELETE) **and** the path is not
   CSRF-exempt: require the `X-CSRF-Token` header and compare it
   constant-time to the session's stored `csrf_token`; 403 on mismatch. This is
   a synchronizer-token check (server-side authoritative), strictly stronger
   than stateless double-submit; the cookie is transport for the SPA.
3. Insert `AuthedUser { username, role, csrf_token }` into request extensions;
   handlers read it via `Extension<AuthedUser>`.

**CSRF exemption** is a pure `is_csrf_exempt(path) -> bool` over a configured
prefix list (`CSRF_EXEMPT_PREFIXES`, default empty). An exempt prefix
**bypasses the guard entirely** — no session cookie and no CSRF token are
required — because a server-to-server webhook carries neither (LESSONS §7), and
authenticates itself in-handler (e.g. signature verification). core-api ships
no webhook today, so the list is empty by default and no route is public unless
deliberately listed, but the mechanism and its LESSONS §7 test land now: a
genuinely cookieless POST to an exempt path reaches its handler (not 401/403).
When a webhook path is added later it joins the list — the extension point is
tested, not hypothetical.

Rate limiting is a separate outer layer on the public auth router: a shared
`Arc<Mutex<RateLimiter>>` whose pure core (`RateLimiter::check(key, now_ns)`)
is a keyed token bucket. Default 5 attempts / 60s per username; 429 on exhaust.
Keyed by username (present in every auth body) — ideal for a single-account
platform and immune to IP-rotation. IP-keying is noted as a later enhancement
once the ingress forwards a trusted client-IP header.

## Config — `AuthConfig::from_env`

- `AUTH_ENABLED` (default **true** — secure by default; when true and no user
  exists, only `/auth/setup` is reachable and the order routes 401).
- `SESSION_TTL_SECS` (default 43200 = 12h; absolute expiry).
- `COOKIE_SECURE` (default true).
- `AUTH_RATE_MAX` (default 5), `AUTH_RATE_WINDOW_SECS` (default 60).
- `CSRF_EXEMPT_PREFIXES` (default empty; comma-separated).

When `AUTH_ENABLED=false` the auth routers are not mounted and the order routes
are exposed as they are today (unblocks pure-D local runs). The existing D/E DB
integration tests construct the submit router directly and are unaffected.

## Module layout — `services/core-api/src/auth/`

- `config.rs` — `AuthConfig::from_env`.
- `password.rs` — pure `hash(pw) -> String`, `verify(pw, phc) -> bool`, and the
  fixed dummy hash for the timing-oracle guard.
- `totp.rs` — `generate_secret() -> String` (base32), `provisioning_url(secret,
  user) -> String`, `verify(secret, code, unix_secs) -> bool` (timestamp
  injected for deterministic tests).
- `token.rs` — `new_opaque_token() -> String` (32 CSPRNG bytes, base64url),
  `hash_token(&str) -> String` (sha256 → base64), `new_csrf_token()`,
  `ct_eq(&[u8], &[u8]) -> bool`.
- `csrf.rs` — `is_csrf_exempt(path, &prefixes) -> bool`.
- `ratelimit.rs` — pure `RateLimiter` (keyed clock-injected token bucket) +
  `check(key, now_ns) -> Decision`.
- `session.rs` — `AuthedUser`, cookie builders (scheme-aware), the `from_fn`
  auth middleware, session-expiry helper.
- `db.rs` — `create_user`, `get_user`, `user_count`, `activate_mfa`,
  `create_session`, `get_session`, `delete_session`.
- `http.rs` — the six handlers + request/response DTOs + `AuthState` +
  `router()` assembly.
- `mod.rs` — re-exports; wiring helpers.

`main.rs` gains: run `0003_auth.sql` (via the existing migrations runner),
build `AuthState`, and when `AUTH_ENABLED` mount the public auth router
(rate-limit layer) merged with the protected router (auth layer) that now also
carries the D order routes.

## Error handling

- Every credential/enrollment failure returns a generic message (no
  user-enumeration leak); detail is logged server-side only.
- **Never log secrets:** passwords, TOTP secrets, session tokens, and CSRF
  tokens are never emitted to logs (consistent with the Alpaca-cred rule).
- DB errors → 500 with a generic body; logged with context.
- `thiserror` in the library modules; `anyhow` only at the binary edge.

## Testing

- **Unit (pure, no DB):** password round-trip + wrong-password reject + hash≠
  plaintext; TOTP verified against the **RFC 6238 published test vectors**
  (authoritative published values — captured, not invented); rate-limiter
  bucket (N-then-limited, refill after window, per-key isolation, all with
  injected `now_ns`, zero sleeps); `is_csrf_exempt` matches/non-matches;
  `ct_eq` correctness; scheme-aware cookie builder attributes; session-expiry
  helper.
- **DB integration (real Postgres, `#[ignore]` + env-gated, like D/E):**
  create_user/user_count/get_user; create_session→get_session(valid);
  expired session → None; delete_session; activate_mfa.
- **HTTP integration (tower `oneshot`, real Postgres):** full
  setup→confirm→login→authenticated `GET /auth/me`→logout; unauthenticated
  order POST → 401; authenticated order POST missing `X-CSRF-Token` → 403;
  **cookieless POST to a CSRF-exempt path → not 403** (LESSONS §7); N bad
  logins → 429.
- **Live paper smoke:** boot core-api with `AUTH_ENABLED=true`; `/auth/setup`
  bootstraps admin; compute the current TOTP code from the returned secret
  (oathtool/python — never logging the secret); `/auth/mfa/confirm`;
  `/auth/login` yields session + CSRF cookies; an authenticated, CSRF-bearing
  `POST /orders` (a deliberately-rejected tiny order is enough) succeeds while
  the same request without the session → 401 and without the CSRF header →
  403; `/auth/logout` invalidates the session.

## Definition of done

Full offline gate green (fmt, `clippy --workspace -D warnings`, `test
--workspace`, `validate_contracts`, `check_proto_additive` — the last two prove
no contract drift); DB + HTTP integration tests pass on real Postgres; opus
whole-branch review clean; live paper smoke passes; PLAN.md slice-F box checked
with the smoke result; one PR stacked on `phase-2-reconcile`.
