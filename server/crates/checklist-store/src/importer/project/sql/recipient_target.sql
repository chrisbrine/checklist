WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.recipient_targets (project_id,id,revision,profile_id,session_id,generation,
    source_principal,source_scope,issued_at,expires_at,details)
SELECT project,id,revision,d->>'profile_id',d->>'session_id',1,d->>'principal',d->'scope',
    (d->>'issued_at')::timestamptz,(d->>'expires_at')::timestamptz,
    d || '{"quarantined":true}'::jsonb FROM input
