SELECT jsonb_build_object('id',r.sort_id,'project_id',r.project_id,'session_id',r.recipient,
  'task_id',m.task_id,'message_id',r.message_id,'sender',CASE m.author_kind
    WHEN 'owner' THEN 'You' WHEN 'system' THEN 'Checklist'
    ELSE COALESCE(sender.details->>'label',m.details->>'author_display','Agent') END,
  'origin',CASE m.origin WHEN 'owner_verified' THEN 'human_ui' ELSE m.origin END,
  'kind',m.kind,'created_at',m.created_at,'delivery_state',r.receipt->>'state',
  'acknowledged_at',r.receipt->>'acknowledged_at',
  'purpose',m.details->>'purpose','action_requested',m.details->>'action_requested',
  'expected_response_state',m.details->'expected_response'->>'state',
  'text_preview',left(m.body,2048),'truncated',length(m.body)>2048)
 FROM checklist.agents_received_rows r JOIN checklist.messages m ON (m.project_id,m.id)=(r.project_id,r.message_id)
 LEFT JOIN checklist.sessions sender ON sender.id=m.author_session_id
 WHERE r.project_id=$1 AND r.recipient=$2 AND r.visible
 ORDER BY r.sort_task,r.sort_time,r.sort_id LIMIT $3 OFFSET $4
