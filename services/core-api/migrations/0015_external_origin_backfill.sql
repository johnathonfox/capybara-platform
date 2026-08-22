-- Reclassify orders this platform never placed as EXTERNAL (Origin = 3).
--
-- Through Phase 2 `oms_orders.origin` was hardcoded to MANUAL ("human via
-- gateway") for every row the OMS projected, whatever its source. On
-- 2026-08-17 three orders were found on the paper account that this platform
-- did not submit -- another environment was running against the same Alpaca
-- key -- and they were sitting in the ledger indistinguishable from orders the
-- operator had actually placed. Two of them were a same-second close-all
-- across two asset classes: a real position-flattening this system had no idea
-- had happened.
--
-- The discriminator is the client order id, and it is sound rather than
-- heuristic: every id this platform mints carries the `capy-` prefix, enforced
-- independently in four places --
--   * submit::order::new_client_order_id   mints `capy-<uuid>`
--   * submit::client_id::validate          REJECTS a caller-supplied id
--                                          without the prefix
--   * submit::protect::plan::protective_client_order_id
--                                          extends one that has it, as
--                                          `capy-<uuid>-prot-<n>`
--   * web-ui order::id                     mirrors the same shape
-- -- so an id lacking it cannot have come through our order path. Matching on
-- the prefix also keeps protective legs on the right side of the line, which a
-- match on the bare-UUID shape would have misclassified as foreign.
--
-- Narrow on purpose:
--   * `origin = 1` only. A row already classified BOT (2) or EXTERNAL (3) is
--     left alone, so re-running cannot walk a correct value backwards.
--   * The order is NOT deleted. It is broker truth: it moved the account, and
--     removing it would make the ledger disagree with the broker, which is the
--     opposite of the goal. What changes is who it is attributed to.
--
-- Deliberately not addressed here: MANUAL vs BOT. Everything of ours still
-- reports MANUAL, exactly as before -- that placeholder predates this change
-- and needs the submission record to resolve, not the id.
-- TWO independent signals, and both must agree before a row is reclassified.
-- The prefix says "this is not an id we could have minted"; the missing
-- `order_submissions` row says "we hold no record of submitting it". On the
-- database this was written against they agreed exactly -- 9 rows with both,
-- 11 with neither, nothing in between -- and requiring the conjunction means a
-- historical id that predates the `capy-` convention but IS recorded as ours
-- stays ours. Protective legs (`capy-<uuid>-prot-<n>`) are held by the prefix
-- alone, which matters because they are written to their own table rather than
-- to `order_submissions`.
UPDATE oms_orders o
   SET origin = 3
 WHERE o.origin = 1
   AND o.order_id NOT LIKE 'capy-%'
   AND NOT EXISTS (
         SELECT 1 FROM order_submissions s WHERE s.client_order_id = o.order_id
       );
