-- What produced each agent run: per model role, a stable id over its prompt,
-- model and settings, and a hash of what it read
-- (contracts::run_fingerprint). Hashes only, never prompt or input text.
-- NULL on runs from before this, and on a run no model answered.
-- To group by the exact agent: fingerprint -> 'roles' -> 0 ->> 'id' on the
-- one-role tables, or jsonb_array_elements(fingerprint -> 'roles').
ALTER TABLE watch_sweeps ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE watch_morning ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE watch_reviews ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE watch_news ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE levels_asks ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE idea_runs ADD COLUMN IF NOT EXISTS fingerprint JSONB;
ALTER TABLE strategy_brief_runs ADD COLUMN IF NOT EXISTS fingerprint JSONB;
