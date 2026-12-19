SELECT p.project_id, d.message_id::text
FROM unnest($3::text[]) AS p(project_id)
CROSS JOIN LATERAL (
    SELECT message_id
    FROM checklist.deliveries
    WHERE recipient_session_id = $1
      AND recipient_generation = $2
      AND project_id = p.project_id
    ORDER BY created_at DESC, id DESC
    LIMIT 200
) d
