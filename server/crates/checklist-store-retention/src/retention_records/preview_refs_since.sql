-- Bounded cleanup_previews reread under the corpus fence: only rows written
-- since the prescan snapshot horizon ($1) whose (project_id,id,xmin) tuple
-- version was not already proved in prescan ($4,$5,$6), plus rows unproved
-- during prescan ($2,$3).
WITH seen AS MATERIALIZED (
    SELECT project_id COLLATE "C" AS project_id,id COLLATE "C" AS id,row_xmin
      FROM unnest($4::text[],$5::text[],$6::text[]) AS s(project_id,id,row_xmin)
), recent AS MATERIALIZED (
    SELECT p.project_id,p.id FROM checklist.cleanup_previews p
     WHERE age(p.xmin)<=age(xid($1::xid8))
       AND (p.project_id,p.id)>($7::text COLLATE "C",$8::text COLLATE "C")
       AND NOT EXISTS (
           SELECT FROM seen s
            WHERE (s.project_id,s.id)=(p.project_id,p.id) AND s.row_xmin=p.xmin::text
       )
    UNION
    SELECT project_id COLLATE "C",id COLLATE "C"
      FROM unnest($2::text[],$3::text[]) AS unproved(project_id,id)
     WHERE (project_id COLLATE "C",id COLLATE "C")>($7::text COLLATE "C",$8::text COLLATE "C")
)
SELECT p.project_id::text AS project,p.id::text,p.preview_id::text AS alias,
       checklist.epic_reference_source_id('cleanup_previews','record',jsonb_build_object('id',p.id))::text AS source,
       p.inline,p.payload_id AS payload,
       b.bytes::bigint,b.sha256::bytea AS sha,b.part_count AS parts,
       p.row_xmin,false AS is_recent
FROM recent r
CROSS JOIN LATERAL (
    SELECT p.project_id,p.id,p.preview_id,p.payload_id,
           convert_to((to_jsonb(p)-'id'-'preview_id')::text,'UTF8') AS inline,
           p.xmin::text AS row_xmin
      FROM checklist.cleanup_previews p
     WHERE (p.project_id,p.id)=(r.project_id,r.id)
    OFFSET 0
) p
LEFT JOIN checklist.payloads b ON b.id=p.payload_id
ORDER BY p.project_id,p.id LIMIT $9
