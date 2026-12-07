SELECT jsonb_strip_nulls(jsonb_build_object(
  'project_id',sp.project_id,'task_id',t.id,'session_id',s.id,'installation',s.native_installation,
  'authorization_generation',s.authorization_generation::text,'revision',s.revision,'provider',s.provider,
  'proof_level',checklist.native_proof_level(s.conversation_proof_location,b.attestation->>'binding_scope'),
  'readiness',CASE WHEN route.configured THEN 'unknown' ELSE 'unavailable' END,
  'missing_capability',CASE WHEN route.configured THEN 'current_host_readiness' ELSE 'desktop_host_binding' END,
  'last_host_observation',observation.value
))
FROM checklist.session_projects sp
JOIN checklist.tickets t ON t.project_id=sp.project_id AND t.id=$2 AND NOT t.purged AND NOT t.trashed
JOIN checklist.sessions s ON s.id=sp.session_id
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id AND b.workspace_id=sp.workspace_id
JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id AND machine.kind='machine'
JOIN checklist.identity_machines host ON host.issuer_id=machine.id
JOIN checklist.project_grants sg ON sg.issuer_id=s.id AND sg.project_id=sp.project_id
JOIN checklist.project_grants mg ON mg.issuer_id=s.machine_id AND mg.project_id=sp.project_id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.machine_id=s.machine_id
  AND w.project_id=sp.project_id AND w.id=sg.workspace_id
CROSS JOIN LATERAL (
  SELECT s.provider IN ('codex','claude') AND s.provider || '_desktop'=w.binding_scope
    AND host.providers ? s.provider AND checklist.capability_allows(sg.capabilities,'session_inbox',true)
    AS configured
) route
LEFT JOIN LATERAL (
  SELECT jsonb_build_object('delivery_id',d.id,'message_id',d.message_id,
      'status',COALESCE(d.details->>'host_status',d.details#>>'{desktop_relay_result,kind}'),
      'observed_at',COALESCE(d.details->'host_status_at',d.details->'desktop_relay_recorded_at')) AS value
  FROM checklist.deliveries d
  JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id AND m.task_id=t.id
  WHERE route.configured AND d.project_id=sp.project_id AND d.recipient_session_id=s.id AND d.recipient_generation=$5
    AND EXISTS (SELECT FROM checklist.delivery_effect_attempts e JOIN checklist.worker_jobs j ON j.id=e.job_id
      WHERE e.project_id=d.project_id AND e.delivery_id=d.id AND e.recipient_generation=d.recipient_generation
        AND j.kind='desktop_delivery' AND j.project_id=d.project_id
        AND j.target_id=s.id AND j.machine_id=s.machine_id)
    AND (
      (s.provider='claude' AND d.details->>'host_status' IN ('held','refused','expired')
        AND jsonb_typeof(d.details->'host_status_at')='string')
      OR (d.details->'host_status' IS NULL
        AND d.details#>>'{desktop_relay_result,kind}' IN ('provider_accepted','transport_written','refused','uncertain')
        AND jsonb_typeof(d.details->'desktop_relay_recorded_at')='string')
    )
  ORDER BY COALESCE(d.details->>'host_status_at',d.details->>'desktop_relay_recorded_at') DESC,
    d.storage_order DESC LIMIT 1
) observation ON true
WHERE sp.project_id=$1 AND sp.session_id=$3 AND s.native_installation=$4
  AND s.authorization_generation=$5 AND s.revision=$6 AND i.generation=$5 AND sp.generation=$5
  AND i.principal=s.principal AND i.revoked_at IS NULL AND machine.revoked_at IS NULL
  AND machine.generation=b.machine_generation AND mg.generation=b.machine_grant_generation
  AND mg.revoked_at IS NULL AND sg.revoked_at IS NULL AND w.revoked_at IS NULL
  AND w.revision=b.workspace_revision AND w.binding_scope=b.attestation->>'binding_scope'
  AND b.attestation->'roles' ? 'worker'
  AND s.state IN ('active','connected') AND s.ended_at IS NULL AND sp.status='active'
  AND (
    EXISTS (SELECT FROM checklist.workflow_records link WHERE link.project_id=sp.project_id
      AND link.task_id=t.id AND link.family='task_session' AND link.parent_id=s.id AND link.state='linked'
      AND link.details->>'session_authorization_generation'=$5::bigint::text)
    OR EXISTS (SELECT FROM checklist.attempts a WHERE a.project_id=sp.project_id
      AND a.task_id=t.id AND a.session_id=s.id AND a.authorization_generation=$5)
  )
