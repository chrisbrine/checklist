SELECT e.seq, e.id::text, e.project_id::text, COALESCE(e.entity_id::text,''),
       COALESCE(e.entity_kind,''), e.actor::text, e.kind,
       to_char(e.occurred_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
       floor(EXTRACT(EPOCH FROM e.occurred_at))::bigint,
       e.payload
FROM checklist.events e
WHERE e.project_id = $1
  AND e.entity_id = ANY($2::text[])
  AND e.seq > $3 AND e.seq <= $4
  AND e.occurred_at >= $5::timestamptz
  AND e.occurred_at <= $6::timestamptz
  AND CASE e.visibility
      WHEN 'project' THEN true
      WHEN 'owner' THEN $7
      WHEN 'session' THEN $7 OR e.visibility_key = $8
      WHEN 'conversation' THEN $7 OR EXISTS (
          SELECT 1 FROM checklist.conversation_participants c
          WHERE c.project_id = e.project_id AND c.conversation_id = e.visibility_key
            AND c.session_id = $8 AND c.generation = $9)
      ELSE false END
ORDER BY e.seq ASC
LIMIT $10
