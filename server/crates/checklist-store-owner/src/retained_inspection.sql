SELECT
    (s.value - ARRAY['object_id','object_version','attachment_revision','attachment_id','artifact_id','size'])
       || CASE WHEN original.id IS NULL THEN jsonb_build_object(
            'recorded_attachment_id',coalesce(s.value->>'attachment_id',s.value->>'artifact_id'),
            'availability','not_retained','availability_label','file not retained')
       ELSE jsonb_build_object(
            'attachment_id',a.id,'object_version',original.object_version,
            'attachment_revision',s.value->'attachment_revision','size',original.size,
            'availability','available','mode','managed')
       END
FROM jsonb_array_elements($3::jsonb) WITH ORDINALITY s(value,ordinal)
LEFT JOIN checklist.attachments a
    ON (a.project_id,a.task_id,a.id)=($1::text,$2::text,coalesce(s.value->>'attachment_id',s.value->>'artifact_id'))
    AND a.mode='managed' AND NOT a.unlinked
    AND (NOT s.value ? 'project_id' OR s.value->>'project_id'=a.project_id)
    AND (NOT s.value ? 'task_id' OR s.value->>'task_id'=a.task_id)
LEFT JOIN LATERAL (
    SELECT o.id,o.object_version,o.size
    FROM checklist.object_references r
    JOIN checklist.objects o
        ON (o.project_id,o.ticket_id,o.id)=(r.project_id,r.ticket_id,r.object_id)
    WHERE (r.project_id,r.ticket_id,r.ref_id)=(a.project_id,a.task_id,a.id)
        AND r.ref_kind='attachment' AND r.representation='original'
        AND (NOT r.active OR a.availability='available')
        AND o.state='available' AND o.bucket_role='managed' AND o.provider_version IS NULL
        AND o.object_version::bigint>0 AND to_jsonb(o.object_version)=s.value->'object_version'
        AND jsonb_typeof(s.value->'attachment_revision')='number'
        AND s.value->>'attachment_revision' ~ '^[1-9][0-9]{0,18}$'
        AND s.value->'attachment_revision' BETWEEN '1'::jsonb AND to_jsonb(a.revision)
        AND to_jsonb(o.size)=s.value->'size' AND encode(o.sha256,'hex')=s.value->>'sha256'
        AND (NOT s.value ? 'object_id' OR o.id = CASE WHEN pg_input_is_valid(s.value->>'object_id','uuid')
            AND (s.value->>'object_id') ~ '^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$'
            THEN (s.value->>'object_id')::uuid END)
        AND NOT EXISTS (SELECT FROM checklist.object_removal_intents d
            WHERE d.object_id=o.id AND d.state='admitted')
        AND NOT EXISTS (SELECT 1 FROM checklist.object_references competing
            JOIN checklist.objects version ON version.id=competing.object_id
            WHERE (competing.project_id,competing.ticket_id,competing.ref_id,
                   competing.ref_kind,competing.representation)
                =(r.project_id,r.ticket_id,r.ref_id,r.ref_kind,r.representation)
              AND competing.object_id<>o.id AND version.object_version=o.object_version)
) original ON true
ORDER BY s.ordinal
