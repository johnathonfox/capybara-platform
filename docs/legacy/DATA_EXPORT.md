# Capybara Dashboard — Data Export & Migration Plan

## 1. Intro

This is a **read-only harvest** of the Capybara Dashboard's persisted data, intended to
document *what* data exists, *where* it lives, and *how* to migrate it off the legacy
system. No application code was modified and no live database was queried — every claim
below is derived from the SQLAlchemy ORM models (`app/models/`), the Alembic migrations
(`alembic/versions/`), and the service-layer storage code (`app/services/`).

The **primary store is PostgreSQL** (SQLAlchemy 2.0 async / asyncpg driver), configured
via `DATABASE_URL` in `app/config.py:62` and consumed through `app/database.py`
(`create_async_engine`). The URL shape is
`postgresql+asyncpg://<user>:<pass>@<host>:5432/<db>` (`.env.example` default db name
`alpaca_dashboard`; CLAUDE.md uses `capybara_dashboard`). There are **30 tables**, all
enumerated by `op.create_table(...)` in the migrations and confirmed against the ORM.

Secondary stores: a **blob archive** (`app/services/archive_store.py` — local fs by
default at `/tmp/capybara_archives`, S3 optional), **Redis** (all ephemeral caches), and
some **in-memory-only** caches. Live broker state (positions/account/orders) lives in
**Alpaca**, not in our DB.

**Paper vs live:** the app is multi-environment. `APP_ENV` (paper|live) selects the Alpaca
service; rows are environment-tagged where relevant (`daily_briefs.mode`,
`monthly_statements.mode`, `api_keys.environment` = "paper"|"live"). Per project memory,
production currently runs **LIVE (real money)**, so exported financial/statement/trade rows
may reflect real-money activity — treat as sensitive.

**Timestamp note:** nearly all `DateTime` columns are stored **naive-UTC** (the code calls
`datetime.now(UTC).replace(tzinfo=None)` — see the `_utcnow()` helper repeated in every
model; `trade_logs.submitted_at` explicitly documents `TIMESTAMP WITHOUT TIME ZONE`).
Treat all timestamps as UTC on export even though they carry no tz. A handful are stored as
`String(10)` date/period text instead of real dates (e.g. `agent_runs.trade_date`,
`daily_briefs.brief_date` = `YYYY-MM-DD`, `monthly_statements.period` = `YYYY-MM`).

---

## 2. Data Inventory

### Trading (bots, orders, validators, opportunities)

| Data | Where it lives | Volume-driver / notes | Owned by us vs external |
|------|----------------|------------------------|--------------------------|
| Submitted orders / fills | `trade_logs` (`app/models/trade_log.py`) | One row per order submitted through the dashboard; grows with trading activity. Links to `opportunities` + snapshots analyst framing. | **Ours** (mirror of Alpaca orders) |
| Swing-trade opportunities | `opportunities` (`app/models/opportunity.py`) | One row per scanner candidate; ~60 columns incl. full lifecycle timestamps, proposed/actual economics, MFE/MAE, `realized_pnl_r`, `shadow_outcome`. Largest "business" table. | **Ours** |
| Opportunity lifecycle events | `opportunity_lifecycle_events` (`app/models/opportunity_lifecycle_event.py`) | Append-only, immutable, hash-chained (`audit_hash`). Multiple rows per opportunity (one per state transition). Volume = opps × transitions. | **Ours** (audit chain) |
| Order-validator rejections | `order_validator_rejections` (`app/models/order_validator_rejection.py`) | One row per pre-submission rejection; postmortem/audit. | **Ours** |
| Validator dead-letter queue | `validator_dlq` (`app/models/validator_dlq.py`) | One row per structural-validator rejection (raw LLM output + failing rule). Debugging / per-model profiling. | **Ours (debug)** |
| Crypto trading bots | `crypto_bots` (`app/models/bot.py`) | Config + lifecycle only (pair, strategy, alloc, status). Small. | **Ours** |
| Crypto trade cards | `crypto_trade_cards` (`app/models/crypto_trade_card.py`) | One row per shadow/live proposal a bot emits; self-contained (survives bot deletion). Carries `realized_r`. Grows with bot ticks. | **Ours** |
| Stop-out events | `stop_events` (`app/models/stop_event.py`) | One row per OCO stop / force-close / liquidation; drives cooldown filter. | **Ours** |
| Signal snapshots | `signal_snapshots` (`app/models/signal_snapshot.py`) | One row per strategy evaluation per scoring batch. Volume = symbols × strategies × batches. | **Ours** |
| Watchlist items | `watchlist_items` (`app/models/watchlist.py`) | One row per (user, symbol). Small. | **Ours** |

