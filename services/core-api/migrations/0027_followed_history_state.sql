-- History loading for followed equities (DECISIONS 23, issue #257). Additive
-- to 0026.
--
-- The loader (`backfill --load-followed`, the `history-loader` CronJob)
-- claims an equity by moving `history_state` from `none` to `loading`, loads
-- its 3 years of SIP minutes and its gap statistic, then sets `loaded`; on a
-- failure it sets `none` again so the next run retries. A run that dies
-- mid-load leaves `loading` behind, so a claim older than the loader's own
-- deadline is taken again: that needs the time of the last change.
--
-- `history_failures` counts the loads that failed, so a symbol that never
-- loads is visible on `GET /followed-equities` instead of only in a log.
ALTER TABLE followed_equities
    ADD COLUMN IF NOT EXISTS history_state_at TIMESTAMPTZ,
    ADD COLUMN IF NOT EXISTS history_failures INT NOT NULL DEFAULT 0;
