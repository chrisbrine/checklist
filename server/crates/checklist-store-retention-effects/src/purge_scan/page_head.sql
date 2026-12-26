-- One bounded primary-key page of commands after ($3,$4) with up to $5 rows.
-- Starting at ('','') covers every valid entity_id (octet_length >= 1, COLLATE "C")
-- using commands_pkey Index Cond without OR-NULL predicates.
WITH page AS MATERIALIZED (
    SELECT c.principal, c.command_id, c.project_id, c.method, c.digest, c.legacy_digest,
           c.state, c.protected_refcount, c.result, c.payload_id, c.receipt_kind,
           row_number() OVER (ORDER BY c.principal, c.command_id) AS place
    FROM checklist.commands c
    WHERE (c.principal, c.command_id) > ($3::text COLLATE "C", $4::text COLLATE "C")
    ORDER BY c.principal, c.command_id
    LIMIT $5::bigint
), terminal AS MATERIALIZED (
    SELECT p.principal, p.command_id, p.project_id, p.method, p.digest, p.legacy_digest,
           p.protected_refcount, p.result, p.payload_id, p.receipt_kind,
           payload.bytes AS payload_bytes
    FROM page p
    LEFT JOIN checklist.payloads payload ON payload.id = p.payload_id
    WHERE p.state IN ('succeeded', 'failed')
)
