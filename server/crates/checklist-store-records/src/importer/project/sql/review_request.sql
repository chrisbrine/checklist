WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.review_requests (project_id,id,revision,task_id,manifest_id,gate,state,prior_request_id,created_at,closed_at,details)
SELECT i.project,i.id,i.revision,d->>'task_id',d->>'manifest_id',d->>'gate',d->>'state',
    d->>'prior_request_id',CASE WHEN d ? 'created_at' THEN (d->>'created_at')::timestamptz ELSE m.created_at END,
    (d->>'closed_at')::timestamptz,d
FROM input i LEFT JOIN checklist.manifests m ON (m.project_id,m.task_id,m.id)=(i.project,d->>'task_id',d->>'manifest_id')
