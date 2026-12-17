-- Forward P/E and forward PEG on the index watch's board (operator
-- 2026-12-17): Finnhub's `forwardPE` and `forwardPEG`, already in each
-- row's stored `raw` metric object, so existing rows fill from it now
-- rather than at the next daily read.
ALTER TABLE watch_fundamentals
    ADD COLUMN forward_pe NUMERIC,
    ADD COLUMN forward_peg NUMERIC;

UPDATE watch_fundamentals
   SET forward_pe = CASE WHEN jsonb_typeof(raw -> 'forwardPE') = 'number'
                         THEN (raw ->> 'forwardPE')::numeric END,
       forward_peg = CASE WHEN jsonb_typeof(raw -> 'forwardPEG') = 'number'
                          THEN (raw ->> 'forwardPEG')::numeric END
 WHERE raw IS NOT NULL;
