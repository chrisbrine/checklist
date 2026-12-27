)
)
SELECT jsonb_build_object(
  'id', id, 'project_id', $1::text, 'task_id', NULL, 'triage_id', $2::text,
  'kind', kind, 'event', event, 'actor', actor, 'origin', origin,
  'occurred_at', occurred_at, 'text_preview', left(body, 2048),
  'truncated', length(body) > 2048, 'delivery_state', delivery_state
)
FROM combined
ORDER BY occurred_at DESC, kind, id
LIMIT $4 OFFSET $5
