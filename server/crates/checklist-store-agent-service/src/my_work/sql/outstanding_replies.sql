SELECT m.created_at, m.id::text,
  jsonb_build_object(
    'kind', 'outstanding_reply',
    'project_id', m.project_id::text,
    'message_id', m.id::text,
    'task_id', m.task_id::text,
    'key', t.key,
    'title', t.title,
    'triage_id', COALESCE(m.triage_id, m.details->>'triage_id'),
    'purpose', m.details->>'purpose',
    'action_requested', m.details->>'action_requested',
    'expected_response_state', m.details->'expected_response'->'state',
    'responsible_role', m.details->'expected_response'->'responsible_role',
    'required_count', m.details->'expected_response'->'required_count',
    'answered_count', m.details->'expected_response'->'answered_count',
    'pending_recipients', COALESCE((
        SELECT jsonb_agg(e) FROM jsonb_array_elements(COALESCE(m.details->'expected_response'->'recipients', '[]'::jsonb)) e
        WHERE e->>'state' = 'pending'
    ), '[]'::jsonb),
    'created_at', to_char(m.created_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
    'excerpt', left(m.body, 200),
    'reason', 'Waiting on an expected response (acknowledgment alone does not satisfy it).',
    'next_action', jsonb_build_object(
        'tool', 'message_delivery_list', 'kind', 'read',
        'arguments', CASE
            WHEN m.task_id IS NOT NULL THEN jsonb_build_object('project_id', m.project_id::text, 'message_id', m.id::text, 'task_id', m.task_id::text)
            WHEN COALESCE(m.triage_id, m.details->>'triage_id') IS NOT NULL THEN jsonb_build_object('project_id', m.project_id::text, 'message_id', m.id::text, 'triage_id', COALESCE(m.triage_id, m.details->>'triage_id'))
            ELSE jsonb_build_object('project_id', m.project_id::text, 'message_id', m.id::text)
        END
    )
  ) AS item
FROM checklist.messages m
LEFT JOIN checklist.tickets t ON t.project_id = m.project_id AND t.id = m.task_id
WHERE m.author_session_id = $1 AND m.project_id = ANY($2::text[])
  AND (m.details->'expected_response'->>'state') IN ('pending', 'partially_answered')
  AND COALESCE(m.details->'canonical_record_invalid', 'false'::jsonb) IS DISTINCT FROM 'true'::jsonb
  AND (t.id IS NULL OR (NOT t.purged AND NOT t.trashed))
  AND ($4::timestamptz IS NULL OR (m.created_at, m.id) < ($4, $5))
ORDER BY m.created_at DESC, m.id DESC
LIMIT $3
