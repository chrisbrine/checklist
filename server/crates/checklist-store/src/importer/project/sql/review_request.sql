WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.review_requests (project_id,id,revision,task_id,manifest_id,gate,state,prior_request_id,created_at,closed_at,details)
SELECT project,id,revision,d->>'task_id',d->>'manifest_id',d->>'gate',d->>'state',
    d->>'prior_request_id',(d->>'created_at')::timestamptz,(d->>'closed_at')::timestamptz,d FROM input
