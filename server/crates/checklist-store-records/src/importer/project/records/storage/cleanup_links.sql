-- Storage descriptors stay inert. Link only a unique captured version proved
-- by the original owner, representation, byte count and digest.
WITH matches AS (
    SELECT i.job_id,i.section,i.ordinal,(array_agg(DISTINCT o.id))[1] AS object_id
    FROM checklist.storage_job_items i
    JOIN checklist.storage_jobs j ON j.id=i.job_id
    JOIN checklist.object_references r ON r.project_id=j.project_id AND r.active
    JOIN checklist.objects o ON o.id=r.object_id AND o.sha256=i.sha256 AND o.size=i.size
    WHERE (coalesce(i.descriptor->>'task_id',j.task_id) IS NULL
           OR o.ticket_id=coalesce(i.descriptor->>'task_id',j.task_id))
      AND (
        (r.ref_kind='attachment' AND
            ((r.ref_id=i.descriptor->>'attachment_id' AND r.representation=
                coalesce(i.descriptor->>'representation','original'))
             OR (i.descriptor->'owner_ids' ? r.ref_id AND r.representation=i.descriptor->>'representation')))
        OR (r.ref_kind='storage_job' AND r.representation='final:original'
            AND i.descriptor->>'representation'='original'
            AND (i.descriptor->'owner_ids' ? r.ref_id
                 OR (j.kind='attachment_import' AND i.section='objects' AND r.ref_id=j.id)))
        OR (r.ref_kind IN ('source_capture','manifest') AND i.descriptor->'owner_ids' ? r.ref_id
            AND i.descriptor->>'representation'='source_capture'
            AND strpos(r.representation,':')>0
            AND right(i.descriptor->>'relative_path',
                length(substr(r.representation,strpos(r.representation,':')+1))+1)
                ='/' || substr(r.representation,strpos(r.representation,':')+1))
      )
      AND (i.descriptor->>'attachment_revision' IS NULL
           OR o.revision::text=i.descriptor->>'attachment_revision')
    GROUP BY i.job_id,i.section,i.ordinal
    HAVING count(DISTINCT o.id)=1
)
UPDATE checklist.storage_job_items i SET object_id=m.object_id
FROM matches m WHERE (i.job_id,i.section,i.ordinal)=(m.job_id,m.section,m.ordinal);
