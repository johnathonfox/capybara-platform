-- One take per wave of pages (operator 2026-12-06: Friday's six takes, the
-- day's whole allowance, went on one market-wide gap by 06:37 PT). A review
-- now covers its page and every other page within WATCH_REVIEW_WAVE_MINS of
-- it; the pages it covered are kept here so none is taken up again.
ALTER TABLE watch_reviews
    ADD COLUMN IF NOT EXISTS wave_event_ids BIGINT[] NOT NULL DEFAULT '{}';
