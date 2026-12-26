-- Linked ticket fingerprint for MediaItems (visible round link + item links in the round).
WITH linked AS (
    SELECT r.task_id
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.id = $2 AND r.family = 'media_round' AND r.task_id IS NOT NULL
    UNION
    SELECT i.task_id
    FROM checklist.media_records i
    WHERE i.project_id = $1 AND i.family = 'media_item' AND i.round_id = $2 AND i.task_id IS NOT NULL
)
SELECT p.taxonomy_revision::text,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_array(t.id, t.revision) ORDER BY t.id)
           FROM linked
           JOIN checklist.tickets t ON (t.project_id, t.id) = ($1, linked.task_id)
           WHERE NOT t.trashed AND NOT t.purged
       ), '[]'::jsonb)
FROM checklist.projects p
WHERE p.id = $1
