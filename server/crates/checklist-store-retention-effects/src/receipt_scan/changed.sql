-- The answers that name one of the keys $2 among the commands that can differ from an earlier
-- read. $3 is the oldest transaction that the read's snapshot could not see. An answer changes only
-- with its command row, and its scope only with an operation that names the command. Payloads do
-- not change while a command names them. Under the corpus fence no writer of these tables is open
-- (`retention_proof_lock`), so the statement sees every change. The upper bound leaves out rows
-- that a restore copied from another cluster, and the writes of the calling transaction itself:
-- a deletion only retires answers in it.
WITH changed AS MATERIALIZED (
    SELECT principal,command_id FROM checklist.commands
     WHERE write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal,command_id FROM checklist.operations
     WHERE write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal,error_command_id FROM checklist.operations
     WHERE error_command_id IS NOT NULL
       AND write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
)
SELECT c.principal::text,c.command_id::text
FROM changed
CROSS JOIN LATERAL (
    -- One primary key probe for each changed command, whatever the estimate of `changed`.
    SELECT * FROM checklist.commands
     WHERE (principal,command_id)=(changed.principal,changed.command_id)
       AND state IN ('succeeded','failed') AND media_redaction_job_id IS NULL
    OFFSET 0
) c
WHERE (c.project_id=$1 OR c.project_id IS NULL
    OR EXISTS (SELECT FROM checklist.operations o WHERE o.removal_scope='store'
        AND (o.principal,o.command_id)=(c.principal,c.command_id) OFFSET 0)
    OR EXISTS (SELECT FROM checklist.operations o WHERE o.removal_scope='store'
        AND (o.principal,o.error_command_id)=(c.principal,c.command_id) OFFSET 0))
  AND (checklist.retention_references(c.result,$2::text[])
    OR checklist.retention_references(checklist.retention_receipt_payload(c.payload_id),$2::text[]))
