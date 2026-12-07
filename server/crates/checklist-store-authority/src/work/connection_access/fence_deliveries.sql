UPDATE checklist.deliveries d
SET revision=d.revision+1,updated_at=statement_timestamp(),
  details=d.details || jsonb_build_object('owner_disconnect_ref',$4::text)
FROM checklist.messages m
WHERE d.project_id=$1 AND d.recipient_session_id=$2 AND d.recipient_generation=$3
  AND m.project_id=d.project_id AND m.id=d.message_id AND m.task_id IS NOT NULL
  AND d.state NOT IN ('acknowledged','addressed') AND d.acknowledged_at IS NULL
  AND NOT d.details ? 'owner_disconnect_ref'
  AND (
    d.external_outcome IN ('definitively_refused','unknown')
    OR d.details->>'host_status' IN ('held','refused','expired')
    OR d.push_state IN ('unavailable','failed','delivery_uncertain','uncertain')
  )
RETURNING d.id::text,d.revision::bigint