### Market captures / analysis (agent runs, confidence, decisions)

| Data | Where it lives | Volume-driver / notes | Owned by us vs external |
|------|----------------|------------------------|--------------------------|
| Agent pipeline runs | `agent_runs` (`app/models/agent_run.py`) | One row per full multi-agent run; large `Text`/`JSON` columns (6 analyst reports, debates, plans, decisions, validator results, LLM usage). **Largest by row size.** Big blobs also spill to the archive store via `debate_archive_key`. | **Ours** |
| Agent run diffs | `agent_run_diffs` (`app/models/agent_run_diff.py`) | **HISTORICAL ONLY — no new writes** (write path removed in "Stage 12"). Legacy-vs-graph cutover audit. | **Ours (frozen)** |
| Confidence scores | `confidence_scores` (`app/models/confidence_score.py`) | One row per symbol per scoring batch; dual-model ensemble + price predictions + outcome tracking (`outcome_5d/10d/20d`). | **Ours** |
| Analyst decision log | `decision_log` (`app/models/decision_log.py`) | One row per completed analysis; recommendation + levels, later resolved with realized return / alpha / LLM reflection. | **Ours** |
| Analysis job queue | `analysis_jobs` (`app/models/analysis_job.py`) | Durable work queue (`queued/running/done/failed`), claimed via `FOR UPDATE SKIP LOCKED`. Transient operational state. | **Ours (ephemeral)** |
| Crypto latest-bar cache | in-memory dict `_CACHE`/`_WINDOW` in `app/services/crypto_bar_cache.py` | **Not persisted** — empty on boot, rebuilt from the asp feed. | **Ours (ephemeral)** |
| Per-symbol screener trace | none — computed on demand in `app/services/screener_trace.py` | **Not persisted** (returns a list; only reads `app_configs`). Debug tool. | **Ours (transient)** |

### User / account / auth

| Data | Where it lives | Volume-driver / notes | Owned by us vs external |
|------|----------------|------------------------|--------------------------|
| Users | `users` (`app/models/user.py`) | **PII + SECRETS**: email, name, phone, `hashed_password`, `role`, per-user `alpaca_api_key`/`alpaca_secret_key`, `totp_secret`, `mfa_enabled`. Small row count, highest sensitivity. | **Ours (PII)** |
| API keys | `api_keys` (`app/models/api_key.py`) | Alternate credential per user; stores only `key_id` + HMAC `key_hash` (raw key never persisted). `environment` = paper/live. | **Ours (creds)** |
| Revoked refresh tokens | `revoked_tokens` (`app/models/revoked_token.py`) | JTI blocklist; rows past `expires_at` are safely purgeable. | **Ours (ephemeral)** |
| Audit log | `audit_logs` (`app/models/audit_log.py`) | One row per user action (action, resource, ip, user-agent). FK → users. Grows with usage. | **Ours** |
| In-dashboard notifications | `notifications` (`app/models/notification.py`) | One row per notification per user. | **Ours** |
| Investor profiles | `investor_profile.py` → `investor_profiles` | One row per user (unique) — horizon, sizing caps, exclusions, risk tolerance, notes. Feeds agent prompts. | **Ours** |
| App config (dynamic) | `app_configs` (`app/models/app_config.py`) | Key-value runtime config (incl. `deep_think_model_override`, signal toggles, `investor_profile_markdown`). Small but load-bearing. | **Ours** |
| Config snapshots | `config_snapshots` (`app/models/config_snapshot.py`) | Versioned history of signal/filter/scanner configs + 12-char hashes. **Needed to interpret the `*_config_hash` columns** on opportunities/agent_runs/rejections. | **Ours** |

### Financial (net worth, statements, briefs)

