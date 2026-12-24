SELECT jsonb_build_object(
    'id', j.id,
    'project_id', j.project_id,
    'task_id', j.task_id,
    'media_round_id', j.media_round_id,
    'kind', j.kind,
    'cause', j.cause,
    'revision', j.revision,
    'state', CASE
        WHEN j.state IN ('queued', 'running') AND w.state IN ('failed', 'suspended') THEN w.state
        ELSE j.state
    END,
    'worker_state', w.state,
    'last_error_code', COALESCE(w.last_error_code, j.last_error_code),
    'attempt_count', COALESCE(w.attempt_count, 0),
    'created_at', j.created_at,
    'updated_at', j.updated_at,
    'not_before', j.details->'not_before',
    'cleanup_preview_id', j.details->'cleanup_preview_id',
    'can_cancel_remaining', (
        j.kind = 'archive_cleanup'
        AND j.state IN ('queued', 'running', 'suspended', 'failed')
    ),
    'can_retry', (
        j.state IN ('suspended', 'failed')
        OR (j.state IN ('queued', 'running') AND w.state IN ('failed', 'suspended'))
    ),
    'next_step', CASE
        WHEN j.state IN ('suspended', 'failed')
          OR (j.state IN ('queued', 'running') AND w.state IN ('failed', 'suspended'))
        THEN jsonb_build_object(
            'tool', 'cleanup_job_retry',
            'kind', 'command',
            'arguments', jsonb_build_object(
                'project_id', j.project_id,
                'cleanup_job_id', j.id,
                'expected_revision', j.revision
            ),
            'description', 'Resolve the failure cause (last_error_code) and retry this cleanup job.'
        )
        ELSE NULL
    END,
    'selected_logical_original_bytes', j.selected_bytes,
    'removed_logical_original_bytes', j.cleared_bytes,
    'physical_reclamation', 'unmeasured',
    'backup_retained_physical_bytes', NULL,
    'backup_retention_observation', 'unavailable',
    'items', COALESCE(i.items, '[]'::jsonb)
)::text
FROM checklist.storage_jobs j
LEFT JOIN checklist.worker_jobs w
  ON w.kind = 'retention_bytes' AND w.dedupe_key = j.id AND w.project_id = j.project_id
CROSS JOIN LATERAL (
    SELECT jsonb_agg(
        descriptor || jsonb_build_object('state', state, 'reason', reason)
        ORDER BY section, ordinal
    ) AS items
    FROM checklist.storage_job_items
    WHERE job_id = j.id AND section IN ('originals', 'files')
) i
WHERE j.project_id = $1 AND j.id = $2
  AND (j.kind IN ('archive_cleanup', 'ticket_object_delete') OR j.cause = 'media_round_delete')
  AND j.state IN ('queued', 'running', 'suspended', 'failed', 'completed', 'canceled')
