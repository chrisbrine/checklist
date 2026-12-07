SELECT item.id::text AS item_id,item.revision::bigint AS item_revision,
       target.id::text AS target_id,target.revision::bigint AS target_revision,
       CASE WHEN target.details->>'type_revision_id'=$3
            THEN (target.details->>'publication_ready')::boolean END AS ready
FROM checklist.media_records item
JOIN checklist.media_records target ON (target.project_id,target.item_id,target.id)=
     (item.project_id,item.id,item.details->>'draft_target_id')
     AND target.family='media_item_target'
WHERE item.project_id=$1 AND item.round_id=$2 AND item.family='media_item'
  AND COALESCE(item.state,'') NOT IN ('deleting','deleted','tombstone')
  AND item.id COLLATE "C" > $4
ORDER BY item.id COLLATE "C" LIMIT 128
