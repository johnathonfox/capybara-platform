# 2026-09-16 — k3d bootstrap keeps stored credentials on a re-run (#117)

## Defect (verified on main `e2580f2`)

`deploy/k3d/bootstrap.sh` runs under `set -euo pipefail`.

1. Line 139 read `$MOONSHOT_API_KEY` with no `:-` default. `just dev` without
   that variable exported died with `MOONSHOT_API_KEY: unbound variable`
   **after** the cluster was created and **before** `trading-secrets` existed,
   so Postgres (which reads `POSTGRES_PASSWORD` from that Secret) could not
   start.
2. `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` and the LLM keys came from the
   environment only, and the Secret is rebuilt by
   `create --dry-run=client | apply`. `kubectl apply`'s three-way merge deletes
   a key the previous apply wrote and this one omits, so a successful re-run
   without `.env` sourced removed every vendor key. With the local overlay's
   `RECONCILE_ENABLED=true`, core-api then fails at its next restart
   (`build_client` → `expect("ALPACA_KEY_ID not set (reconcile enabled)")`).

`POSTGRES_PASSWORD`, `BOT_SERVICE_TOKEN` and `MCP_API_TOKEN` were already
reused from the stored Secret (since 2026-08-12), so the "re-run mints a new
Postgres password" note elsewhere is stale; this change keeps that behaviour.

## Fix

- Every key read is `:-`-defaulted.
- Pass-through keys resolve as: a **non-empty** env var, then the value the
  cluster already stores, else absent. An empty env var (`KEY=` in a `.env`)
  never blanks a stored key.
- The Alpaca keys are a pair: both from the environment, or both from the
  stored Secret, never mixed. Half a pair in the environment is ignored with a
  warning naming the missing key.
- Any other key already in the Secret (added by hand) is carried forward.
- Missing keys that the **local overlay** needs are named on stderr, read from
  the overlay itself: `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` when
  `SUBMIT_ENABLED`/`RECONCILE_ENABLED=true`, `MOONSHOT_API_KEY` when
  `LLM_PROVIDER=kimi`. The script does not abort on them: a first bootstrap
  must still create Postgres.
- The keys kept from the existing Secret are listed by **name**. No value is
  ever printed.
- Removing a key on purpose is now an explicit `kubectl patch` (documented in
  the script), never a side effect of a missing env var.

## Evidence

No real cluster was touched: the redeploy hold is on and k3d is armed. The
script ran for real with stub `kubectl`/`k3d` first on `PATH`, a throwaway
`KUBECONFIG`, and a state file standing in for `trading-secrets`. The stub
models apply's three-way merge and logs argv with `--from-literal` values
redacted. All credentials were fakes, and every run asserted that no value
appeared in stdout, stderr or the stub log.

| Scenario | main `e2580f2` | branch |
|---|---|---|
| Fresh cluster, `MOONSHOT_API_KEY` unset | exit 1, `line 139: MOONSHOT_API_KEY: unbound variable`, **no Secret** | exit 0, Secret with `BOT_SERVICE_TOKEN MCP_API_TOKEN PGPASSWORD POSTGRES_PASSWORD`; warnings name `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` and `MOONSHOT_API_KEY` |
| All vendor keys, then re-run with `KEY=` lines (blank `.env`) | exit 0, stored keys drop to `BOT_SERVICE_TOKEN MCP_API_TOKEN PGPASSWORD POSTGRES_PASSWORD` (all 5 vendor keys **wiped**) | exit 0, all 9 keys kept, unchanged; "kept from the existing trading-secrets: ALPACA_KEY_ID ALPACA_SECRET_KEY ANTHROPIC_API_KEY DEEPSEEK_API_KEY MOONSHOT_API_KEY" |
| All vendor keys, then re-run with nothing sourced | exit 1 at line 139 before the apply | exit 0, all 9 keys kept, unchanged |

Regression test: `scripts/test_bootstrap_secrets.py`, 7 tests, run in the CI
`contracts` job. On main, all 7 fail (6 on the unbound variable, 1 on the wipe).
On the branch, all 7 pass. Mutation check: each of these fails at least one
test:

- making `passthrough` env-only;
- dropping the stored-Alpaca fallback;
- dropping the carry-forward of unmanaged keys;
- letting an env key id pair with a stored secret;
- removing the overlay warning.

## Not changed

- Values still reach `kubectl` as `--from-literal=KEY=value` argv, which is
  briefly visible in the local process list. That predates this change, and
  keys carried forward from the cluster take the same route. Feeding a Secret
  manifest on stdin would close it; it is not done here.
- The live k3d cluster was not re-bootstrapped (redeploy hold).
