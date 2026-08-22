-- F-7: the protection sweep could not see an unprotected EQUITY position, and
-- could never stop seeing a CLOSED crypto one. Both from one cause -- it asked
-- our own submission metadata "did this entry request a post-fill stop?"
-- instead of asking the broker "is this position guarded?".
--
-- `protective_stop_px` meant two things at once: the LEVEL to protect, and
-- "core-api must place it after the fill". Only crypto needs the second
-- meaning (Alpaca refuses an attached bracket there, R-BL9), so an equity
-- entry -- whose stop rides in its bracket legs -- recorded neither and was
-- structurally absent from `all_wanted`. Cancel those legs and nothing in the
-- platform knew the position had ever wanted a stop.
--
-- `protection_shape` splits the two meanings apart. `protective_stop_px` now
-- means "the level this position wants protected" for BOTH shapes, and this
-- column carries who holds it.
--
-- NULL reads back as 'post_fill' (`ProtectionShape::from_db`): every row
-- written before this column existed recorded a level only in the crypto
-- shape, because that was the only shape that recorded one at all. So the
-- default is not a guess -- it is what those rows already were.
ALTER TABLE order_submissions
    ADD COLUMN IF NOT EXISTS protection_shape TEXT;

-- The other half of F-7. A row stayed a sweep candidate forever once its
-- position closed: `protective_order_id` is cleared when the stop is cancelled
-- for the close (correct -- it is what allows re-arming), but nothing ever
-- marked the row DONE. Two BTC entries from 2026-08-17 sat permanently in
-- `ProtectStats { wanted: 2, placed: 0, not_settled: 2 }`, which is worse than
-- noise: a genuinely unprotected position would have read as `not_settled: 3`
-- and looked like more of the same.
--
-- Set only when the broker POSITIVELY reports no position (a lookup error or a
-- 404-mapped zero is not evidence -- that exact confusion hid a live
-- unprotected position on 2026-08-04).
ALTER TABLE order_submissions
    ADD COLUMN IF NOT EXISTS protection_retired_at TIMESTAMPTZ;

-- The sweep's candidate predicate. Partial, because the sweep only ever asks
-- for rows that want protection and have not been retired.
CREATE INDEX IF NOT EXISTS order_submissions_wants_protection_idx
    ON order_submissions (ts_submitted, client_order_id)
    WHERE protective_stop_px IS NOT NULL AND protection_retired_at IS NULL;
