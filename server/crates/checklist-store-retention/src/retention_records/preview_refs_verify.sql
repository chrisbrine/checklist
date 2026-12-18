-- Under the corpus fence, verify previously matched cleanup_previews by primary key.
-- Unchanged rows (changed=false) reuse their prescanned hash and token matches
-- without rereading payload_parts; changed rows are reread by preview_refs_since.sql.
SELECT p.project_id::text AS project,p.id::text,
       (age(p.xmin)<=age(xid($1::xid8)) AND p.xmin::text IS DISTINCT FROM m.seen_xmin) AS changed
FROM unnest($2::text[],$3::text[],$4::text[]) AS m(project_id,id,seen_xmin)
CROSS JOIN LATERAL (
    SELECT p.project_id,p.id,p.xmin FROM checklist.cleanup_previews p
     WHERE (p.project_id,p.id)=(m.project_id COLLATE "C",m.id COLLATE "C")
    OFFSET 0
) p
