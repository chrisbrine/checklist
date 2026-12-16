-- One page of terminal receipts in the store: primary keys after ($4,$5) and
-- up to ($6,$7). A NULL bound leaves that side open.
WITH candidates AS NOT MATERIALIZED (
    SELECT c.* FROM checklist.commands c
    WHERE c.state IN ('succeeded','failed')
      AND ($4::text IS NULL OR (c.principal,c.command_id) > ($4::text COLLATE "C",$5::text COLLATE "C"))
      AND ($6::text IS NULL OR (c.principal,c.command_id) <= ($6::text COLLATE "C",$7::text COLLATE "C"))
)
