SELECT t.id::text,coalesce(t.kind,'work') AS kind,
       CASE WHEN $2 THEN to_jsonb(ARRAY(
            SELECT tag.tag_id::text FROM checklist.ticket_tags tag
            WHERE tag.project_id=t.project_id AND tag.ticket_id=t.id
       )) ELSE '[]'::jsonb END AS tags
FROM checklist.tickets t
JOIN checklist.statuses s ON s.project_id=t.project_id AND s.id=t.status_id
JOIN checklist.projects p ON p.id=t.project_id
WHERE t.project_id=$1 AND NOT p.archived AND s.category='active' AND NOT t.archived AND NOT t.trashed AND NOT t.purged
ORDER BY t.storage_order
