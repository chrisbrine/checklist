-- One page of oversized (`payload_too_large`) record sources, each resolved to its record's
-- current envelope and payload metadata, with the source's stored proof (migration 070234).
-- A proof binds while its family and record ID still hash to the source ID; its record is then
-- read by primary key. Only unbound sources are resolved, from the payloads over 2,000,000
-- bytes; with none, that scan does not run. An unresolved source keeps a NULL envelope and
-- fails the proof. `fresh` holds while the proof's payload identity is current (the caller
-- checks `version`). The token arrays are never read here.
WITH sources AS MATERIALIZED (
    SELECT source_project_id COLLATE "C" AS project_id,source_id COLLATE "C" AS source_id
    FROM checklist.epic_unproven_sources
    WHERE source_kind='record' AND reason='payload_too_large'
      AND (source_project_id,source_id)>($1::text COLLATE "C",$2::text COLLATE "C")
    ORDER BY source_project_id,source_id LIMIT $3
), bound AS MATERIALIZED (
    SELECT s.project_id,s.source_id,p.family,p.record_id,p.extraction_version,p.payload_id,
           p.payload_bytes,p.payload_sha256,p.payload_parts,p.parts_fingerprint,p.matched_tokens
    FROM sources s JOIN checklist.retention_record_proofs p
      ON (p.source_project_id,p.source_id)=(s.project_id,s.source_id)
    WHERE checklist.epic_reference_source_id(p.family,'record',jsonb_build_object('id',p.record_id))
          =s.source_id
), unbound AS MATERIALIZED (
    SELECT s.project_id,s.source_id FROM sources s
    WHERE NOT EXISTS (SELECT FROM bound b WHERE (b.project_id,b.source_id)=(s.project_id,s.source_id))
), large AS MATERIALIZED (
    SELECT id FROM checklist.payloads WHERE bytes>2000000 AND EXISTS (SELECT FROM unbound)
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
), current_rows AS (
    SELECT u.project_id,u.source_id,c.family,c.id AS record_id,c.doc,c.payload_id
    FROM unbound u JOIN candidates c ON c.project_id=u.project_id
     AND checklist.epic_reference_source_id(c.family,'record',jsonb_build_object('id',c.id))=u.source_id
    UNION ALL
    SELECT b.project_id,b.source_id,b.family,b.record_id,r.doc,r.payload_id
    FROM bound b CROSS JOIN LATERAL (
        SELECT to_jsonb(m) AS doc,m.payload_id FROM checklist.manifests m
         WHERE b.family='manifests' AND (m.project_id,m.id)=(b.project_id,b.record_id)
        UNION ALL SELECT to_jsonb(p),p.payload_id FROM checklist.project_revisions p
         WHERE b.family='project_revisions' AND (p.project_id,p.id)=(b.project_id,b.record_id)
        UNION ALL SELECT to_jsonb(w),w.payload_id FROM checklist.workflow_records w
         WHERE b.family='workflow_records' AND w.id=b.record_id AND w.project_id=b.project_id
        UNION ALL SELECT to_jsonb(i),i.payload_id FROM checklist.import_records i
         WHERE b.family='import_records' AND (i.project_id,i.id)=(b.project_id,b.record_id)
        UNION ALL SELECT to_jsonb(m),m.payload_id FROM checklist.media_records m
         WHERE b.family='media_records' AND m.id=b.record_id AND m.project_id=b.project_id
    ) r
)
SELECT s.project_id::text AS project,s.source_id::text AS source,c.family::text AS family,
       c.record_id::text AS record_id,convert_to(c.doc::text,'UTF8') AS inline,x.id AS payload,
       x.bytes::bigint AS bytes,x.sha256::bytea AS sha,x.part_count AS parts,
       b.extraction_version AS version,
       COALESCE(x.id=b.payload_id AND x.bytes=b.payload_bytes AND x.sha256=b.payload_sha256
                AND x.part_count=b.payload_parts,false) AS fresh,
       b.parts_fingerprint::bytea AS fingerprint,COALESCE(b.matched_tokens,'{}')::text[] AS matched,
       (SELECT count(*) FROM checklist.retention_record_proofs) AS proofs
FROM sources s
LEFT JOIN bound b USING (project_id,source_id)
LEFT JOIN current_rows c USING (project_id,source_id)
LEFT JOIN LATERAL (SELECT id,bytes,sha256,part_count FROM checklist.payloads
                   WHERE id=c.payload_id AND bytes>2000000 OFFSET 0) x ON true
ORDER BY s.project_id,s.source_id
