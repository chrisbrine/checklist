-- Run under the corpus fence after an unlocked `receipts_all.sql` match. $4 is
-- the oldest transaction that match's snapshot could not see. A receipt's
-- match reads its own command row, the operations that name it and its
-- payload. Commands and operations are never deleted, and a payload cannot
-- change or go while a command names it. So a receipt whose match can differ
-- now was written at or after $4, has an operation written at or after $4, or
-- was one the match found ($5, $6). Every writer of these tables takes the
-- fence first (`retention_proof_lock`), so this statement sees them all.
--
-- Each row's last writer is its indexed `write_xid` (migration 070224), so only
-- rows written since $4 are read. A row another transaction committed has a
-- writer below this snapshot's xmax. A row this purge transaction wrote itself
-- carries its own xid (at or above xmax) and is left out; the purge writes no
-- command or operation before this reread. A row restored from another
-- cluster's dump can also carry a higher `write_xid`; the restore wrote it
-- before $4, so the bound leaves it out and keeps the read to recent rows.
WITH changed AS MATERIALIZED (
    SELECT principal,command_id FROM checklist.commands
     WHERE write_xid >= $4::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal,command_id FROM checklist.operations
     WHERE write_xid >= $4::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal,error_command_id FROM checklist.operations
     WHERE error_command_id IS NOT NULL
       AND write_xid >= $4::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal COLLATE "C",command_id COLLATE "C"
      FROM unnest($5::text[],$6::text[]) AS matched(principal,command_id)
), candidates AS NOT MATERIALIZED (
    -- One primary-key probe per changed receipt. OFFSET 0 keeps the probe per
    -- receipt whatever the estimate of `changed`, which a new store or a
    -- column without statistics leaves to defaults.
    SELECT c.* FROM changed
    CROSS JOIN LATERAL (
        SELECT * FROM checklist.commands
         WHERE (principal,command_id)=(changed.principal,changed.command_id)
           AND state IN ('succeeded','failed')
        OFFSET 0
    ) c
)
