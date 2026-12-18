-- Store-wide cleanup_previews corpus scan. Runs at a snapshot before the corpus
-- fence when a prescan is used, or under the fence when no covering prescan exists.
SELECT p.project_id::text AS project,p.id::text,p.preview_id::text AS alias,
       checklist.epic_reference_source_id('cleanup_previews','record',jsonb_build_object('id',p.id))::text AS source,
       convert_to((to_jsonb(p)-'id'-'preview_id')::text,'UTF8') AS inline,p.payload_id AS payload,
       b.bytes::bigint,b.sha256::bytea AS sha,b.part_count AS parts,
       p.xmin::text AS row_xmin,
       ($4::text IS NOT NULL AND age(p.xmin)<=age(xid($4::xid8))) AS is_recent
FROM checklist.cleanup_previews p LEFT JOIN checklist.payloads b ON b.id=p.payload_id
WHERE (p.project_id,p.id)>($1::text COLLATE "C",$2::text COLLATE "C")
ORDER BY p.project_id,p.id LIMIT $3
