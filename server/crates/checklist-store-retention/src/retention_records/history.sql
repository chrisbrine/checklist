-- The exact purge history among the candidate events $2: each project event
-- whose entity or payload names one of the keys $3.
SELECT e.seq,e.occurred_at::text AS occurred_at,e.id::text,encode(sha256(convert_to(e.payload::text,'UTF8')),'hex') AS hash
FROM checklist.event_ids i
JOIN checklist.events e ON (e.occurred_at,e.seq)=(i.occurred_at,i.seq)
WHERE i.id=ANY($2::text[] COLLATE "C") AND e.project_id=$1
  AND (e.entity_id=ANY($3) OR checklist.retention_references(e.payload,$3))
ORDER BY e.seq LIMIT $4
