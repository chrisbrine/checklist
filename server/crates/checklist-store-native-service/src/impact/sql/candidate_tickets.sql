SELECT t.id::text, t.key, t.title, COALESCE(t.brief, '') AS brief, t.epic_id::text, e.key AS epic_key,
       COALESCE(t.kind, 'work') AS kind, COALESCE(t.readiness, 'draft') AS readiness, t.revision::bigint,
       COALESCE((t.details->>'acceptance_revision')::bigint, 1) AS acceptance_revision,
       t.current_manifest_id::text, COALESCE(s.name, 'Unknown') AS status_name,
       COALESCE(s.category, 'unknown') AS status_category, COALESCE(t.details->'acceptance', '[]'::jsonb) AS acceptance
FROM checklist.tickets t
LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
LEFT JOIN checklist.epics e ON e.project_id = t.project_id AND e.id = t.epic_id
WHERE t.project_id = $1::text AND NOT t.purged AND NOT t.trashed AND NOT t.archived
  AND ($2::boolean OR COALESCE(s.category, 'unknown') NOT IN ('done', 'completed'))
  AND ((cardinality($3::text[]) > 0 AND t.id = ANY($3::text[]))
       OR ($4::text <> '' AND (to_tsvector('simple', COALESCE(t.title, '') || ' ' || COALESCE(t.key, '') || ' ' || COALESCE(t.brief, '') || ' ' || COALESCE(t.details->>'acceptance', '')) @@ websearch_to_tsquery('simple', $4::text))))
ORDER BY (cardinality($3::text[]) > 0 AND t.id = ANY($3::text[])) DESC, t.storage_order DESC LIMIT 200
