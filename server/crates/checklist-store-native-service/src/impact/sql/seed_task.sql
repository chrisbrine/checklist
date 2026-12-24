SELECT t.id::text, t.key, t.title, t.revision::bigint,
       COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acceptance_revision
FROM checklist.tickets t WHERE t.project_id = $1::text AND t.id = $2::text AND NOT t.purged AND NOT t.trashed AND NOT t.archived
