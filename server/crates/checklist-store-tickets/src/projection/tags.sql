SELECT ticket_id::text, tag FROM (
    SELECT link.ticket_id, to_jsonb(g)-'storage_order' AS tag,
        row_number() OVER (PARTITION BY link.ticket_id ORDER BY g.storage_order) AS rn
    FROM checklist.ticket_tags link
    JOIN checklist.tags g ON g.project_id=link.project_id AND g.id=link.tag_id
    WHERE link.project_id=$1 AND link.ticket_id=ANY($2::text[])
) ranked WHERE rn<=1001 ORDER BY ticket_id, rn
