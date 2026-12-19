WITH req AS (
    SELECT project_id, after_seq, lim
    FROM unnest($1::text[], $2::bigint[], $3::bigint[]) AS u(project_id, after_seq, lim)
),
targets AS (
    SELECT project_id, array_agg(entity_id) AS entity_ids
    FROM unnest($4::text[], $5::text[]) AS t(project_id, entity_id)
    GROUP BY project_id
)
SELECT r.project_id, e.seq, e.occurred_at
FROM req r
JOIN targets t ON t.project_id = r.project_id
CROSS JOIN LATERAL (
    SELECT e.seq, e.occurred_at
    FROM checklist.events e
    WHERE e.project_id = r.project_id
      AND e.entity_id = ANY(t.entity_ids)
      AND e.seq > r.after_seq AND e.seq <= $6
      AND e.occurred_at >= $7::timestamptz
      AND e.occurred_at <= $8::timestamptz
      AND CASE e.visibility
          WHEN 'project' THEN true
          WHEN 'owner' THEN $9
          WHEN 'session' THEN $9 OR e.visibility_key = $10
          WHEN 'conversation' THEN $9 OR EXISTS (
              SELECT 1 FROM checklist.conversation_participants c
              WHERE c.project_id = e.project_id AND c.conversation_id = e.visibility_key
                AND c.session_id = $10 AND c.generation = $11)
          ELSE false END
    ORDER BY e.seq ASC
    LIMIT r.lim
) e
ORDER BY r.project_id, e.seq ASC
