# Pause the daily idea scan from the web UI: design

**Operator request (2026-10-24):** "can i have an admin toggle to turn off the
daily analysis of the scanner/ideas too. if i'm not testing it there isn't much
reason to have the committee auto grade stocks."

**Status:** design, built in one PR. The touch points were mapped from code at
`f84644f` (three readers: core-api; idea-scout; committee, UI and docs).

## What "paused" means

- **No scan.** idea-scout does not run the scheduled 08:30 ET scan. A scan that
  would have been due today is marked done with the note `paused`, so lifting
  the pause later the same day does not scan straight away. The next scan runs
  at the next slot.
- **No grading of scan ideas.** core-api refuses new scan candidates. It does
  not hand unanalysed scan ideas to the committee worker or to context
  gathering. They wait, and expire at their usual `expires_at` (24 h).
- **Analyze still works.** The operator's own Analyze requests are gathered and
  graded as today.
  - **A symbol with a waiting scan idea:** Analyze returns the open idea for
    that symbol, as today. If that idea is a waiting scan idea, Analyze now also
    marks it as requested by the operator (`requested_by`). A requested scan
    idea is claimed like an ad hoc one, paused or not.
- **Nothing else changes:**
  - the committee worker keeps polling, and reads `idle` when only held ideas
    wait;
  - the order path and every other idea route stay as they are.
- **Env still arms.** `IDEA_SCOUT_ENABLED` and `IDEA_WORKER_ENABLED` decide
  whether the services run at all. The setting only pauses what they arm. Where
  the scout is off (livebox, prod), the UI offers no control.

## The settings store (DECISIONS 26)

**Shared types:** `crates/contracts/src/admin_settings.rs` holds the wire types
and the allow-list: `KNOWN`, `IDEA_DAILY_SCAN`, `on` or `paused`, default
`on`.

**Migration `0029_admin_settings.sql`:**

```sql
CREATE TABLE IF NOT EXISTS admin_settings (
    key        TEXT PRIMARY KEY CHECK (key ~ '^[a-z][a-z0-9_]{0,62}$'),
    value      TEXT NOT NULL CHECK (length(value) BETWEEN 1 AND 64),
    updated_by TEXT NOT NULL,
    updated_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE TABLE IF NOT EXISTS admin_setting_history (
    id         BIGSERIAL PRIMARY KEY,
    key        TEXT NOT NULL,
    value_old  TEXT NOT NULL,
    value_new  TEXT NOT NULL,
    changed_by TEXT NOT NULL,
    changed_at TIMESTAMPTZ NOT NULL DEFAULT now()
);
CREATE INDEX IF NOT EXISTS admin_setting_history_key_idx
    ON admin_setting_history (key, id DESC);
```

- The SQL checks no list of keys or values. The allow-list is Rust's `KNOWN`,
  so a new setting needs no constraint change.
- A missing row means the default.

**Routes:** in a new `services/core-api/src/settings/` module, mounted
unconditionally. They are not part of `admin::router`, which exists only when
submission is armed.

| Route | Guard | Answer |
|---|---|---|
| `GET /settings/{key}` | any signed-in caller (the service principal included) | 200 `SettingView`. An unknown key is 404 `unknown_setting`. |
| `POST /settings/{key}`, body `SetSetting` | `require_admin` (never the service principal) and CSRF | 200 `SettingView` with `changed`. An unknown key is 404, a value the key does not take is 422 `bad_value`, a malformed body 400. |
| `GET /settings/{key}/history?limit=` | `require_admin` | 200 `SettingHistory`, newest first. `limit` is clamped like `admin/history.rs`. |

**A change is one transaction:**
1. Take `pg_advisory_xact_lock` on a settings lock key.
2. Read the value in force (the stored one, else the default).
3. Return `changed: false` if the new value equals it.
4. Otherwise upsert `admin_settings` and insert one `admin_setting_history`
   row: `value_old` is the value in force before, `changed_by` the caller's
   username.

`admin_actions` (`/admin/actions`) is not used. It is the emergency-sweep log,
and the web UI reads any other row there as an unreadable sweep.

