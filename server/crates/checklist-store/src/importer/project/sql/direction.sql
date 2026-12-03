WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.direction_dispositions (project_id,id,revision,task_id,direction_id,attempt_id,
    disposition,actor,created_at,details)
SELECT project,id,revision,d->>'task_id',d->>'message_id',d->>'attempt_id',d->>'disposition',
    d->>'actor',(d->>'created_at')::timestamptz,d FROM input
