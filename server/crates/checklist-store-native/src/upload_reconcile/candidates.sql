-- CL-784: upload commits whose request drive was interrupted and that no replay has
-- readmitted since. An interrupted operation stays failed and recoverable, so the partial
-- operations_unsettled_idx holds every candidate. An upload commit names its upload; a
-- review report names its ticket and exact bytes, and its upload carries its command.
WITH interrupted AS (
    SELECT op.principal, op.command_id, op.project_id, op.method, op.intent, op.terminal_at, op.id
    FROM checklist.operations op
    WHERE op.recoverable AND op.state = 'failed'
      AND op.method IN ('upload_commit', 'attachment_add', 'review_evidence_add')
      AND op.terminal_at <= clock_timestamp() - make_interval(secs => $1)
), named AS (
    SELECT u.id, i.project_id, i.terminal_at, i.id AS operation
    FROM interrupted i
    JOIN checklist.uploads u ON u.id = CASE
        WHEN pg_input_is_valid(i.intent->>'upload_id', 'uuid') THEN (i.intent->>'upload_id')::uuid END
    WHERE i.method <> 'review_evidence_add'
      AND u.principal = i.principal AND u.commit_command_id = CASE WHEN pg_input_is_valid(i.command_id, 'uuid') THEN i.command_id::uuid END
      AND u.state IN ('copying', 'copy_dispatched')
), reports AS (
    SELECT u.id, i.project_id, i.terminal_at, i.id AS operation
    FROM interrupted i
    JOIN checklist.objects o ON o.project_id = i.project_id AND o.ticket_id = i.intent->>'task_id'
        AND o.kind = 'attachment' AND o.state = 'verifying'
        AND o.size = CASE WHEN pg_input_is_valid(i.intent->>'size', 'bigint')
            THEN (i.intent->>'size')::bigint END
        AND o.sha256 = CASE WHEN i.intent->>'sha256' ~ '^[0-9a-f]{64}$'
            THEN decode(i.intent->>'sha256', 'hex') END
    JOIN checklist.uploads u ON u.object_id = o.id
    WHERE i.method = 'review_evidence_add'
      AND u.principal = i.principal AND u.commit_command_id = CASE WHEN pg_input_is_valid(i.command_id, 'uuid') THEN i.command_id::uuid END
      AND u.state IN ('copying', 'copy_dispatched')
      -- The service never publishes a review report, so one waits for its replay or expiry.
      AND u.expires_at <= clock_timestamp()
)
SELECT id, project_id::text FROM (SELECT * FROM named UNION ALL SELECT * FROM reports) c
ORDER BY terminal_at, operation
LIMIT $2
