)))))
  ) AS candidate(ordinal, name, allowed) WHERE allowed
) classes
WHERE e.occurred_at >= $10::timestamptz AND e.occurred_at <= $11::timestamptz
  AND e.seq > $1 AND e.seq <= $2 AND e.project_id = ANY($4::text[]) AND classes.projections IS NOT NULL
  AND ('history' = ANY(classes.projections) OR e.visibility = 'project'
    OR ('needs_you' = ANY(classes.projections) AND e.entity_kind IN
        ('delivery','message','attachment','object','review','review_request','manifest','finding'))
    OR (e.visibility = 'owner' AND (
        (e.project_id = ANY($5::text[]) AND e.entity_kind IN (
          'task','ticket','attachment','object','attempt','review','review_request','manifest','finding','relation','batch'))
        OR (e.project_id = ANY($7::text[]) AND e.entity_kind IN (
          'task','ticket','attachment','object','attempt','review','review_request','manifest','finding','relation','batch'))
        OR (e.project_id = ANY($8::text[]) AND e.entity_kind IN (
          'request','human_request','media_round','media_item'))))
    OR (e.project_id = ANY($9::text[]) AND e.entity_kind IN ('delivery','message')
      AND EXISTS (SELECT FROM checklist.agents_received_rows received
        WHERE received.project_id = e.project_id AND received.visible
          AND (received.message_id = e.entity_id OR received.sort_id = 'd:' || e.entity_id))))
ORDER BY e.seq LIMIT $3