| Data | Where it lives | Volume-driver / notes | Owned by us vs external |
|------|----------------|------------------------|--------------------------|
| Net-worth accounts | `net_worth_accounts` (`app/models/net_worth.py`) | One row per tracked account (manual + aggregator-linked); balances, masks, asset_class. | **Ours** (aggregated) |
| Net-worth snapshots | `net_worth_snapshots` (same file) | One row per (user, day) — total assets/liabilities/net worth. | **Ours** |
| Per-account balance history | `account_balance_history` (same file) | One row per (account, day). Volume = accounts × days. | **Ours** |
| Plaid items | `plaid_items` (same file) | **SECRET**: stores `plaid_access_token` in plaintext + institution + sync cursor. | **Ours (creds)** |
| Finicity customers | `finicity_customers` (same file) | Maps user → Finicity `customer_id`. | **Ours** |
| Monthly statements (index) | `monthly_statements` (`app/models/monthly_statement.py`) | One row per (account, mode, period, version). **`artifact_json` + `carry_lots_json` hold the full statement inline** (durable copy of the archive blob). Reconciliation fields. | **Ours (financial record)** |
| Daily briefs | `daily_briefs` (`app/models/daily_brief.py`) | One row per generated brief; `body_md` + `context_json`. Multiple per day allowed. | **Ours** |

### Archive / blob store

| Data | Where it lives | Volume-driver / notes | Owned by us vs external |
|------|----------------|------------------------|--------------------------|
| Debate transcripts / news context / card payloads | Archive store: local fs `archive_local_dir` (default `/tmp/capybara_archives`) **or** S3 `archive_s3_bucket` (`app/services/archive_store.py`, config `app/config.py:660-680`) | gzipped JSON, key format `{type}/{yyyy}/{mm}/{dd}/{uuid}.json.gz`. Referenced by `agent_runs.debate_archive_key` etc. **Default local dir is under `/tmp` → ephemeral / lost on reboot unless S3 or a persistent dir is configured.** | **Ours (blob)** |
| Statement artifacts + carry-out lots | Same archive store, keys `statements/{account}/{mode}/{YYYY-MM}/v{n}.json[.lots.json]` (`app/services/statements/store.py`) | Canonical statement JSON + FIFO carry-lot sidecar. **Also mirrored into `monthly_statements.artifact_json`/`carry_lots_json`** in Postgres (durable), so the DB copy is the safer source. | **Ours (blob)** |

### External (NOT exported from us — re-fetchable from source)

| Data | Where it lives | Notes |
|------|----------------|-------|
| Positions / account / orders / activities | **Alpaca** (broker) | Authoritative broker state, re-fetchable via the Alpaca API. `trade_logs` is our local mirror of submissions only. Do **not** export from us. |
| Market/news/crypto/macro data | Polygon(Massive), Finnhub, Alpha Vantage, FRED, CoinGecko/CoinDesk, StockTwits, yfinance | Third-party source data; cached transiently in Redis. Re-fetchable; nothing to export. |
| Redis caches | Redis (`REDIS_URL`) — rate limiting, token-revocation cache, market-data cache (`massive_client`), finbert, dark_scanner, positions_view, symbol_lookup, telegram/notifications | All **ephemeral / regenerable**. Not a system of record. |

---

## 3. Export Plan

Recommended layout under an `export/` root:

```
export/
  postgres/<table>.csv          # tabular relational tables
  postgres/jsonl/<table>.jsonl  # tables with large JSON/Text blobs
  postgres/schema.sql           # pg_dump --schema-only (DDL + FKs + indexes)
  postgres/full.dump            # pg_dump -Fc (belt-and-suspenders, restorable as-is)
  archive/                      # tar of the blob store (or `aws s3 sync`)
```

### Recommended per-group mechanism

**Whole-DB baseline (do this first):** a single custom-format dump captures everything
restorably and is the safest fallback:
```
pg_dump -Fc "$DATABASE_URL_SYNC" -f export/postgres/full.dump      # note: use a psql/libpq URL, not the +asyncpg one
pg_dump --schema-only "$DATABASE_URL_SYNC" -f export/postgres/schema.sql
```
(Strip `+asyncpg` from the URL for `pg_dump`/`psql`.)

