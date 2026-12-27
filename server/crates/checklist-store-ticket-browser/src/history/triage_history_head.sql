WITH combined AS (
  SELECT e.id, e.occurred_at, 'event' AS kind, e.kind AS event,
    COALESCE(e.payload->>'actor_display',
      CASE WHEN e.owner_proof_id IS NOT NULL THEN 'Owner' ELSE e.actor END) AS actor,
    COALESCE(e.payload->>'origin', 'service') AS origin,
    COALESCE(e.payload->>'reason', '') AS body,
    NULL::text AS delivery_state
  FROM checklist.events e
  WHERE ($3::text IS NULL OR $3 = 'event')
    AND e.project_id = $1 AND e.entity_id = $2
    AND e.occurred_at >= COALESCE((SELECT created_at FROM checklist.triages WHERE project_id = $1 AND id = $2), '-infinity'::timestamptz)
    AND e.entity_kind IN ('triage', 'group') AND e.visibility IN ('project', 'owner')
  UNION ALL
  SELECT m.id, m.created_at, 'message', m.kind,
    CASE m.author_kind WHEN 'owner' THEN 'Owner' WHEN 'system' THEN 'Checklist'
      ELSE COALESCE(m.details->>'author_display', s.details->>'label', 'Agent') END,
    CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,
    m.body,
    CASE WHEN m.pickup_pending THEN 'saved_for_pickup' END
  FROM checklist.messages m
  LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
  LEFT JOIN checklist.sessions s ON s.id = m.author_session_id
  WHERE ($3::text IS NULL OR $3 = 'message')
    AND m.project_id = $1 AND m.triage_id = $2 AND (
