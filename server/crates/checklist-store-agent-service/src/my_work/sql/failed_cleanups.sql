SELECT 'failed_cleanups'::text AS section,
       NULL::int4 AS k_prio,
       j.storage_order::bigint AS k_int,
       NULL::timestamptz AS k_ts,
       NULL::text AS k_str,
       j.id::text AS k_id,
       jsonb_build_object(
           'kind', 'failed_cleanup',
           'priority_rank', 6,
           'project_id', j.project_id::text,
           'cleanup_job_id', j.id::text,
           'task_id', j.task_id::text,
           'media_round_id', j.media_round_id::text,
           'key', t.key,
           'title', COALESCE(t.title, 'Media round ' || j.media_round_id::text, 'Cleanup job ' || j.id::text),
           'cleanup_kind', j.kind,
           'cause', j.cause,
           'revision', j.revision::bigint,
           'state', w.state,
           'last_error_code', COALESCE(w.last_error_code, j.last_error_code, 'UNKNOWN'),
           'attempt_count', w.attempt_count,
           'pending_count', COALESCE(
               (j.summary->>'pending_count')::bigint,
               GREATEST(COALESCE(j.item_count, 0) - COALESCE(j.processed_count, 0), 0)
           ),
           'pending_bytes', COALESCE(
               (j.summary->>'pending_bytes')::bigint,
               GREATEST(
                   COALESCE(j.selected_bytes, 0) - COALESCE(j.cleared_bytes, 0) - COALESCE(j.retained_bytes, 0),
                   0
               )
           ),
           'agent_rule_changes_allowed', (p.agent_rule_changes = 'allowed'),
           'responsible_role', CASE WHEN p.agent_rule_changes = 'allowed' THEN 'worker' ELSE 'owner' END,
           'reason', 'Cleanup job ' || j.id::text
               || COALESCE(' (' || j.cause || ')', '')
               || COALESCE(' for ' || t.key, '')
               || ' stopped in state ' || w.state
               || ' after ' || w.attempt_count::text || ' attempt(s): '
               || COALESCE(w.last_error_code, j.last_error_code, 'UNKNOWN') || '.',
           'next_action', CASE WHEN p.agent_rule_changes = 'allowed' THEN
               jsonb_build_object(
                   'tool', 'cleanup_job_get',
                   'kind', 'read',
                   'arguments', jsonb_build_object('project_id', j.project_id::text, 'cleanup_job_id', j.id::text)
               )
           ELSE
               jsonb_build_object('tool', 'service_info', 'kind', 'read', 'arguments', jsonb_build_object())
           END
       ) AS item
FROM checklist.worker_jobs w
JOIN checklist.storage_jobs j ON j.project_id = w.project_id AND j.id = w.dedupe_key
JOIN checklist.projects p ON p.id = j.project_id
LEFT JOIN checklist.tickets t ON t.project_id = j.project_id AND t.id = j.task_id
WHERE w.kind = 'retention_bytes'
  AND w.state <> 'complete'
  AND w.state IN ('failed', 'suspended')
  AND w.project_id = ANY($1::text[])
  AND (j.kind IN ('archive_cleanup', 'ticket_object_delete') OR j.cause = 'media_round_delete')
  AND j.state IN ('queued', 'running', 'suspended', 'failed')
  AND $2::text IS NOT NULL
  AND ($12::bigint IS NULL OR (j.storage_order, j.id) < ($12, $13))
ORDER BY j.storage_order DESC, j.id DESC
LIMIT $3
