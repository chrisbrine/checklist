-- The project events that can name one of the keys $2. The structural index
-- holds every key and string value of each whole event row, so an indexed
-- event that names a key in its entity or payload is one of these. An event
-- the index could not prove (`epic_unproven_sources`) is a candidate too.
-- The only token the index leaves out of an event is a retired Epic ID in an
-- `epic_deleted` payload; the caller refuses keys that are retired targets.
-- Each key is one probe of the reference layout that `epic_refs_to` selects (CL-782).
WITH keys AS MATERIALIZED (
    SELECT DISTINCT key COLLATE "C" AS key FROM unnest($2::text[]) AS input(key)
)
SELECT r.source_id AS id
FROM keys
CROSS JOIN LATERAL checklist.epic_refs_to(keys.key) r
WHERE r.source_kind='event' AND r.source_project_id=$1::text COLLATE "C"
UNION
SELECT u.source_id::text
FROM checklist.epic_unproven_sources u
WHERE u.source_kind='event' AND u.source_project_id=$1::text COLLATE "C"
LIMIT $3
