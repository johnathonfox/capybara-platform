-- Which definition of its source made each recommendation (the
-- pre-registration's versions and records), so the track record is judged
-- per version instead of pooling them
-- (docs/verification/2026-11-30-recommendation-grading-preregistration.md).
ALTER TABLE watch_recommendations ADD COLUMN IF NOT EXISTS version INTEGER;

-- A sweep's is its row's, with the two labels the run log corrects: sweep #1
-- ran version 1 (the column was added later, defaulting to 2), and rows
-- labelled 5 from 2026-12-01 17:45 UTC ran version 6.
UPDATE watch_recommendations r
   SET version = CASE
         WHEN s.id = 1 AND s.created_at < '2026-12-01 00:00+00' THEN 1
         WHEN s.version = 5 AND s.created_at >= '2026-12-01 17:45+00' THEN 6
         ELSE s.version END
  FROM watch_sweeps s
 WHERE r.source = 'sweep' AND r.dedupe_key = 'sweep:' || s.id;

-- The rules' record 2 starts at the deploy of the risk input "Earnings by
-- next session" (W10). Its first appearance in the stored scores is that
-- deploy; before it, record 1.
UPDATE watch_recommendations
   SET version = CASE WHEN issued_at >= (
         SELECT min(as_of) FROM watch_scores
          WHERE payload -> 'risk' -> 'contributions' @> '[{"name": "Earnings by next session"}]')
         THEN 2 ELSE 1 END
 WHERE source = 'rules';
