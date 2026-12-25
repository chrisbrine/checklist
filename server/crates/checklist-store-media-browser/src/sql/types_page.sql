-- Paged review types for MediaTypes: turned-on first, then by title, then by ID.
SELECT r.id::text AS id,
       r.project_id::text AS project_id,
       r.revision::text AS revision,
       left(COALESCE(r.details->>'title', ''), 512) AS title,
       COALESCE(r.state, 'draft') AS state,
       COALESCE(r.details->'enabled' = 'true'::jsonb, false) AS enabled
FROM checklist.media_records r
WHERE r.project_id = $1 AND r.family = 'media_review_type'
ORDER BY COALESCE(r.details->'enabled' = 'true'::jsonb, false) DESC,
         left(COALESCE(r.details->>'title', ''), 512) COLLATE "C" ASC,
         r.id COLLATE "C" ASC
LIMIT $2 OFFSET $3
