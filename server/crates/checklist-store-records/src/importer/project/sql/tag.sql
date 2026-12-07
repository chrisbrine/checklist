WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.tags (project_id,id,revision,storage_order,name,color,sort_order,retired)
SELECT project,id,revision,ord,d->>'name',d->>'color',
    CASE WHEN d ? 'sort_order' THEN (d->>'sort_order')::bigint ELSE 0 END,
    coalesce(d->'retired','false'::jsonb)::boolean
FROM input
