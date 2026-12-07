WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.attachments (project_id,id,revision,task_id,artifact_id,name,mode,availability,
    sha256,size,keep_original,unlinked,created_at,details)
SELECT project,id,revision,d->>'task_id',d->>'artifact_id',d->>'name',d->>'mode',d->>'availability',
    decode(d->>'sha256','hex'),(d->>'size')::bigint,coalesce(d->'keep_original','false'::jsonb)::boolean,
    coalesce(d->'unlinked','false'::jsonb)::boolean,(d->>'created_at')::timestamptz,
    d - 'path' - 'preview_path'
FROM input
