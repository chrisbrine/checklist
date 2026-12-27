)))),
    (8, 'agents', e.project_id = ANY($9::text[]) AND e.entity_kind IN ('session','machine','project','task','ticket','delivery','triage','group','attempt')),
    (9, 'received', e.project_id = ANY($9::text[]) AND (e.entity_kind IN ('task','ticket')
      OR (e.entity_kind IN ('delivery','message') AND EXISTS (
        SELECT FROM checklist.agents_received_rows received
        WHERE received.project_id = e.project_id AND received.visible
          AND (received.message_id = e.entity_id OR received.sort_id = 'd:' || e.entity_id))))),
    (10, 'history', e.project_id = ANY($7::text[]) AND (
      (e.entity_kind IN ('task','ticket') AND e.visibility IN ('project','owner') AND EXISTS (
        SELECT FROM checklist.tickets t WHERE (t.project_id, t.id) = (e.project_id, e.entity_id)
          AND NOT t.trashed AND NOT t.purged))
      OR (e.entity_kind = 'import_receipt' AND e.visibility IN ('project','owner'))
      OR (e.entity_kind IN ('message','delivery') AND EXISTS (
        SELECT FROM checklist.messages m
        LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
        WHERE m.project_id = e.project_id
          AND m.id = CASE WHEN e.entity_kind = 'message' THEN e.entity_id
            ELSE (SELECT d.message_id FROM checklist.deliveries d WHERE (d.project_id, d.id) = (e.project_id, e.entity_id)) END
          AND (
