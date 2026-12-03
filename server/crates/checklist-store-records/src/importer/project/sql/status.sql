WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.statuses (project_id,id,revision,storage_order,name,category,color,sort_order,retired,updated_at)
SELECT project,id,revision,ord,d->>'name',d->>'category',d->>'color',
    (d->>'sort_order')::bigint,coalesce((d->>'retired')::boolean,false),(d->>'updated_at')::timestamptz
FROM input
