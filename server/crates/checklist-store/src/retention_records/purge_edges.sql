-- Retained previews protect the same ticket's records and any applied job.
WITH previews AS MATERIALIZED (
    SELECT checklist.epic_reference_source_id('cleanup_previews','record',to_jsonb(p))::text AS source_id,
           p.applied_job_id,p.details,p.payload_id,checklist.retention_receipt_payload(p.payload_id) AS body
    FROM checklist.cleanup_previews p WHERE p.project_id=$3 AND p.task_id=$4
), edges(source_id,foreign_source,target) AS (
    SELECT e.source_id::text,e.source_project_id IS DISTINCT FROM $3,e.target::text
    FROM checklist.epic_incoming_refs e WHERE e.source_kind='record' AND e.target=ANY($1)
    UNION
    SELECT p.source_id,false,t.id
    FROM previews p CROSS JOIN unnest($1::text[]) t(id)
    WHERE t.id<>$4 AND (p.applied_job_id=t.id OR checklist.retention_references(p.details,ARRAY[t.id])
        OR COALESCE(checklist.retention_references(p.body,ARRAY[t.id]),p.payload_id IS NOT NULL))
    UNION
    SELECT p.source_id,p.project_id IS DISTINCT FROM $3,p.applied_job_id
    FROM (
        SELECT checklist.epic_reference_source_id('cleanup_previews','record',to_jsonb(p))::text AS source_id,
               p.project_id,p.applied_job_id
        FROM checklist.cleanup_previews p
        WHERE p.applied_job_id=ANY($1) AND (p.project_id,p.task_id)<>($3,$4)
    ) p
)
SELECT source_id,foreign_source,target FROM edges ORDER BY source_id,foreign_source,target LIMIT $2
