SELECT m.project_id, m.id, m.origin, m.kind, m.requires_action, m.task_id, m.triage_id, m.body_excerpt
FROM unnest($1::text[], $2::text[]) AS k(project_id, id)
CROSS JOIN LATERAL (
    SELECT m.project_id::text AS project_id, m.id::text AS id,
           CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END AS origin,
           m.kind, m.requires_action, m.task_id::text AS task_id,
           m.triage_id::text AS triage_id, left(m.body, 240) AS body_excerpt
    FROM checklist.messages m
    WHERE m.project_id = k.project_id AND m.id = k.id
      AND (m.conversation_id IS NULL
           OR $3
           OR EXISTS (
               SELECT 1 FROM checklist.conversation_participants c
               WHERE c.project_id = m.project_id AND c.conversation_id = m.conversation_id
                 AND c.session_id = $4 AND c.generation = $5))
    LIMIT 1
) m
