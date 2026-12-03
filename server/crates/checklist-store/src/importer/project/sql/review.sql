WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.reviews (project_id,id,revision,task_id,review_request_id,manifest_id,actor,
    gate,verdict,created_at,supersedes_verdict_id,details)
SELECT project,id,revision,d->>'task_id',d->>'review_request_id',d->>'manifest_id',
    coalesce(d->>'actor',d->>'reviewer'),d->>'gate',d->>'verdict',(d->>'created_at')::timestamptz,
    d->>'supersedes_verdict_id',d FROM input
