-- Resolve only newly inserted or concurrently modified payload_too_large sources
-- under the corpus fence.
WITH sources AS MATERIALIZED (
    SELECT project_id COLLATE "C" AS source_project_id,source_id COLLATE "C" AS source_id
    FROM unnest($1::text[],$2::text[]) AS s(project_id,source_id)
), resolved AS (
    SELECT s.source_project_id,s.source_id,c.family,c.id AS record_id,c.doc,
           b.id,b.bytes,b.sha256,b.part_count
    FROM sources s
    JOIN (
        SELECT 'manifests' AS family,project_id,id,payload_id,to_jsonb(r) AS doc FROM checklist.manifests r
        UNION ALL SELECT 'project_revisions',project_id,id,payload_id,to_jsonb(r) FROM checklist.project_revisions r
        UNION ALL SELECT 'workflow_records',project_id,id,payload_id,to_jsonb(r) FROM checklist.workflow_records r
        UNION ALL SELECT 'import_records',project_id,id,payload_id,to_jsonb(r) FROM checklist.import_records r
        UNION ALL SELECT 'media_records',project_id,id,payload_id,to_jsonb(r) FROM checklist.media_records r
    ) c ON c.project_id=s.source_project_id
       AND checklist.epic_reference_source_id(c.family,'record',jsonb_build_object('id',c.id))=s.source_id
    JOIN checklist.payloads b ON b.id=c.payload_id AND b.bytes>2000000
)
SELECT s.source_project_id::text AS project,s.source_id::text AS source,
       r.family::text AS family,r.record_id::text AS record_id,
       convert_to(r.doc::text,'UTF8') AS inline,r.id AS payload,r.bytes::bigint,
       r.sha256::bytea AS sha,r.part_count AS parts
FROM sources s LEFT JOIN resolved r USING (source_project_id,source_id)
ORDER BY s.source_project_id,s.source_id
