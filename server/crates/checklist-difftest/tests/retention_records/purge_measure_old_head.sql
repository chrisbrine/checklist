-- CL-682 measurement: every terminal receipt in one statement, as the receipt
-- match ran before CL-682. `receipts_match.sql` follows.
WITH candidates AS NOT MATERIALIZED (
    SELECT c.* FROM checklist.commands c WHERE c.state IN ('succeeded','failed')
)
