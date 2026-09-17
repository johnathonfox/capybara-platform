# 2026-09-16 — k3d bootstrap keeps stored credentials on a re-run (#117)

## Defect (verified on main `e2580f2`)

`deploy/k3d/bootstrap.sh` runs under `set -euo pipefail`, rebuilds
`trading-secrets` on every run and applies it with `kubectl apply`, whose
three-way merge **deletes** a key the previous apply wrote and this one omits.

1. Line 139 read `$MOONSHOT_API_KEY` with no `:-` default. `just dev` without
   it died with `MOONSHOT_API_KEY: unbound variable` **after** the cluster was
   created and **before** `trading-secrets` existed, so Postgres (which reads
   `POSTGRES_PASSWORD` from that Secret) could not start.
2. `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` and the LLM keys came from the
   environment only, so a successful re-run without `.env` sourced deleted
   them. With the local overlay's `RECONCILE_ENABLED=true`, core-api then fails
   at its next restart (`build_client` →
   `expect("ALPACA_KEY_ID not set (reconcile enabled)")`).
3. Found in review of the first fix: every read of the stored Secret swallowed
   its errors (`2>/dev/null || true`), so a failed `kubectl get` (API
   unreachable, expired context, RBAC) was read as "nothing stored". The
   re-run then applied a Secret **without** the vendor keys and with a
   **newly generated** `POSTGRES_PASSWORD`, `BOT_SERVICE_TOKEN` and
   `MCP_API_TOKEN`: the #117 wipe plus the 2026-08-12 password rotation, from
   a transient error.
4. Also found in review: values carried through `$(…)` lose trailing newlines.

## Fix

- **One read, fail closed.** The Secret is read once as `KEY base64` lines.
  Only a confirmed `(NotFound)` means "nothing stored" (a fresh cluster). Any
  other read failure aborts **before** anything is applied, with an error that
  names the object and quotes kubectl's message, never a value.
- **Values stay base64 end to end.** Stored values are never decoded into a
  shell variable, so they carry forward byte for byte (trailing newlines
  included). The Secret is applied as a manifest on **stdin**, so no value
  appears in `kubectl`'s argv (the old `--from-literal=KEY=value` was visible
  in the process list).
- Every env read is `:-`-defaulted.
- Precedence:
  - Generated credentials (`POSTGRES_PASSWORD`, `BOT_SERVICE_TOKEN`,
    `MCP_API_TOKEN`): a non-empty env var, then the stored value, then random.
  - Pass-through keys (Alpaca, Anthropic, DeepSeek, Moonshot): a non-empty env
    var, then the stored value, else absent.
  - An empty env var (`KEY=` in a `.env`) never blanks a stored key.
- The Alpaca keys are a pair: both from the environment, or both from the
  stored Secret, never mixed. Half a pair in the environment is ignored with a
  warning naming the missing key.
- Any other key already stored (added by hand) is carried forward.
- Missing keys the **local overlay** needs are named on stderr, read from the
  overlay itself:
  - `ALPACA_KEY_ID`/`ALPACA_SECRET_KEY` when `SUBMIT_ENABLED` or
    `RECONCILE_ENABLED` is true;
  - `MOONSHOT_API_KEY` when `LLM_PROVIDER` is `kimi` or its accepted alias
    `moonshot` (`llm::gate`).

  The script does not abort on these, because a first bootstrap must still
  create Postgres.
- Keys kept from the existing Secret are listed by **name**. Removing a key on
  purpose is an explicit `kubectl patch`, documented in the script.

## Evidence

No real cluster was touched: the redeploy hold is on and k3d is armed. The
script ran for real with stub `kubectl`/`k3d` first on `PATH`, a throwaway
`KUBECONFIG`, and a state file standing in for `trading-secrets`.
- The stub models apply's three-way merge.
- It can fail `get` with a non-NotFound error ("connection … refused").
- It logs argv with `--from-literal` values redacted.

All credentials were fakes, and every run asserted that no value appeared in
stdout, stderr or the stub log.

| Scenario | main `e2580f2` | branch |
|---|---|---|
| Fresh cluster, `MOONSHOT_API_KEY` unset | exit 1, `line 139: MOONSHOT_API_KEY: unbound variable`, **no Secret** | exit 0, Secret created; warnings name the Alpaca pair and `MOONSHOT_API_KEY` |
| Vendor keys stored, re-run with `KEY=` lines (blank `.env`) | exit 0, **5 vendor keys wiped** | exit 0, all keys kept, unchanged |
| Vendor keys stored, re-run with nothing sourced | exit 1 at line 139 before the apply | exit 0, all keys kept, unchanged |
| Vendor + hand-added keys stored, re-run while `kubectl get` fails (not NotFound) | exit 0, **applied**: 6 keys lost, `POSTGRES_PASSWORD`/`PGPASSWORD`/`BOT_SERVICE_TOKEN`/`MCP_API_TOKEN` **rotated** | exit 1, **nothing applied**, no key lost or changed; "could not read the existing trading-secrets … Nothing was applied" |
| Stored values ending in `\n`, re-run | vendor + hand-added keys wiped | exit 0, every value byte-identical |
| `--from-literal` values in kubectl argv | yes | no |

The first fix on this branch (`f300c04`) still failed rows 4 and 5:
- **Row 4, failed read:** it applied, 6 keys were lost and the generated
  credentials rotated.
- **Row 5, trailing newlines:** both newline-terminated values were stripped.

That is why the reworked read exists.

Regression test: `scripts/test_bootstrap_secrets.py`, 11 tests, run in the CI
`contracts` job. Mutation check: each of these 9 changes fails at least one
test:
1. treating any read failure as NotFound;
2. decoding carried-forward values into a shell variable;
3. matching only `kimi`, not `moonshot`;
4. making LLM keys env-only;
5. dropping the stored-Alpaca fallback;
6. dropping the carry-forward of unmanaged keys;
7. accepting half an Alpaca pair;
8. having generated keys ignore the stored value;
9. removing the overlay warning.

## Not changed

- The live k3d cluster was not re-bootstrapped (redeploy hold).
