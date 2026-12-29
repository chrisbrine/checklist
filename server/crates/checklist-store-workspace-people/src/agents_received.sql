WITH page AS MATERIALIZED (
    SELECT r.project_id, r.recipient, r.sort_id, r.message_id, r.sort_task, r.sort_time, r.receipt
    FROM checklist.agents_received_rows r
    WHERE r.project_id = $1 AND r.recipient = $2 AND r.visible
      AND (r.sort_task, r.sort_time, r.sort_id) > ($4, $5, $6)
    ORDER BY r.sort_task, r.sort_time, r.sort_id
    LIMIT $3
)
SELECT r.sort_task, r.sort_time, r.sort_id,
    jsonb_strip_nulls(jsonb_build_object(
        'id', r.sort_id,
        'project_id', r.project_id,
        'session_id', r.recipient,
        'message_id', r.message_id,
        'sender', CASE m.author_kind
            WHEN 'owner' THEN 'You'
            WHEN 'system' THEN 'Checklist'
            ELSE COALESCE(
                NULLIF(left(sender.details->>'label', 128), ''),
                NULLIF(left(m.details->>'author_display', 128), ''),
                'Agent'
            ) END,
        'origin', CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE left(m.origin, 64) END,
        'kind', left(m.kind, 64),
        'created_at', m.created_at,
        'delivery_state', r.receipt->>'state',
        'purpose', NULLIF(left(m.details->>'purpose', 64), ''),
        'action_requested', NULLIF(left(m.details->>'action_requested', 256), ''),
        'expected_response_state', NULLIF(left(m.details->'expected_response'->>'state', 64), ''),
        'text_preview', left(m.body, 2048),
        'truncated', char_length(m.body) > 2048,
        'task_key', CASE WHEN $7::boolean THEN t.key END,
        'task_title', CASE WHEN $7::boolean THEN NULLIF(left(t.title, 256), '') END,
        'status_category', CASE WHEN $7::boolean THEN st.category END
    )) || jsonb_build_object(
        'task_id', m.task_id,
        'acknowledged_at', r.receipt->>'acknowledged_at'
    )
FROM page r
JOIN checklist.messages m ON (m.project_id, m.id) = (r.project_id, r.message_id)
LEFT JOIN checklist.tickets t
  ON $7::boolean AND m.task_id IS NOT NULL
 AND (t.project_id, t.id) = (m.project_id, m.task_id)
 AND NOT t.purged AND NOT t.trashed
LEFT JOIN checklist.statuses st
  ON (st.project_id, st.id) = (t.project_id, t.status_id)
LEFT JOIN checklist.sessions sender ON sender.id = m.author_session_id
ORDER BY r.sort_task, r.sort_time, r.sort_id
