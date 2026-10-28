-- An idea's context records how many trading days ago the symbol's last
-- earnings report came out, when one is out inside idea-scout's lookback
-- (operator 2026-10-28: an issued report is a past catalyst, not upcoming
-- risk). NULL for no recent report and for every context stored before.
ALTER TABLE trade_idea_contexts ADD COLUMN IF NOT EXISTS earnings_reported_days_ago INT;
