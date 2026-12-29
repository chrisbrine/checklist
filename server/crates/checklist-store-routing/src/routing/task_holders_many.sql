WITH RECURSIVE current AS (
  SELECT t.id AS task_id, a.id, a.session_id, a.authorization_generation,
         a.parent_attempt_id, ARRAY[a.id] AS visited
  FROM checklist.tickets t
  JOIN checklist.attempts a
    ON a.project_id = t.project_id AND a.task_id = t.id AND a.id = t.active_attempt_id
  WHERE t.project_id = $1 AND t.id = ANY($2::text[]) AND a.state = 'active'
  UNION ALL
  SELECT c.task_id, a.id, a.session_id, a.authorization_generation,
         a.parent_attempt_id, c.visited || a.id
  FROM current c
  JOIN checklist.attempts a
    ON a.project_id = $1 AND a.task_id = c.task_id AND a.parent_attempt_id = c.id
  WHERE a.state = 'active' AND NOT a.id = ANY(c.visited) AND cardinality(c.visited) < 32
)
SELECT task_id::text, id::text, session_id::text,
       authorization_generation::bigint AS generation,
       parent_attempt_id IS NOT NULL AS child
FROM current
WHERE session_id IS NOT NULL AND authorization_generation IS NOT NULL
ORDER BY task_id, child, session_id, id
