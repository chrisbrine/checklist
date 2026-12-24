SELECT t.id::text,
       t.key,
       t.title,
       COALESCE(t.brief, '') AS brief,
       t.epic_id::text,
       e.key AS epic_key,
       e.name AS epic_name,
       COALESCE(t.kind, 'work') AS kind,
       COALESCE(t.readiness, 'draft') AS readiness,
       t.priority,
       t.archived,
       t.revision::bigint,
       COALESCE(s.name, 'Unknown') AS status_name,
       COALESCE(s.category, 'unknown') AS status_category,
       COALESCE(t.details->'acceptance', '[]'::jsonb) AS acceptance,
       COALESCE(t.details->>'disposition', 'open') AS disposition,
       t.details->>'duplicate_of_task_id' AS duplicate_of_task_id,
       COALESCE(t.details->'tag_ids', '[]'::jsonb) AS tag_ids,
       to_char(t.updated_at AT TIME ZONE 'UTC', 'YYYY-MM-DD"T"HH24:MI:SS.US"Z"') AS updated_at,
       CASE WHEN $4::text <> '' THEN
           ts_rank_cd(
               setweight(to_tsvector('english', COALESCE(t.title, '')), 'A')
               || setweight(to_tsvector('english', COALESCE(t.key, '')), 'A')
               || setweight(to_tsvector('english', COALESCE(t.brief, '')), 'B')
               || setweight(to_tsvector('english', COALESCE(t.details->>'acceptance', '')), 'C'),
               websearch_to_tsquery('english', $4::text)
           )::double precision
       ELSE 0.0::double precision END AS fts_rank,
       CASE WHEN $5::text <> '' THEN
           ts_rank_cd(
               setweight(to_tsvector('simple', COALESCE(t.title, '') || ' ' || COALESCE(t.key, '')), 'A')
               || setweight(to_tsvector('simple', COALESCE(t.brief, '') || ' ' || COALESCE(t.details->>'acceptance', '')), 'B'),
               websearch_to_tsquery('simple', $5::text)
           )::double precision
       ELSE 0.0::double precision END AS simple_rank
FROM checklist.tickets t
LEFT JOIN checklist.statuses s ON s.project_id = t.project_id AND s.id = t.status_id
LEFT JOIN checklist.epics e ON e.project_id = t.project_id AND e.id = t.epic_id
WHERE t.project_id = $1::text
  AND NOT t.purged
  AND NOT t.trashed
  AND ($2::boolean OR NOT t.archived)
  AND ($3::text = '' OR t.id <> $3::text)
  AND (
      (cardinality($6::text[]) > 0 AND t.id = ANY($6::text[]))
      OR ($4::text <> '' AND (
          to_tsvector('english', COALESCE(t.title, '') || ' ' || COALESCE(t.brief, '') || ' ' || COALESCE(t.details->>'acceptance', ''))
          @@ websearch_to_tsquery('english', $4::text)
      ))
      OR ($5::text <> '' AND (
          to_tsvector('simple', COALESCE(t.title, '') || ' ' || COALESCE(t.key, '') || ' ' || COALESCE(t.brief, '') || ' ' || COALESCE(t.details->>'acceptance', ''))
          @@ websearch_to_tsquery('simple', $5::text)
      ))
  )
ORDER BY (cardinality($6::text[]) > 0 AND t.id = ANY($6::text[])) DESC,
         fts_rank DESC,
         simple_rank DESC,
         t.storage_order DESC
LIMIT 200
