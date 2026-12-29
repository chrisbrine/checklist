SELECT scope.project::text, d.created_at,
    CASE WHEN ({INBOX_RECIPIENT}) IS NOT TRUE THEN 'hidden'
         WHEN COALESCE(d.details->'canonical_record_invalid'='true'::jsonb,false)
           OR COALESCE(m.details->'canonical_record_invalid'='true'::jsonb,false) THEN 'malformed'
         WHEN m.origin='system' THEN 'system' ELSE 'note' END,
    jsonb_strip_nulls(jsonb_build_object('project_id',d.project_id,'project_name',p.name,
      'message_id',d.message_id,'delivery_id',d.id,'delivery_state',d.state,'created_at',d.created_at,
      'human_request_id',m.details->'human_request_id','human_response_id',m.details->'human_response_id',
      'task_id',m.task_id,'task_key',t.key,'task_title',t.title,'kind',m.kind,
      'purpose',m.details->'purpose','action_requested',m.details->'action_requested',
      '_expected_response',m.details->'expected_response',
      'origin',CASE WHEN m.origin='owner_verified' THEN 'human_ui' ELSE m.origin END,
      'author_display',CASE WHEN m.author_kind='owner' THEN 'You' WHEN m.author_kind='system' THEN 'Checklist'
                            ELSE COALESCE(s.details->>'label','Worker') END)) ||
    jsonb_build_object('subject', ({MESSAGE_SUBJECT}->'subject') - ARRAY['title','project_id','project_name'])
  FROM unnest($1::text[]) WITH ORDINALITY AS scope(project, ord)
  CROSS JOIN LATERAL (
    SELECT * FROM checklist.deliveries
    WHERE recipient_session_id=$2 AND recipient_generation=$3
      AND project_id=scope.project AND state='queued'
    ORDER BY created_at DESC,id DESC LIMIT $7
  ) d
  LEFT JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
  LEFT JOIN checklist.projects p ON p.id=m.project_id
  LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
  {SUBJECT_JOINS}
  LEFT JOIN checklist.sessions s ON s.id=m.author_session_id
  ORDER BY scope.ord,d.created_at DESC,d.id DESC
