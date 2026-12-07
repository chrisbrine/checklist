WITH expired AS (
    DELETE FROM checklist.query_snapshots
    WHERE id IN (
        SELECT id FROM checklist.query_snapshots
        WHERE expires_at<=statement_timestamp()
        ORDER BY expires_at LIMIT 32 FOR UPDATE SKIP LOCKED
    )
    RETURNING payload_id
)
DELETE FROM checklist.payloads WHERE id IN (SELECT payload_id FROM expired)
