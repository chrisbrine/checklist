WITH snapshots AS (
    SELECT m.id, m.id AS manifest_id, m.created_at, jsonb_build_object(
        'source','submission','source_id',m.id,'manifest_id',m.id,'created_at',m.created_at,
        'author',m.details->'author_principal','author_session_id',m.details->'author_session_id',
        'measures',m.details->'evidence'->'measures') AS data
    FROM checklist.manifests m
    WHERE m.project_id=$1 AND m.task_id=$2
      AND jsonb_typeof(m.details->'evidence'->'measures')='array'
      AND m.details->'evidence'->'measures'<>'[]'::jsonb
    UNION ALL
    SELECT a.id, a.details->>'target_manifest_id', a.created_at, jsonb_build_object(
        'source','review_report','source_id',a.id,'manifest_id',a.details->'target_manifest_id',
        'created_at',a.created_at,'name',a.name,'author',a.details->'author',
        'author_session_id',a.details->'author_session_id','sha256',encode(a.sha256,'hex'),
        'review_attempt_id',a.details->'review_attempt_id','measures',a.details->'measures')
    FROM checklist.attachments a
    WHERE a.project_id=$1 AND a.task_id=$2 AND a.details->>'evidence_class'='reviewer_report'
      AND jsonb_typeof(a.details->'measures')='array' AND a.details->'measures'<>'[]'::jsonb
)
SELECT s.data, COALESCE(s.manifest_id=t.current_manifest_id,false) AS is_current
FROM snapshots s JOIN checklist.tickets t ON t.project_id=$1 AND t.id=$2
ORDER BY is_current DESC, s.created_at DESC, s.id DESC, s.data->>'source'
LIMIT $3