## core-api behaviour while paused

- **`POST /ideas/candidates`:**
  - read the setting once at the top;
  - when paused, answer **409 `{"error":"scan_paused"}`**;
  - insert nothing and do **not** call `record_scan`. Otherwise today's
    `idea_scans` row would read as "already ran today" after an unpause and a
    restart.
- **`db::claim_analysis` and `db::claim_context`:** each stays one SQL
  statement. Add to its `WHERE`:

  ```sql
  AND (origin = 'adhoc' OR requested_by IS NOT NULL
       OR NOT EXISTS (SELECT 1 FROM admin_settings WHERE key = $k AND value = 'paused'))
  ```

  Order by `(origin = 'adhoc' OR requested_by IS NOT NULL) DESC, created_at`.
  `$k` is bound from `admin_settings::IDEA_DAILY_SCAN`, and `'paused'` from
  `idea_daily_scan::PAUSED`.
- **`POST /ideas/claim`'s answers do not change.** 204 when nothing is
  claimable; the worker maps any other answer to an error state.
- **`POST /ideas/analyze`:** when the open idea it returns is a scan idea in
  `pending`, `gathering`, `ready` or `analyzing` with `requested_by` null, set
  `requested_by` to the caller's username. `analyzing` is included because a
  run whose lease lapses goes back to `ready`, where the pause would
  otherwise hold it. This happens paused or not. The
  ad hoc daily cap keeps counting only `origin = 'adhoc'` rows.
- **The expiry sweep** is unchanged. A lapsed `analyzing` idea goes back to
  `ready`, where the predicate holds it while paused.

## idea-scout

- **Reading the setting.** Every tick reads `GET /settings/idea_daily_scan`
  through its core-api client.
  - `on` is false and `paused` is true. Any other value, a `set_at` it
    cannot read, a 204 or an error is a failed read.
  - A successful read sets `scan_paused` and `scan_switch_read_at_ns` on the
    report. The scout logs only when the value changes.
- **A due tick** decides from core-api's answers alone (the pure `gate`), so
  a restart cannot change the outcome. On a due tick with no attempt made yet
  in this process, the scout first asks whether today's scan already ran, as
  it did before the pause existed. Then, in order:
  1. **Today's scan already ran:** today is done with `ALREADY_RAN_TODAY`,
     whatever the switch says. A pause set after the scan posted does not
     read as a paused day.
  2. **Either question unanswered** (the setting, or whether today ran):
     defer (`CORE_API_UNREACHABLE`, `deferred_at_ns`), and do not scan.
  3. **Paused, or paused through the slot:** do not scan. Mark today done
     (`scan_day = (today, attempts, true)`, `day_note = PAUSED`), so no
     attempt is used. "Through the slot" is a setting now `on` whose last
     change (`set_at`) is today in New York at or after the slot: with two
     values and changes recorded only when the value changes, it was paused
     until then. This is what keeps a resume after the slot from scanning
     that day when the scout restarts (a deploy) the same day. It errs
     towards no scan: a pause that began after the slot while no scout was
     running counts too.
  4. **Otherwise:** scan.
- **No scan due:** a failed read keeps the last known value, with no note. A
  read error must never return early from the tick, because `contexts()`
  still has to run for Analyze ideas. Paused, the report's note for today is
  `PAUSED`, unless today's scan already ran or it is a weekend.
- **A `409 scan_paused` from `POST /ideas/candidates`** (the setting changed
  mid-scan) is treated as step 3, not as a failed attempt.
- **The report while paused:**
  - `schedule.due` is false and `schedule.next_at_ns` is `None`;
  - `today.note` is `paused` (weekend and done-today still win);
  - `scan_paused` is `Some(true)`.
- **Context gathering (`contexts()`)** runs on every tick, as today.
- **Macro snapshots:** these are stored only by a scan. While paused, Analyze
  runs get no macro snapshot for their session, as at weekends today. That loss
  is documented and accepted.

## Web UI

