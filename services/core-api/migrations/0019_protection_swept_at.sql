-- #125: the protection sweep pages by INSTRUMENT, least recently swept first.
--
-- Rows used to be paged oldest first, 100 at a time. A long-lived position that
-- kept adding entries kept its rows on that page, and a new unprotected entry
-- on another instrument could sit off it for as long as that position lived.
--
-- `protection_swept_at` is when a sweep pass last took this row. NULL means
-- never: a new entry's instrument leads the next pass, and every instrument is
-- reached within ceil(instruments / page size) passes. The same column rotates
-- the per-instrument row window, so an instrument above that cap has every row
-- reached too.
--
-- No new index: measured on a 300k-row ledger, the sweep's queries are
-- dominated by the join to oms_orders, and an (instrument_id, ...) partial
-- index did not help (docs/verification/2026-09-16-sweep-reads-once-per-instrument.md).
--
-- Bookkeeping only. It never decides whether a row is protected, and a NULL
-- (every row written before this column) simply sorts first.
ALTER TABLE order_submissions
    ADD COLUMN IF NOT EXISTS protection_swept_at TIMESTAMPTZ;
