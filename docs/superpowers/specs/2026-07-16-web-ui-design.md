# Phase 2 Slice H — Web UI (manual trading) — Design

**Status:** approved (brainstorming), ready for implementation plan.
**Branch:** `phase-2-web` (to be created, stacked on `phase-2-gateway`).
**Depends on:** F (auth backend) and G (websocket gateway). No backend, proto, or
contract changes — slice H is a pure frontend addition under `web/`.

## Goal

Deliver the Phase 2 finale: a React SPA that lets an authenticated operator
trade manually — enroll/log in with MFA, watch live quotes/positions/orders over
one websocket, place orders through the D submission arm, and close positions.
This is the first browser-facing surface in the project.

## Non-negotiable constraints (inherited)

- **Money is never a float.** Every price/size/qty stays a decimal **string** from
  the wire, through React state, to the DOM. Never `parseFloat`/`Number()` a money
  field. Numeric inputs are text fields; the value is passed to `POST /orders`
  verbatim as a string.
- **One order path.** The UI's only write actions are `POST /orders` and
  `POST /positions/{instrument_id}/close` on core-api. No other route.
- **Read-only ws.** The gateway `/ws` is consumed read-only; the UI never sends
  anything but `subscribe` and `ping`.
- **No secrets in code.** No credentials, TOTP secrets, or tokens committed. The
  session cookie is HttpOnly (never read by JS); the CSRF token lives only in
  memory for the session.
- **Self-contained.** No external CDN/runtime fetches; all deps are npm packages
  bundled at build time.
- **No backend change.** No Rust edits, no CORS layer added, no proto/contract
  edits. Same-origin is achieved with a Vite dev proxy.

## Tech stack

- **Vite 5 + React 18 + TypeScript** SPA in `web/`, its own `package.json`,
  **kept out of the Cargo workspace**.
- **MUI v6** (`@mui/material`, `@emotion/react`, `@emotion/styled`) for components.
- **react-router v6** for routing + the auth guard.
- **`qrcode.react`** to render the MFA `otpauth_url` as a QR (base32 secret shown
  as text fallback). Small, self-contained.
- Data fetching: a thin typed `fetch` wrapper + React Context. **No TanStack
  Query** — only ~6 endpoints (YAGNI).
- Tests: **Vitest + @testing-library/react** (jsdom), `fetch` mocked, a fake
  `WebSocket`.

## Backend interfaces consumed (verbatim, from F + G)

### core-api REST (`:8080`)

| Method | Path | Body → Response | Notes |
|---|---|---|---|
| POST | `/auth/setup` | `{username,password}` → `201 {otpauth_url, secret_base32}` | `409` if already initialized |
| POST | `/auth/mfa/confirm` | `{username,password,code}` → `204` | `401` bad creds/code |
| POST | `/auth/login` | `{username,password,code}` → `200 {username,role,csrf_token}` + Set-Cookie `session` (HttpOnly) & `csrf_token` (JS-readable) | `403` mfa incomplete, `401` bad creds, `429` rate limited |
| POST | `/auth/logout` | — → `204` | clears cookies; needs `x-csrf-token` |
| GET | `/auth/me` | — → `200 {username,role}` | `401` if no/expired session |
| GET | `/auth/csrf` | — → `200 {csrf_token}` | recovers token for an existing session |
| POST | `/orders` | `OrderRequest` → order result JSON | protected + CSRF |
| POST | `/positions/{instrument_id}/close` | — → order result JSON | protected + CSRF |

CSRF: unsafe methods must send header `x-csrf-token` matching the session's CSRF
token (constant-time compared server-side). `403 {"error":"csrf"}` on mismatch.

`OrderRequest` (decimal strings): `{instrument_id, side, order_type, order_class?,
qty?, notional?, limit_price?, stop_price?, take_profit?:{limit_price},
stop_loss?:{stop_price, limit_price?}, time_in_force}`. Exactly one of
`qty`/`notional`.

### gateway websocket (`/ws`)

Auth: the browser's `session` cookie rides the ws handshake (same-origin via
proxy); the gateway forwards it to core-api `/auth/me`. No cookie/valid session →
handshake fails (non-101).

Client → server (JSON, `type`-tagged): `{"type":"subscribe","instruments":[...]}`,
`{"type":"ping"}`.

