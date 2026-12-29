SELECT 'item'::text,
    jsonb_build_object(
        'id', m.id, 'project_id', m.project_id, 'revision', m.revision, 'type_id', m.type_id,
        'round_id', m.round_id, 'item_id', m.item_id, 'task_id', m.task_id, 'state', m.state
    ),
    m.details::jsonb,
    m.payload_id,
    CASE WHEN tk.id IS NOT NULL THEN jsonb_build_object(
        'id', tk.id, 'key', tk.key, 'title', tk.title, 'status_name', COALESCE(st.name, '')
    ) END
FROM checklist.media_records m
LEFT JOIN checklist.tickets tk
  ON tk.project_id = m.project_id AND tk.id = m.task_id AND NOT tk.purged
LEFT JOIN checklist.statuses st ON st.project_id = tk.project_id AND st.id = tk.status_id
WHERE m.project_id = $1 AND m.id = ANY($2::text[]) AND m.family = 'media_item'
  AND m.state IS DISTINCT FROM 'deleted' AND m.state IS DISTINCT FROM 'deleting'
  AND m.state IS DISTINCT FROM 'tombstone'
UNION ALL
SELECT 'target'::text,
    jsonb_build_object(
        'id', m.id, 'project_id', m.project_id, 'revision', m.revision, 'type_id', m.type_id,
        'round_id', m.round_id, 'item_id', m.item_id, 'task_id', m.task_id, 'state', m.state
    ),
    m.details::jsonb,
    m.payload_id,
    NULL::jsonb
FROM checklist.media_records m
WHERE m.project_id = $1 AND m.id = ANY($3::text[]) AND m.family = 'media_item_target'
  AND m.state IS DISTINCT FROM 'deleted' AND m.state IS DISTINCT FROM 'deleting'
  AND m.state IS DISTINCT FROM 'tombstone'
UNION ALL
SELECT 'suggestion'::text,
    jsonb_build_object(
        'id', s.id, 'project_id', s.project_id, 'revision', s.revision, 'type_id', s.type_id,
        'round_id', s.round_id, 'item_id', s.item_id, 'task_id', s.task_id, 'state', s.state
    ),
    s.details::jsonb,
    s.payload_id,
    NULL::jsonb
FROM (SELECT DISTINCT item_id FROM unnest($2::text[]) AS item_id WHERE $4::bool) AS ids
CROSS JOIN LATERAL (
    SELECT id, project_id, revision, type_id, round_id, item_id, task_id, state, details, payload_id
    FROM checklist.media_records
    WHERE project_id = $1 AND family = 'media_suggestion'
      AND round_id = $5 AND item_id = ids.item_id
    ORDER BY storage_order DESC
    LIMIT 100
) AS s
