WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.handoffs (project_id,id,revision,task_id,from_attempt_id,target_session_id,
    target_generation,target_domain,accepted_attempt_id,state,created_at,details)
SELECT project,id,revision,d->>'task_id',coalesce(d->>'from_attempt_id',d->>'attempt_id'),d->>'target_session_id',
    (SELECT mapped FROM pg_temp.move_generations WHERE session=d->>'target_session_id'
         AND source=d->>'target_generation'),d->>'target_domain',d->>'accepted_attempt_id',
    CASE WHEN d->>'state'='offered' THEN 'fenced' ELSE d->>'state' END,(d->>'created_at')::timestamptz,d
FROM input
