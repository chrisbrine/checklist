WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.project_revisions (project_id,id,family,revision,version,created_at,details)
SELECT project,id,family,revision,
    (d->>CASE WHEN family='project_context_revision' THEN 'project_revision' ELSE family END)::bigint,
    (d->>'created_at')::timestamptz,d #- '{policy,assistant_relay_grants}'
FROM input