**Tabular relational tables → CSV** via `\copy` (client-side, no server fs access needed):
```
psql "$URL" -c "\copy (SELECT * FROM users)            TO 'export/postgres/users.csv'            WITH CSV HEADER"
psql "$URL" -c "\copy (SELECT * FROM trade_logs)       TO 'export/postgres/trade_logs.csv'       WITH CSV HEADER"
# ...one per table...
```
Good CSV targets: `users`, `api_keys`, `audit_logs`, `notifications`, `watchlist_items`,
`revoked_tokens`, `trade_logs`, `stop_events`, `signal_snapshots`, `crypto_bots`,
`crypto_trade_cards`, `order_validator_rejections`, `net_worth_accounts`,
`net_worth_snapshots`, `account_balance_history`, `plaid_items`, `finicity_customers`,
`investor_profiles`, `decision_log`, `monthly_statements` (scalar cols),
`config_snapshots`, `app_configs`, `daily_briefs` (scalars).

**Nested / large-blob tables → JSONL** (CSV mangles embedded JSON; JSONL keeps structure):
Use these for tables dominated by `JSON`/`Text`:
- `agent_runs` (6 report `Text` cols + `investment_debate`/`risk_debate`/`config`/`usage_by_model` JSON)
- `agent_run_diffs` (`field_diffs` JSON)
- `confidence_scores` (`claude_raw`/`secondary_raw`/`technical_signals`/`enrichment_data` JSON)
- `opportunities` (`shadow_outcome` JSON + long `thesis`/`analyst_reasoning` Text)
- `opportunity_lifecycle_events` (`event_metadata` JSON — **preserve `audit_hash` exactly**; do not reformat, or chain verification breaks)
- `order_validator_rejections` (`context` JSON)
- `validator_dlq` (`raw_output` Text)
- `monthly_statements` (**`artifact_json` + `carry_lots_json`** — this is the durable statement copy; JSONL is mandatory here)
- `daily_briefs` (`context_json` JSON + `body_md`)
Mechanism, e.g.:
```
psql "$URL" -Atc "SELECT row_to_json(t) FROM agent_runs t" > export/postgres/jsonl/agent_runs.jsonl
```

**Large market-capture tables → Parquet (optional):** if `signal_snapshots`,
`confidence_scores`, `crypto_trade_cards`, or `account_balance_history` are high-volume,
convert the CSV/JSONL to Parquet for compact analytical storage (columnar, typed). Not
required for correctness — only if size warrants.

**Archive blob store → raw file copy:**
```
# local backend:
tar czf export/archive/capybara_archives.tgz -C "$archive_local_dir" .
# S3 backend:
aws s3 sync "s3://$archive_s3_bucket/$archive_s3_key_prefix" export/archive/
```
Because the default `archive_local_dir` is under `/tmp`, verify the *actual* configured dir
before assuming blobs exist; on many boots this directory is empty and the durable data
lives in the DB (`monthly_statements.artifact_json`, `agent_runs.*_report` inline columns).

**Statements/briefs → pass-through:** already covered — `monthly_statements` (JSONL) is the
durable statement copy, `daily_briefs.body_md` is the delivered markdown. No separate PDF
export needed (`app/services/statements/pdf.py` renders PDFs on demand from the JSON; regen
after migration rather than exporting binaries).

**Redis → skip (do not export):** rate-limit counters, token-revocation cache, and market
caches are all regenerable. If you want a throwaway snapshot, `redis-cli --rdb dump.rdb`,
but there is no system-of-record data here.

### MUST-KEEP vs SAFE-TO-DROP

**MUST-KEEP (system-of-record; irreplaceable):**
`users`, `api_keys`, `investor_profiles`, `audit_logs`, `app_configs`, `config_snapshots`,
`trade_logs`, `opportunities`, `opportunity_lifecycle_events`, `order_validator_rejections`,
`crypto_bots`, `crypto_trade_cards`, `stop_events`, `signal_snapshots`, `watchlist_items`,
`agent_runs`, `confidence_scores`, `decision_log`, `net_worth_accounts`,
`net_worth_snapshots`, `account_balance_history`, `plaid_items`, `finicity_customers`,
`monthly_statements`, `daily_briefs`, `notifications`, **plus the archive blob store**
(debate transcripts + statement artifacts). = 25 tables + blobs.

