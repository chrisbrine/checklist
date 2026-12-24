SELECT t.id::text, t.key, t.revision::bigint, t.archived, t.trashed, t.purged
FROM checklist.tickets t WHERE t.project_id = $1::text AND t.id = ANY($2::text[])
