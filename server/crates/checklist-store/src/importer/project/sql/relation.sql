WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.relations (project_id,id,revision,source_task_id,target_task_id,relation,required,state,created_at,details)
SELECT project,id,revision,coalesce(d->>'source_task_id',d->>'task_id'),d->>'target_task_id',
    coalesce(d->>'relation',d->>'kind'),(d->>'required')::boolean,d->>'state',(d->>'created_at')::timestamptz,d
FROM input