**SAFE-TO-DROP (ephemeral / regenerable / debug):**
`analysis_jobs` (transient work queue), `revoked_tokens` (self-expiring blocklist),
`validator_dlq` (debug DLQ — keep only if you want per-model rejection profiling history),
`agent_run_diffs` (frozen cutover-audit, no new writes — archive if you care about the
audit trail, otherwise droppable), **all Redis**, the in-memory `crypto_bar_cache`, and the
non-persisted `screener_trace`. = 4 low-value tables + all caches.

**External, do not export from us:** Alpaca positions/account/orders/activities and all
third-party market data (re-fetchable at source).

---

## 4. Ordering & Gotchas

**FK restore order** (parents before children — key FKs, all reference `users.id` unless
noted):
1. `users` (root of almost everything)
2. `plaid_items` (FK → users) → then `net_worth_accounts` (FK → users, plaid_items) →
   `account_balance_history` (FK → net_worth_accounts, users)
3. `agent_runs` (no FK) → then `opportunities` (FK → agent_runs) →
   `analysis_jobs` (FK → opportunities, users), `opportunity_lifecycle_events`
   (FK → opportunities), `order_validator_rejections` (FK → opportunities),
   `trade_logs` (FK → users, opportunities), `decision_log` (FK → agent_runs),
   `validator_dlq` (FK → agent_runs), `agent_run_diffs` (FK → agent_runs)
4. `crypto_bots` (FK → users) → `crypto_trade_cards` (FK → crypto_bots, users)
5. `finicity_customers`, `net_worth_snapshots`, `api_keys`, `audit_logs`, `notifications`,
   `revoked_tokens`, `investor_profiles`, `watchlist_items` (all FK → users)
6. No-FK / standalone: `app_configs`, `config_snapshots`, `confidence_scores`,
   `signal_snapshots`, `stop_events`, `monthly_statements`, `daily_briefs`
- Deletion semantics vary: several FKs are `ondelete=SET NULL` (`agent_run_diffs`,
  `opportunities.agent_run_id`, `trade_logs.opportunity_id`, `order_validator_rejections`,
  `decision_log`, `validator_dlq`, `analysis_jobs.triggered_by_user_id`) and a few are
  `CASCADE` (`analysis_jobs.opportunity_id`, `opportunity_lifecycle_events.opportunity_id`,
  `investor_profiles.user_id`). A `pg_dump -Fc` restore preserves all of this automatically
  — prefer it over hand-ordered CSV loads if you can.

**PII / secrets (handle with care, do not commit to any repo):**
- `users`: `hashed_password`, `alpaca_api_key`, `alpaca_secret_key` (plaintext broker
  creds), `totp_secret` (MFA seed), plus email/name/phone PII.
- `plaid_items.plaid_access_token`: plaintext bank aggregation token.
- `api_keys.key_hash`: HMAC (not reversible, but still a credential artifact).
- Encrypt the export at rest; rotate the Alpaca + Plaid credentials during/after migration
  rather than trusting the exported copies.

**Large tables (size, not necessarily row count):**
- `agent_runs` — biggest per-row (multiple long `Text` reports + JSON debates). Export as
  JSONL; consider streaming rather than one giant query.
- `opportunities` — ~60 columns; wide but manageable.
- `signal_snapshots`, `confidence_scores`, `account_balance_history`,
  `crypto_trade_cards` — highest row-count growth (per-symbol × per-batch / per-day / per-tick).

**Timezone:** all timestamps are **naive-UTC** (see §1). When loading into a tz-aware
target, stamp them UTC — do not let the loader assume local time. Watch the `String`-typed
date/period columns (`trade_date`, `brief_date`, `period`) — they are text, not dates.

**Audit-chain integrity:** `opportunity_lifecycle_events.audit_hash` is a sha256 over the
canonicalized row (`verify_audit_chain`). Export/round-trip the JSON `event_metadata` and
`timestamp` **byte-for-byte**; any reserialization drift will make the chain fail
verification on the new system.

**Config-hash interpretability:** `opportunities`, `agent_runs`, and
`order_validator_rejections` carry `signal_config_hash` / `filter_config_hash` /
`scanner_version`. These are only meaningful alongside `config_snapshots` (the payload⇄hash
history). Keep `config_snapshots` even though it looks like "just config."

**Statement duplication:** the full monthly statement exists both in the blob store and in
`monthly_statements.artifact_json`. The **DB copy is the durable one** (blob default lives
under `/tmp`). Rely on the DB JSONL export; treat the blob tar as a secondary copy.
