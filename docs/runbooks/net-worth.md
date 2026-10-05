# Net worth: bank-sync and Plaid

DECISIONS 18. Read-only: bank, investment and loan balances from Plaid, shown
on the web UI's **Net worth** screen. Nothing here moves money.

## Shape

| Piece | What it does |
|---|---|
| `services/bank-sync` | The only process that links the Plaid client (`scripts/check_vendor_isolation.py` fails CI otherwise). Owns the `banking` database (`BANKING_DB`), which nothing else reads. Stores each Plaid access token sealed with AES-256-GCM (`BANK_TOKEN_KEY`, item id bound in). Syncs every `BANK_SYNC_INTERVAL_SECS` (default 6h) with the cached `/accounts/get`, and writes one totals snapshot per UTC day. |
| core-api `/banking/*` | A human-only door: checks the operator session, forwards to bank-sync with `BANK_SYNC_TOKEN`, and hands the answer back verbatim. The service token (held by agent-runner and idea-scout) gets 403 on every route, reads included, so no agent can pull bank data into a prompt. |
| web-ui `/net-worth` | Totals, history, connected banks and accounts. **Connect a bank** opens Plaid Link (loaded from Plaid's CDN) in the browser; **Disconnect** removes the item at Plaid first, then locally. |

Net worth = cash + investments + retirement + crypto + other − credit cards −
loans, all from Plaid's `current` balance. An account with no balance, or not
in US dollars, is listed but not counted, and the screen says how many. The
Alpaca account is not included (on the paper host it is paper money).

No Plaid webhooks: the paper host is not reachable from the internet, so
bank-sync polls. Desktop-browser Link works without a redirect URI, so plain
http on the LAN is fine (Plaid's OAuth docs).

## Turning it on (devbox)

The devbox overlay sets `BANK_SYNC_ENABLED=true`. `scripts/check_overlay_policy.py`
fails if any other overlay does.

1. Add `PLAID_CLIENT_ID` and `PLAID_SECRET` to the `capybara-paper` GitHub
   environment.
2. Set `PLAID_ENV` (`sandbox` or `production`) in the same environment, as a
   variable (a secret also works), to
   match the keys. The deploy writes it into `banking-secrets`, which
   overrides the base default of `sandbox`.

Replacing a key later: update it in the environment and re-run the deploy
(Actions -> ci -> the latest main run -> Re-run all jobs). The deploy
restarts bank-sync when `banking-secrets` changed.

Plaid issues a separate secret per environment (Dashboard -> Developers ->
Keys). `INVALID_API_KEYS` with well-formed keys (bank-sync logs their shape
at startup: 24 and 30 hex characters) means the secret is for a different
environment than `PLAID_ENV`.
3. Merge or re-run the deploy. Its "Banking credentials" step writes the Plaid
   pair into the host's `banking-secrets`, and generates `BANK_TOKEN_KEY` and
   `BANK_SYNC_TOKEN` once. If bank-sync is armed and the Plaid pair is
   missing, the step fails before anything is applied.

**Never regenerate `BANK_TOKEN_KEY`.** Every stored token was sealed with it.
If it is lost or replaced, each bank shows "stored credential can no longer be
read": disconnect and connect it again.

## When something looks wrong

- **A bank says it needs you to sign in again** (`ITEM_LOGIN_REQUIRED`):
  disconnect it and connect it again. Link update mode is not built.
- **Balances look stale:** each bank shows its last sync time. **Sync now**
  runs a pass immediately. A failed sync keeps the last good balances and
  shows Plaid's error code.
- **The screen says it could not load balances:** bank-sync is down or
  `BANK_SYNC_TOKEN` is missing on core-api. Check
  `kubectl -n trading logs deploy/bank-sync` for `bank-sync armed`, or the
  devbox-diagnostics workflow with `service=bank-sync`.
- **Disconnect fails with a Plaid error:** nothing was deleted. Try again
  later; if Plaid says the item is already gone, local removal proceeds.
