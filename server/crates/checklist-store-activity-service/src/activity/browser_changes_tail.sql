))))),
    (12, 'integration', e.entity_kind = 'integration' OR (
      e.entity_kind = 'epic' AND EXISTS (
        SELECT FROM checklist.integration_links l
        WHERE l.project_id = e.project_id AND l.epic_id = e.entity_id AND l.removed_at IS NULL)))
  ) AS candidate(ordinal, name, allowed) WHERE allowed
) classes
WHERE e.occurred_at >= $10::timestamptz AND e.occurred_at <= $11::timestamptz
  AND e.seq > $1 AND e.seq <= $2 AND classes.projections IS NOT NULL
  AND (e.project_id = ANY($4::text[]) OR (
    e.project_id IS NULL AND e.entity_kind = 'integration' AND e.visibility = 'owner'
    AND EXISTS (
      SELECT FROM checklist.integration_links l
      WHERE l.project_id = ANY($4::text[]) AND l.removed_at IS NULL AND (
        e.kind IN ('integration_settings_saved', 'integration_check_started', 'integration_check_waiting',
                   'integration_check_progress', 'integration_check_finished')
        OR (e.kind = 'integration_links_resumed' AND jsonb_typeof(e.payload->'link_ids') = 'array'
            AND (e.payload->'link_ids') ? l.id)
        OR (e.kind IN ('integration_connection_edited', 'integration_connection_disconnected')
            AND l.connection_id = e.entity_id)))))
  AND ('history' = ANY(classes.projections) OR e.visibility = 'project'
    OR ('needs_you' = ANY(classes.projections) AND e.entity_kind IN
        ('delivery','message','attachment','object','review','review_request','manifest','finding'))
    OR (e.visibility = 'owner' AND (
        e.entity_kind = 'integration' OR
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
