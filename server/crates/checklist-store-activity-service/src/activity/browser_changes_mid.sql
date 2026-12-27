 GROUP BY a.id HAVING count(*) = 1 AND min(m.id::text) = CASE WHEN e.entity_kind = 'message' THEN e.entity_id
        ELSE (SELECT d.message_id FROM checklist.deliveries d WHERE (d.project_id, d.id) = (e.project_id, e.entity_id)) END)
      ELSE true END AND 
