)
           LIMIT 1
       ) END AS request_id
FROM checklist.messages m
LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
LEFT JOIN checklist.sessions s ON s.id = m.author_session_id
LEFT JOIN LATERAL (
    SELECT jsonb_agg(item ORDER BY key, id) AS items
    FROM (
        SELECT DISTINCT ON (rt.id) rt.id, rt.key,
               jsonb_build_object(
                   'id', rt.id,
                   'project_id', rt.project_id,
                   'key', rt.key,
                   'title', rt.title,
                   'status_name', COALESCE(st.name, 'Unknown'),
                   'status_category', COALESCE(st.category, 'unknown')
               ) AS item
        FROM jsonb_array_elements(
            CASE WHEN jsonb_typeof(m.details->'related_tickets') = 'array'
                 THEN m.details->'related_tickets' ELSE '[]'::jsonb END
        ) elem
        JOIN checklist.tickets rt
          ON rt.project_id = m.project_id
         AND rt.id = COALESCE(
             NULLIF(elem->>'task_id', ''),
             NULLIF(elem->>'id', ''),
             CASE WHEN jsonb_typeof(elem) = 'string' THEN NULLIF(elem#>>'{}', '') END
         )
         AND NOT rt.trashed AND NOT rt.purged
        LEFT JOIN checklist.statuses st ON (st.project_id, st.id) = (rt.project_id, rt.status_id)
        ORDER BY rt.id
        LIMIT 50
    ) dedup
) rel ON true
WHERE m.project_id = $1 AND m.id = $2 AND (