- **`api.rs`:**
  - `#[server] idea_scan_setting() -> SettingView`, using `forward_get_json` on
    `/settings/idea_daily_scan`;
  - `#[server] set_idea_scan(paused: bool, csrf_token: Option<String>)`. Its
    first statement is `require_same_origin`. It posts through
    `forward_post_json_csrf` to the fixed path. A transport error returns
    "may have taken effect, re-read", and a non-2xx returns "refused" with
    core-api's `error`, as `post_activation` does with `ActivationOutcome`.
- **The control** sits on the **Ideas screen** next to the pipeline strip. It
  is not on the admin screen, which exists only when submission is armed.
  - **What it shows:** "Daily idea scan: On" or "Paused by NAME at TIME".
  - **Who can change it:** only admins (`current_user`, role `admin`). Others
    see the state, read-only.
  - **Confirming a pause:** a two-step confirm that states the consequence:
    "No scan runs and the committee does not grade scan ideas until you resume;
    Analyze still works."
  - **When the scout is off on this deployment** (report `enabled: false`):
    no control, and today's "IDEA_SCOUT_ENABLED is off" line stays.
- **The pipeline strip:**
  - the schedule line reads paused and never says "due now";
  - today's line has a `paused` arm;
  - while paused, the worker row adds "Scan ideas are held while the daily scan
    is paused; Analyze requests still run";
  - the empty Ready tab's hint no longer promises a scan.
- **Wording:** the control is called "Daily idea scan". The `/scanner` screen
  is a different service and is untouched.

## Docs

- **DECISIONS 26:**
  - an admin setting stored in core-api may only narrow what env arms, or
    choose among options env arms; it never arms anything;
  - secrets and endpoints stay in env;
  - an unset key reads as its default;
  - every change records who, when, old and new;
  - no setting sits in an order path.
- **Runbook** (`docs/runbooks/trade-ideas.md`):
  - the pause comes first under "To pause it";
  - env off is for a full stop;
  - the automatic day and the live gate's paused-day rule.
- **CLAUDE.md:** the current-state line and the config convention.
- **PLAN:** a section for this.
- **ETF spec §9** reuses this store: `etf_holdings_source` is its second key,
  and the ETF look-through's own migration moves to 0030 (amended in this
  PR, after the ETF PR merged).

## The F-44 D live gate

- A day the scout skipped for the pause (no scan recorded for the date) is
  not a scan day: paused at the slot, paused after it (mid-scan or between
  failed attempts), or resumed after it. It neither counts toward the five
  nor fails the zero-candidates clause.
- A scan day is void only when the pause may have cost it a verdict: one of
  its scan ideas expired unjudged, and a paused interval of the setting's
  history overlaps that idea's life (`created_at` to `expires_at`). That
  includes an idea held until shortly before its expiry and not reached after
  the resume. The 40% denominator would otherwise count an idea the pause kept
  from the committee. A pause after the scan posted does
  not void the day by itself: a day with zero candidates, or whose scan ideas
  were all graded (before the pause, or after a resume within their 24 h),
  counts.
- The live record lists paused and void days from the setting's history, and
  the five days move later by that many.

## Tests

- **contracts:** the allow-list and the wire shapes (done).
- **core-api integration tests** (Postgres-gated, `services/core-api/tests/`):
  - **the settings routes:**
    - an admin's change gives one history row;
    - setting the value already in force records nothing;
    - trader, service and unauthenticated writes get 403;
    - reads work for the service principal;
    - an unknown key is 404, a bad value 422;
    - history is admin only;
  - **the ideas behaviour while paused:**
    - candidates get 409 and no `idea_scans` row;
    - a ready scan idea is not claimed and a ready ad hoc idea is;
    - context claims likewise;
    - Analyze on the symbol makes the scan idea claimable;
    - after unpausing, the scan idea is claimable;
  - `pool()` deletes the setting first, so a failed test cannot leave the
    pause on.
- **idea-scout units:** the pure tick gate (already ran over a pause, either
  question unanswered, paused, paused through the slot, a restart after a
  resume the same day, done, weekend, the 409), the report while paused, and
  the client's decode (`set_at` included).
- **web-ui units:** the schedule, today and worker lines while paused, and a
  report without the pause fields.
