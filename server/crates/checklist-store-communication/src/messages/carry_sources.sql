FROM checklist.deliveries d
JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
JOIN checklist.sessions s ON s.id=d.recipient_session_id
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.project_id=d.project_id
JOIN checklist.session_projects sp ON sp.project_id=d.project_id AND sp.session_id=s.id
    AND sp.workspace_id=w.id AND sp.status='active' AND sp.generation=$2
JOIN checklist.project_grants g ON g.project_id=d.project_id AND g.issuer_id=s.id
    AND g.workspace_id=w.id AND g.revoked_at IS NULL
LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
WHERE d.recipient_session_id=$1 AND d.recipient_generation<$2
  AND s.authorization_generation=$2 AND s.state='active' AND s.ended_at IS NULL
  AND d.state='queued' AND d.acknowledged_at IS NULL AND NOT COALESCE(t.purged,false)
  AND NOT (d.details ?| array['owner_disconnect_ref','restore_incarnation','quarantined','carried_to_delivery_id'])
  -- A live broker reconnect advances all three generations together. An
  -- independent grant change increases the gap and permanently fences old
  -- receipts. A designation is pinned to its original session generation.
  AND NOT (d.details ? 'recipient_designation_id')
  AND d.details->'recipient_grant'->'designation' IS NULL
  AND d.details->'recipient_grant'->'project_grant_generation' =
      to_jsonb(g.generation::numeric - ($2::bigint::numeric - d.recipient_generation))
  AND d.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
  AND m.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
  AND m.details->'addressed' IS DISTINCT FROM 'true'::jsonb
  AND m.details->>'protected_notice' IS DISTINCT FROM 'work_health'
  AND (m.conversation_id IS NULL OR EXISTS (
    SELECT 1 FROM checklist.conversation_participants cp
    WHERE cp.project_id=m.project_id AND cp.conversation_id=m.conversation_id
      AND cp.session_id=$1 AND cp.generation IN ($2,d.recipient_generation)
    HAVING count(DISTINCT cp.generation)=2))