Server → client (JSON, `type`-tagged):
- `snapshot` — `{quotes:[QuoteUpdate], orders:[OrderUpdate], positions:[PositionUpdate]}`
- `quote.update` — a `QuoteUpdate`
- `order.update` — an `OrderUpdate`
- `position.update` — a `PositionUpdate`
- `pong`, `error {message}`

Wire types (all money = strings):
- `QuoteUpdate {instrument_id, bid_px, bid_sz, ask_px, ask_sz, mid, ts_ns}`
- `OrderUpdate {order_id, instrument_id, side, status, qty, filled_qty, avg_fill_px, ts_ns}`
- `PositionUpdate {instrument_id, net_qty}`

Instruments (fixed set for slice H): `AAPL.US`, `SPY.US`, `BTC-USD.X`, `ETH-USD.X`.

## Architecture & module boundaries

```
web/
  package.json, tsconfig.json, vite.config.ts, index.html
  src/
    main.tsx                 App bootstrap, MUI ThemeProvider, Router
    types.ts                 Shared TS types mirroring the wire (QuoteUpdate, …)
    api/
      client.ts              typed fetch wrapper: base, JSON, error mapping
      auth.ts                setup/confirm/login/logout/me/csrf calls
      orders.ts              placeOrder / closePosition (CSRF header)
      csrf.ts                in-memory CSRF token store + x-csrf-token injection
    ws/
      GatewayClient.ts       WebSocket wrapper: connect, subscribe, ping, reconnect
      reducer.ts             pure fold: (state, ServerMsg) → {quotes,orders,positions}
      useMarketData.ts       React hook wiring GatewayClient → reducer state
    auth/
      AuthContext.tsx        session state (me), login/logout actions
      RequireAuth.tsx        route guard
    screens/
      SetupWizard.tsx        first-run enrollment
      Login.tsx              ongoing login
      Dashboard.tsx          AppShell + panels
    components/
      QuotesTable.tsx
      PositionsTable.tsx     with ClosePositionButton per row
      OrdersBlotter.tsx
      OrderTicket.tsx
      Notifications.tsx      MUI snackbar surface
```

Each file has one responsibility; the reducer and api/client are pure/side-effect
isolated so they unit-test without a DOM.

## Dev serving & CORS

The Rust services expose no CORS layer, and the session cookie is
`HttpOnly; SameSite`. The **Vite dev server proxies same-origin** so no backend
change is needed:

```
// vite.config.ts server.proxy
'/auth'      → http://localhost:8080   (core-api)
'/orders'    → http://localhost:8080
'/positions' → http://localhost:8080
'/ws'        → ws://localhost:8090     (gateway; ws:true)
```

(Gateway dev port is `BIND_ADDR`-configurable; the smoke runs it on `:8090` while
core-api stays on `:8080`.) The app calls same-origin relative paths (`/auth/...`,
`/orders`, `/ws`) so cookies and the ws handshake work with zero CORS config.

**Production static-serving is deferred** as a deploy detail: `vite build` emits
static assets; whether core-api serves them or a separate static host does is a
later deploy decision (consistent with other deferred deploy details). Slice H
ships the SPA + its dev/build tooling, not a prod hosting manifest.

## Screens & flows

### `/setup` — first-run enrollment
1. Username + password → `POST /auth/setup`.
2. On `201`: render `otpauth_url` as a QR (secret_base32 also shown as text) and a
   "confirm" step. On `409`: show "already initialized → go to login".
3. TOTP code → `POST /auth/mfa/confirm`. On `204` → redirect `/login`. On `401`
   → inline "invalid code/credentials".

### `/login` — ongoing login
- Username + password + TOTP → `POST /auth/login`.
- `200`: store `{username, role, csrf_token}` in `AuthContext` (browser stores
  cookies) → redirect `/`.
- `403 mfa enrollment incomplete` → link to `/setup`; `401` → inline error;
  `429` → "rate limited, wait a moment".

### `/` — dashboard (guarded)
- `AppShell`: header (username, role, Logout button), body grid.
- On mount (authenticated): open one `GatewayClient`, `subscribe` the 4
  instruments, render `snapshot`, fold deltas into state.
- **QuotesTable** — one row per instrument: bid/ask/size or mid (crypto), live.
- **PositionsTable** — `instrument_id`, `net_qty`, a **Close** button →
  `POST /positions/{id}/close`.
