SELECT jsonb_build_object(
    'id', id, 'project_id', project_id, 'revision', revision, 'type_id', type_id,
    'round_id', round_id, 'item_id', item_id, 'task_id', task_id, 'state', state
) AS "identity!", details::jsonb AS "details!", payload_id
FROM checklist.media_records
WHERE project_id = $1 AND family = $2 AND id = $3
  AND state IS DISTINCT FROM 'deleted' AND state IS DISTINCT FROM 'deleting'
  AND state IS DISTINCT FROM 'tombstone'
