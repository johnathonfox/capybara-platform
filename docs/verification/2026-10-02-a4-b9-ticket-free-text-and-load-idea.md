# A4 / B9: free-text symbol in the ticket, and loading a trade idea into it

**2026-10-02.** Alpaca **paper**. UI checks at 05:20–05:35 UTC (market
closed; nothing submitted). Live submit at 13:44–13:46 UTC. Verdict: **PASS**
for A4 and B9.

Companion record (core-api side, same run):
`2026-10-02-a2-a3-b8-synthetic-equity-and-idea-link.md` on
`feat/b8-order-idea-link`.

## Rig

- `services/web-ui` from `feat/b9-load-idea-into-ticket` @ `d0836b1` (A4
  `a2ab56f` + B9), built with `dx build --web` (0.7.9; `NO_DOWNLOADS=1` with
  `wasm-bindgen` 0.2.126 and `esbuild` 0.27.3 on `PATH`, because the sandbox
  proxy breaks dx's own downloads). The server binary ran with
  `CORE_API_URL` pointed at a local core-api built from
  `feat/b8-order-idea-link` (auth on, `SUBMIT_ENABLED`,
  `SUBMIT_DYNAMIC_EQUITIES=true`).
- No gateway, so the page has no live price. The ticket and the idea panel
  show their "no live price" states, which is the expected degraded path.
- Driven by headless Chromium (Playwright): log in through `/login`, then
  act on the page as the operator would.

## A4: free text in the instrument field

- Typing `F` and leaving the field resolves it to `F.US`. Under the field the
  ticket shows "Not in the registry: opening it needs core-api's operator
  gate."
- Registered choices still come from the datalist, so `BTC-USD.X` and
  `NVDA.US` resolve as before.

## B9: "Load into ticket"

Test ideas were hand-seeded in the throwaway local database and labelled
"TEST IDEA … not committee output". No LLM ran.

- `/trading/idea/:id` renders the panel:
  - "Trade idea: Long F", with the entry, stop, target and expiry;
  - the no-live-price warning;
  - a "Dollars to put in" field, with the note "This only fills the form …
    every risk check runs as usual."
- Off-hours: $200 at entry 12.27 filled the ticket as limit buy 16 `F.US`
  @ 12.27, `day`, bracket TP 13.20 / SL 11.80. The review screen showed
  exactly that order. Nothing was submitted.
- Live, first attempt: entry 12.15 with $30 gave 2 shares. The review screen
  recomputed R:R as 1.86 from the prices. **Place order** came back with the
  risk engine's marketability rejection ("plain buy limit 12.15 is
  immediately marketable vs touch 12.11/12.12"). The UI showed that
  rejection verbatim, and the idea stayed `loaded`.
- Live, second attempt: entry 12.13 (the bid) with $30 gave 2 shares.
  **Place order** returned "Order placed. order id capy-a649f4de-… · broker
  c620b451-…".
  - The request carried `idea_id`.
  - core-api stored it on `order_submissions` and moved the idea to
    `submitted`.
  - Alpaca received the bracket: 2 @ 12.13, TP leg 13.10, SL leg 11.64.
  - It did not fill and was cancelled through core-api. This run left no
    `F` position or order.

## Not covered

- **The stale-price warning (`BeyondBand`) was not seen live.** It needs a
  live price on the page, and this rig has no gateway. The band arithmetic
  is unit-tested in `ideas/load.rs`.
- **"Link kept across reload" was not exercised live in this run.** The link
  comes from the route parameter, and `link_applies` is unit-tested.