- **OrdersBlotter** — recent/open orders: id, instrument, side, status, qty,
  filled_qty, avg_fill_px, updated. Live.
- **OrderTicket** — see below.

### Auth boot & guard
- App load → `AuthContext` calls `GET /auth/me`. `200` → authenticated; also
  `GET /auth/csrf` to recover the CSRF token into memory. `401` → `/login`.
- `RequireAuth` wraps `/`. Logout → `POST /auth/logout` (with CSRF) → clear
  context → `/login`.

## Live data flow

- One `GatewayClient` per authenticated session. `subscribe` on open;
  **re-subscribe on reconnect**. `ping` every ~20s; on socket close, reconnect
  with capped backoff.
- `reducer.ts` (pure) folds each message:
  - `snapshot` → replace all three maps from the payload arrays.
  - `quote.update` → upsert `quotes[instrument_id]` (latest wins).
  - `order.update` → upsert `orders[order_id]` (latest wins).
  - `position.update` → replace `positions[instrument_id].net_qty`.
  - `pong` / unknown `type` → no state change.
- Money strings are stored and rendered verbatim. Sorting/formatting for display
  must not coerce to `number` (right-align; render the string).

## Order ticket → `POST /orders`

Fields: instrument (select), side (buy/sell), order_type
(market/limit/stop/stop_limit), qty **or** notional (text inputs, mutually
exclusive — UI enforces one), time_in_force (day/gtc), optional bracket:
take_profit.limit_price, stop_loss.stop_price + optional stop_loss.limit_price.

Builds `OrderRequest` JSON with all money fields as the raw string entered. Submit
sends `x-csrf-token`. Result surfaces as a notification; the resulting
order/position change arrives live over the ws (no optimistic mutation).

## CSRF handling

- `csrf.ts` holds the token in memory (from the `/auth/login` body, or
  `/auth/csrf` on boot for an existing session).
- Unsafe calls (`POST /orders`, `/positions/{id}/close`, `/auth/logout`) attach
  `x-csrf-token`.
- On `403 {"error":"csrf"}`: re-fetch `GET /auth/csrf` once, update the store,
  retry the call once. On `401`: clear auth → `/login`.

## Error handling

- Every REST call maps status → a typed result; handlers surface user-facing
  messages via MUI snackbars, never raw error bodies.
- ws: a connection banner shows "live / reconnecting"; deltas resume seamlessly
  after reconnect (snapshot re-sent on re-subscribe).
- No error is silently swallowed; unexpected statuses log to console (dev) and
  show a generic "something went wrong".

## Testing

**Vitest + React Testing Library** (jsdom); `fetch` mocked; a fake `WebSocket`.
80% coverage bar; tests concentrate on trading-correctness logic:

- **`ws/reducer` (pure)** — snapshot replace; quote/order upsert latest-wins;
  position net_qty replace; unknown type ignored; money strings unchanged.
- **`api` client + `csrf`** — `x-csrf-token` attached on unsafe methods; `403 csrf`
  → one `/auth/csrf` refetch + retry; `401` → auth error; money passes through as
  strings.
- **`OrderTicket`** — form → `OrderRequest` mapping: qty/notional exclusivity,
  bracket legs assembled with decimal-string prices, no numeric coercion.
- **`Login` / `SetupWizard`** — happy path + mapped errors (401/403/409/429).
- **`RequireAuth`** — `me` 200 renders dashboard; 401 redirects to `/login`.
- **`GatewayClient`** — subscribe-on-open, re-subscribe-on-reconnect, ping cadence
  (fake timers), reconnect backoff.

**Live smoke (FLAG THE USER).** Bring up Postgres + Redis + core-api + gateway
(paper Alpaca creds from `.env`, `AUTH_ENABLED=true`, `SUBMIT_ENABLED=true`), run
the Vite dev server. Enroll via `/setup` with a real TOTP, log in, confirm the
dashboard shows live quotes + snapshot, place a small paper order through the
ticket and watch it land in the blotter over the ws, then close to flat. **This is
the first browser render of the platform — per the standing directive, pause and
hand it to the user** (they operate the authenticator and eyeball the browser).

## Out of scope (YAGNI)

Watchlist editing (4 instruments fixed), bot telemetry/charts/candles (phase 3),
Playwright E2E (live smoke covers end-to-end), custom theming beyond MUI defaults,
production hosting manifest.
