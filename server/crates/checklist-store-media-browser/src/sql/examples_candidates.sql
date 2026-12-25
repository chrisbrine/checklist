-- Statement 2 of MediaExamples: accepted heads in other rounds of the same type, window of 64.
SELECT t.id::text AS target_id, d.id::text AS decision_id
FROM checklist.media_records r
JOIN checklist.media_records i
  ON (i.project_id, i.round_id, i.family) = (r.project_id, r.id, 'media_item')
JOIN checklist.media_records d
  ON (d.project_id, d.id, d.family) =
     (i.project_id, i.details->>'last_decision_id', 'media_owner_decision')
JOIN checklist.media_records t
  ON (t.project_id, t.id, t.family) =
     (d.project_id, d.details->>'target_id', 'media_item_target')
WHERE r.project_id = $1 AND r.family = 'media_round' AND r.id <> $2 AND r.type_id = $3
  AND r.state IN ('open', 'closed', 'archived')
  AND d.details->>'disposition' = 'accepted'
  AND NOT EXISTS (
      SELECT FROM jsonb_each($4) f
      WHERE t.details->'metadata'->f.key IS DISTINCT FROM f.value
  )
ORDER BY t.id COLLATE "C"
LIMIT 65
