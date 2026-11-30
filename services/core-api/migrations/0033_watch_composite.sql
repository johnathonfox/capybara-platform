-- Recommendations graded on the constituents, not SOXL (operator
-- 2026-11-30: "all data about soxl should come from the underlying
-- constituent stocks"; "the weights should equal the sox index"). SOXL's
-- own move stays beside each grade as a reference.
ALTER TABLE watch_recommendations
    ADD COLUMN IF NOT EXISTS constituent_prices JSONB NOT NULL DEFAULT '{}',
    ADD COLUMN IF NOT EXISTS constituent_weights JSONB NOT NULL DEFAULT '{}';
ALTER TABLE watch_grades
    ADD COLUMN IF NOT EXISTS composite_return_pct NUMERIC,
    ADD COLUMN IF NOT EXISTS constituents_used INTEGER;
