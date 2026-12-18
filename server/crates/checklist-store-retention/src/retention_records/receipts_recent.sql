-- Bounded check under the corpus fence after a receipt prescan hit PURGE_LIMIT.
-- Scans commands_write_xid_idx and operations_write_xid_idx from horizon ($1)
-- without an index-level filter (matching receipts_since.sql), then excludes
-- rows already committed before the prescan snapshot ($3).
WITH recent AS MATERIALIZED (
    SELECT principal,command_id,write_xid FROM checklist.commands
     WHERE write_xid>=$1::xid8 AND write_xid<pg_snapshot_xmax(pg_current_snapshot())
    UNION ALL
    SELECT principal,command_id,write_xid FROM checklist.operations
     WHERE write_xid>=$1::xid8 AND write_xid<pg_snapshot_xmax(pg_current_snapshot())
    UNION ALL
    SELECT principal,error_command_id,write_xid FROM checklist.operations
     WHERE error_command_id IS NOT NULL
       AND write_xid>=$1::xid8 AND write_xid<pg_snapshot_xmax(pg_current_snapshot())
)
SELECT DISTINCT principal::text,command_id::text FROM recent
 WHERE NOT pg_visible_in_snapshot(write_xid,$3::pg_snapshot)
LIMIT $2
