-- Receipts whose command row or linked operation changed since horizon $3.
-- Indexed by commands_write_xid_idx and operations_write_xid_idx.
WITH changed AS MATERIALIZED (
    SELECT principal, command_id FROM checklist.commands
     WHERE write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal, command_id FROM checklist.operations
     WHERE write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
    UNION
    SELECT principal, error_command_id FROM checklist.operations
     WHERE error_command_id IS NOT NULL
       AND write_xid >= $3::xid8 AND write_xid < pg_snapshot_xmax(pg_current_snapshot())
), terminal AS MATERIALIZED (
    SELECT c.principal, c.command_id, c.project_id, c.method, c.digest, c.legacy_digest,
           c.protected_refcount, c.result, c.payload_id, c.receipt_kind,
           payload.bytes AS payload_bytes
    FROM changed ch
    CROSS JOIN LATERAL (
        SELECT * FROM checklist.commands
         WHERE (principal, command_id) = (ch.principal, ch.command_id)
           AND state IN ('succeeded', 'failed')
        OFFSET 0
    ) c
    LEFT JOIN checklist.payloads payload ON payload.id = c.payload_id
)
