-- One failed operation $1 of method $2 with its command $3 and error receipt $5 by
-- principal $4; the test queues its job again for lane routing.
WITH commands AS (
    INSERT INTO checklist.commands(principal,command_id,method,digest,incarnation,state,receipt_kind)
    SELECT $4, v.id, $2, sha256(v.id::bytea), i.incarnation, 'failed', v.kind
    FROM (VALUES ($3::text, 'command'), ($5::text, 'operation_error')) v(id,kind)
    CROSS JOIN checklist.installation i
    RETURNING principal,command_id,digest,incarnation
)
INSERT INTO checklist.operations(id,principal,command_id,method,revision,incarnation,intent_digest,
    state,error_command_id,removal_scope,created_at,terminal_at)
SELECT $1, principal, command_id, $2, 1, incarnation, digest,
    'failed', $5, 'store', clock_timestamp(), clock_timestamp()
FROM commands WHERE command_id=$3
