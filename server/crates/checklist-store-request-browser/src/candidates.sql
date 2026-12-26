WITH request AS MATERIALIZED (
  SELECT task_id,target_manifest_id,CASE WHEN $3 IN ('all','earlier_request')
    THEN details->'form_history' END AS history
  FROM checklist.human_requests WHERE project_id=$1 AND id=$2
), selected AS (
  SELECT m.project_id,m.task_id,m.created_at,m.id FROM request r JOIN checklist.manifests m
    ON (m.project_id,m.task_id,m.id)=($1,r.task_id,r.target_manifest_id)
), records AS (
  SELECT CASE WHEN m.id=t.id THEN 'submitted' ELSE 'earlier_review' END AS kind,
    m.created_at,m.id,ref.ordinal,ref.value,m.details->'inspection_snapshots' AS snapshots
  FROM selected t JOIN checklist.manifests m
    ON (m.project_id,m.task_id)=(t.project_id,t.task_id)
      AND (($3 IN ('all','submitted') AND m.id=t.id)
        OR ($3 IN ('all','earlier_review') AND (m.created_at,m.id)<(t.created_at,t.id)))
  CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(m.details#>'{evidence,artifact_refs}')='array'
     THEN m.details#>'{evidence,artifact_refs}' ELSE '[]' END) WITH ORDINALITY ref(value,ordinal)
  WHERE coalesce(ref.value->>'attachment_id',ref.value->>'artifact_id') IS NOT NULL
    AND (ref.value->>'attachment_id' IS NULL OR ref.value->>'artifact_id' IS NULL
         OR ref.value->>'attachment_id'=ref.value->>'artifact_id')
  UNION ALL
  SELECT 'earlier_request',NULL,NULL,-h.ordinal,h.value,NULL
  FROM request CROSS JOIN LATERAL jsonb_array_elements(CASE WHEN jsonb_typeof(history)='array'
    THEN history ELSE '[]' END) WITH ORDINALITY h(value,ordinal)
  WHERE h.value->>'target_attachment_id' IS NOT NULL
)
