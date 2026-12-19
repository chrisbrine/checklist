-- Resolve oversized record sources exactly, with the current envelope and payload metadata.
-- Only a record whose detached payload is over 2,000,000 bytes can be such a source, so the
-- match starts from those payloads (`payloads_oversized_idx`, migration 070234) and never
-- walks the other rows of the five record families. An unresolved source keeps its row with a
-- NULL envelope and fails the proof.
WITH sources AS MATERIALIZED (
    SELECT project_id COLLATE "C" AS source_project_id,source_id COLLATE "C" AS source_id
    FROM unnest($1::text[],$2::text[]) AS s(project_id,source_id)
), large AS MATERIALIZED (
    SELECT id,bytes,sha256,part_count FROM checklist.payloads WHERE bytes>2000000
), candidates AS (
    SELECT 'manifests' AS family,r.project_id,r.id,r.payload_id,to_jsonb(r) AS doc
      FROM large l JOIN checklist.manifests r ON r.payload_id=l.id
    UNION ALL SELECT 'project_revisions',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM large l JOIN checklist.project_revisions r ON r.payload_id=l.id
    UNION ALL SELECT 'workflow_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM large l JOIN checklist.workflow_records r ON r.payload_id=l.id
    UNION ALL SELECT 'import_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM large l JOIN checklist.import_records r ON r.payload_id=l.id
    UNION ALL SELECT 'media_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM large l JOIN checklist.media_records r ON r.payload_id=l.id
), resolved AS (
    SELECT s.source_project_id,s.source_id,c.family,c.id AS record_id,c.doc,
           l.id,l.bytes,l.sha256,l.part_count
    FROM sources s
    JOIN candidates c ON c.project_id=s.source_project_id
        AND checklist.epic_reference_source_id(c.family,'record',jsonb_build_object('id',c.id))=s.source_id
    JOIN large l ON l.id=c.payload_id
)
SELECT s.source_project_id::text AS project,s.source_id::text AS source,
       r.family::text AS family,r.record_id::text AS record_id,
       convert_to(r.doc::text,'UTF8') AS inline,r.id AS payload,r.bytes::bigint,
       r.sha256::bytea AS sha,r.part_count AS parts
FROM sources s LEFT JOIN resolved r USING (source_project_id,source_id)
ORDER BY s.source_project_id,s.source_id
