WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
INSERT INTO checklist.import_records (project_id,id,revision,import_receipt_id,source_namespace,source_family,source_id,source_digest,details)
SELECT project,id,revision,d->>'import_receipt_id',d->>'source_namespace',d->>'source_family',
    d->>'source_id',decode(d->>'source_digest','hex'),d FROM input
