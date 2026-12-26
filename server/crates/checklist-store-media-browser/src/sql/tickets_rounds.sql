-- Linked ticket fingerprint for MediaRounds (visible linked tickets across rounds).
SELECT p.taxonomy_revision::text,
       COALESCE((
           SELECT jsonb_agg(jsonb_build_array(t.id, t.revision) ORDER BY t.id)
           FROM (
               SELECT DISTINCT r.task_id
               FROM checklist.media_records r
               WHERE r.project_id = $1 AND r.family = 'media_round' AND r.task_id IS NOT NULL
           ) linked
           JOIN checklist.tickets t ON (t.project_id, t.id) = ($1, linked.task_id)
           WHERE NOT t.trashed AND NOT t.purged
       ), '[]'::jsonb)
FROM checklist.projects p
WHERE p.id = $1
