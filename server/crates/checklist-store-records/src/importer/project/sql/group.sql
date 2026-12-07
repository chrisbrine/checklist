WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, epic AS (
    INSERT INTO checklist.epics (project_id,id,key,revision,storage_order,name,archived,created_at,updated_at,details)
    SELECT project,id,d->>'key',revision,ord,d->>'name',coalesce(d->'archived','false'::jsonb)::boolean,
        (d->>'created_at')::timestamptz,(d->>'updated_at')::timestamptz,d
    FROM input WHERE d->>'kind'='epic' RETURNING id
), triage AS (
    INSERT INTO checklist.triages (project_id,id,key,revision,storage_order,name,archived,created_at,updated_at,details)
    SELECT project,id,d->>'key',revision,ord,d->>'name',coalesce(d->'archived','false'::jsonb)::boolean,
        (d->>'created_at')::timestamptz,(d->>'updated_at')::timestamptz,d - 'orchestrator'
    FROM input WHERE d->>'kind'='triage'
    RETURNING id
)
SELECT id FROM epic UNION ALL SELECT id FROM triage
