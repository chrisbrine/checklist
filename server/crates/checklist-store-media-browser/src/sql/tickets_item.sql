-- Linked ticket fingerprint for MediaItemRead (visible item link + rework follow-up ticket link).
WITH linked AS (
    SELECT i.task_id
    FROM checklist.media_records i
    WHERE i.project_id = $1 AND i.id = $3 AND i.family = 'media_item' AND i.round_id = $2
      AND i.task_id IS NOT NULL
    UNION
    SELECT r.task_id
    FROM checklist.media_records r
    WHERE r.project_id = $1 AND r.family = 'media_rework_link' AND r.item_id = $3
      AND r.task_id IS NOT NULL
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
