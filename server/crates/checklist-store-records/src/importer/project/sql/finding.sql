WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.findings (project_id,id,revision,task_id,gate,severity,state,first_review_id,
    latest_resolution_id,created_at,details)
SELECT project,id,revision,d->>'task_id',d->>'gate',d->>'severity',d->>'state',d->>'first_review_id',
    d->>'latest_resolution_id',(d->>'created_at')::timestamptz,d FROM input
