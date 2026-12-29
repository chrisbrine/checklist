FROM checklist.deliveries d
JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
JOIN checklist.sessions s ON s.id=d.recipient_session_id
JOIN LATERAL checklist.broker_project_access(s.id,d.project_id) a ON a.session_generation=$2
JOIN checklist.session_projects sp ON sp.project_id=a.project_id AND sp.session_id=s.id
    AND sp.workspace_id IS NOT DISTINCT FROM a.workspace_id AND sp.status='active' AND sp.generation=$2
CROSS JOIN LATERAL (SELECT a.roles ? 'worker' AS worker) roles
LEFT JOIN checklist.tickets t ON t.project_id=m.project_id AND t.id=m.task_id
WHERE d.recipient_session_id=$1 AND d.recipient_generation<$2
  AND a.roles ?| ARRAY['worker','reviewer','orchestrator']
  AND checklist.capability_allows(a.agent,'session_inbox',roles.worker)
  AND checklist.capability_allows(a.workspace,'session_inbox',roles.worker)
  AND checklist.broker_capability_allows(a.attested,a.owner_capabilities,'session_inbox',roles.worker)
  AND checklist.capability_allows(a.machine,'session_inbox',true)
  AND s.authorization_generation=$2 AND s.state='active' AND s.ended_at IS NULL
  AND d.state='queued' AND d.acknowledged_at IS NULL AND NOT COALESCE(t.purged,false)
  AND NOT (d.details ?| array['owner_disconnect_ref','restore_incarnation','quarantined','carried_to_delivery_id'])
  -- A live broker reconnect advances all three generations together. An
  -- independent grant change increases the gap and permanently fences old
  -- receipts. A designation is pinned to its original session generation.
  AND NOT (d.details ? 'recipient_designation_id')
  AND d.details->'recipient_grant'->'designation' IS NULL
  AND d.details->'recipient_grant'->'project_grant_generation' =
      to_jsonb(a.generation::numeric - ($2::bigint::numeric - d.recipient_generation))
  AND d.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
  AND m.details->'canonical_record_invalid' IS DISTINCT FROM 'true'::jsonb
  AND m.details->'addressed' IS DISTINCT FROM 'true'::jsonb
  AND m.details->>'protected_notice' IS DISTINCT FROM 'work_health'
  AND (m.conversation_id IS NULL OR EXISTS (
    SELECT 1 FROM checklist.conversation_participants cp
    WHERE cp.project_id=m.project_id AND cp.conversation_id=m.conversation_id
      AND cp.session_id=$1 AND cp.generation IN ($2,d.recipient_generation)
    HAVING count(DISTINCT cp.generation)=2))
  AND (d.recipient_role IS DISTINCT FROM 'triage_orchestrator' OR NOT EXISTS (
    SELECT 1 FROM checklist.triage_orchestrations o
    WHERE o.project_id=d.project_id AND o.session_id=$1 AND o.ended_at IS NULL AND o.state='active'
      AND (COALESCE(d.details->>'triage_id',m.triage_id) IS NULL
           OR o.triage_id=COALESCE(d.details->>'triage_id',m.triage_id))
      AND (o.authorization_generation<$2
           OR COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation)) IS DISTINCT FROM to_jsonb($2::bigint))))
  AND (d.recipient_attempt_id IS NULL OR NOT EXISTS (
    SELECT 1 FROM checklist.attempts att
    WHERE att.project_id=d.project_id AND att.id=d.recipient_attempt_id
      AND att.session_id=$1 AND att.state='active' AND att.authorization_generation<$2))
