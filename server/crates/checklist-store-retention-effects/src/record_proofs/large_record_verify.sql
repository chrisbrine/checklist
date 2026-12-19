-- Verify previously scanned large records by primary key under the corpus fence.
-- Any row whose inline SHA-256 or payload metadata changed is re-scanned live.
WITH expected AS MATERIALIZED (
    SELECT family,project_id COLLATE "C" AS project_id,
           record_id COLLATE "C" AS record_id,source_id COLLATE "C" AS source_id
    FROM unnest($1::text[],$2::text[],$3::text[],$4::text[])
         AS t(family,project_id,record_id,source_id)
), current_rows AS (
    SELECT e.project_id,e.source_id,r.doc,r.payload_id
    FROM expected e
    CROSS JOIN LATERAL (
        SELECT to_jsonb(m) AS doc,m.payload_id FROM checklist.manifests m
         WHERE e.family='manifests' AND (m.project_id,m.id)=(e.project_id,e.record_id)
        OFFSET 0
    ) r
    UNION ALL
    SELECT e.project_id,e.source_id,r.doc,r.payload_id
    FROM expected e
    CROSS JOIN LATERAL (
        SELECT to_jsonb(p) AS doc,p.payload_id FROM checklist.project_revisions p
         WHERE e.family='project_revisions' AND (p.project_id,p.id)=(e.project_id,e.record_id)
        OFFSET 0
    ) r
    UNION ALL
    SELECT e.project_id,e.source_id,r.doc,r.payload_id
    FROM expected e
    CROSS JOIN LATERAL (
        SELECT to_jsonb(w) AS doc,w.payload_id FROM checklist.workflow_records w
         WHERE e.family='workflow_records' AND w.id=e.record_id AND w.project_id=e.project_id
        OFFSET 0
    ) r
    UNION ALL
    SELECT e.project_id,e.source_id,r.doc,r.payload_id
    FROM expected e
    CROSS JOIN LATERAL (
        SELECT to_jsonb(i) AS doc,i.payload_id FROM checklist.import_records i
         WHERE e.family='import_records' AND (i.project_id,i.id)=(e.project_id,e.record_id)
        OFFSET 0
    ) r
    UNION ALL
    SELECT e.project_id,e.source_id,r.doc,r.payload_id
    FROM expected e
    CROSS JOIN LATERAL (
        SELECT to_jsonb(m) AS doc,m.payload_id FROM checklist.media_records m
         WHERE e.family='media_records' AND m.id=e.record_id AND m.project_id=e.project_id
        OFFSET 0
    ) r
)
SELECT c.project_id::text AS project,c.source_id::text AS source,
       sha256(convert_to(c.doc::text,'UTF8'))::bytea AS inline_sha,
       b.id AS payload,b.bytes::bigint,b.sha256::bytea AS sha,b.part_count AS parts
FROM current_rows c
CROSS JOIN LATERAL (
    SELECT id,bytes,sha256,part_count FROM checklist.payloads
     WHERE id=c.payload_id AND bytes>2000000
    OFFSET 0
) b
