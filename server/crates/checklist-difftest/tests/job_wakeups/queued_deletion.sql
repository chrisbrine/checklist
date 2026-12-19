-- One queued media round deletion $1 of project $2 with its accepted command $3 by principal $4.
WITH command AS (
    INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,state,receipt_kind)
    SELECT $4, $3, $2, 'media_round_delete', sha256($3::bytea), i.incarnation, 'accepted', 'command'
    FROM checklist.installation i
    RETURNING principal,command_id,digest,incarnation
)
INSERT INTO checklist.operations(id,principal,command_id,project_id,method,revision,incarnation,
    intent_digest,state,removal_scope,created_at)
SELECT $1, principal, command_id, $2, 'media_round_delete', 1, incarnation, digest,
    'queued', 'project', clock_timestamp()
FROM command
