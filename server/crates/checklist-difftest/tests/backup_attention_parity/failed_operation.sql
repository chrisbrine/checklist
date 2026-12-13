WITH commands AS (
    INSERT INTO checklist.commands(principal,command_id,method,digest,incarnation,state,receipt_kind)
    SELECT $4, v.id, 'backup_create', sha256(v.id::bytea), i.incarnation, 'failed', v.kind
    FROM (VALUES ($2::text, 'command'), ($3::text, 'operation_error')) v(id,kind)
    CROSS JOIN checklist.installation i
    RETURNING principal,command_id,digest,incarnation
)
INSERT INTO checklist.operations(id,principal,command_id,method,revision,incarnation,intent_digest,
    state,error_command_id,removal_scope,created_at,terminal_at)
SELECT $1, principal, command_id, 'backup_create', 1, incarnation, digest,
    'failed', $3, 'store', clock_timestamp(), clock_timestamp()
FROM commands WHERE command_id=$2
