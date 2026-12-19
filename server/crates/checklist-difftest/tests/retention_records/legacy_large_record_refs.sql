-- The large-record page statement before CL-713 (commit 18b1e45f), kept only as the
-- measurement baseline of record_proofs_measure.rs. Production no longer runs it.
-- Resolve the structural index's overflow entries by exact scoped source ID.
-- Unknown sources remain in the page with a NULL document and fail the proof.
WITH sources AS MATERIALIZED (
    SELECT source_project_id,source_id FROM checklist.epic_unproven_sources
    WHERE source_kind='record' AND reason='payload_too_large'
      AND (source_project_id,source_id)>($1::text COLLATE "C",$2::text COLLATE "C")
    ORDER BY source_project_id,source_id LIMIT $3
), candidates AS NOT MATERIALIZED (
    SELECT 'manifests' AS family,r.project_id,r.id,r.payload_id,to_jsonb(r) AS doc
      FROM checklist.manifests r
    UNION ALL SELECT 'project_revisions',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM checklist.project_revisions r
    UNION ALL SELECT 'workflow_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM checklist.workflow_records r
    UNION ALL SELECT 'import_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM checklist.import_records r
    UNION ALL SELECT 'media_records',r.project_id,r.id,r.payload_id,to_jsonb(r)
      FROM checklist.media_records r
), resolved AS (
    SELECT s.source_project_id,s.source_id,c.family,c.id AS record_id,c.doc,
           b.id,b.bytes,b.sha256,b.part_count
    FROM sources s JOIN candidates c ON c.project_id=s.source_project_id
        AND checklist.epic_reference_source_id(c.family,'record',jsonb_build_object('id',c.id))=s.source_id
    JOIN checklist.payloads b ON b.id=c.payload_id AND b.bytes>2000000
)
SELECT s.source_project_id::text AS project,s.source_id::text AS source,
       r.family::text AS family,r.record_id::text AS record_id,
       convert_to(r.doc::text,'UTF8') AS inline,r.id AS payload,r.bytes::bigint,
       r.sha256::bytea AS sha,r.part_count AS parts
FROM sources s LEFT JOIN resolved r USING (source_project_id,source_id)
ORDER BY s.source_project_id,s.source_id
