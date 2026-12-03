WITH input AS (
    SELECT $1::text id,$2::text project,$3::bigint revision,$4::bigint ord,$5::jsonb d,$6::text family
)
, saved AS (
    INSERT INTO checklist.batches (project_id,id,revision,triage_id,phase,policy_revision,
        triage_revision,digest,created_at,details)
    SELECT project,id,revision,d->>'triage_id',d->>'phase',(d->>'policy_revision')::bigint,
        (d->>'triage_revision')::bigint,decode(d->>'digest','hex'),(d->>'created_at')::timestamptz,d
    FROM input RETURNING project_id,id
), children AS (
    INSERT INTO checklist.batch_members (project_id,batch_id,ordinal,task_id,expected_revision,snapshot)
    SELECT b.project_id,b.id,entry.ordinality-1,entry.value->>'task_id',
        (entry.value->>'task_revision')::bigint,entry.value
    FROM saved b CROSS JOIN input i
    CROSS JOIN LATERAL jsonb_array_elements(i.d->'members') WITH ORDINALITY entry
) SELECT id FROM saved
