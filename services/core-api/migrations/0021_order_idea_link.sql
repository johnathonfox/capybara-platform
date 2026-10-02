-- PLAN B8 (DECISIONS 21): which trade idea, if any, an order was loaded from.
--
-- Metadata only. It never affects risk, sizing or the order sent to the
-- broker. Deliberately NOT a foreign key: an order must never be refused, or
-- its write-ahead row lost, because an idea row is missing or malformed. The
-- idea's own transition to `submitted` happens separately and best-effort.
ALTER TABLE order_submissions ADD COLUMN IF NOT EXISTS idea_id TEXT;
CREATE INDEX IF NOT EXISTS order_submissions_idea_idx
    ON order_submissions (idea_id) WHERE idea_id IS NOT NULL;
