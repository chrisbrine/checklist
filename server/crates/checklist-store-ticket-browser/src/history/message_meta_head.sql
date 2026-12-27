SELECT orig.id::text, jsonb_build_object(
  'purpose', orig.details->>'purpose',
  'action_requested', orig.details->>'action_requested',
  'expected_response_state', orig.details->'expected_response'->>'state',
  'rich', orig.content_source IS NOT NULL,
  'is_own', (orig.author_kind = 'owner' OR orig.origin = 'owner_verified'),
  'revision_state', (
    SELECT CASE
      WHEN bool_or(m.kind = 'retraction') THEN 'retracted'
      WHEN bool_or(m.kind = 'correction') THEN 'corrected' END
    FROM checklist.messages m
    LEFT JOIN checklist.conversations c ON (c.project_id, c.id) = (m.project_id, m.conversation_id)
    WHERE m.project_id = orig.project_id
      AND m.details->>'correction_of' = orig.id
      AND m.kind IN ('correction', 'retraction')
