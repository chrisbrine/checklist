(m.author_kind='owner' OR c.owner_participant OR m.audience='owner' OR
      EXISTS (SELECT FROM checklist.events addressed WHERE addressed.project_id=m.project_id AND addressed.occurred_at>=m.created_at
        AND addressed.entity_id=m.id AND addressed.entity_kind='message'
        AND addressed.kind='message_saved' AND addressed.visibility='owner') OR
      (m.conversation_id IS NULL AND m.effective_audience='all'
       AND COALESCE(m.details->>'recipient_kind','') NOT IN ('session','principal')
       AND NOT EXISTS (SELECT FROM checklist.events saved
         WHERE saved.project_id=m.project_id AND saved.entity_id=m.id AND saved.occurred_at>=m.created_at
           AND saved.entity_kind='message' AND saved.kind='message_saved'
           AND saved.visibility NOT IN ('owner','project'))))
AND NOT COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false)
AND m.epic_id IS NULL
AND ((m.task_id IS NOT NULL AND m.triage_id IS NULL
      AND EXISTS (SELECT FROM checklist.tickets vt
        WHERE (vt.project_id,vt.id)=(m.project_id,m.task_id)
          AND NOT vt.trashed AND NOT vt.purged))
     OR (m.triage_id IS NOT NULL AND m.task_id IS NULL
      AND EXISTS (SELECT FROM checklist.triages vg
        WHERE (vg.project_id,vg.id)=(m.project_id,m.triage_id))))
