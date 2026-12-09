SELECT e.seq, d.recipient_session_id::text, d.message_id::text,
       d.project_id::text AS project, d.recipient_generation AS generation,
       d.details->'recipient_grant' AS grant,
       CASE WHEN w.binding_scope IN ('claude_container','codex_container','gemini_container') THEN
           jsonb_build_object('delivery_id',d.id,'recipient_generation',d.recipient_generation,
               'created_at',to_char(note.created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
               'ticket_key',t.key)
       END AS wake
FROM checklist.events e
JOIN checklist.deliveries d ON d.project_id=e.project_id AND d.id=e.entity_id
JOIN checklist.messages note ON note.project_id=d.project_id AND note.id=d.message_id
LEFT JOIN checklist.tickets t ON t.project_id=d.project_id AND t.id=note.task_id AND NOT t.trashed AND NOT t.purged
JOIN checklist.projects p ON p.id=d.project_id
JOIN checklist.sessions s ON s.id=d.recipient_session_id
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
JOIN checklist.identity_machines m ON m.issuer_id=s.machine_id
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.session_projects sp ON sp.project_id=d.project_id AND sp.session_id=s.id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id AND w.id=sp.workspace_id
JOIN checklist.project_grants worker ON worker.project_id=d.project_id
    AND worker.issuer_id=s.id AND worker.workspace_id=w.id
JOIN checklist.project_grants machine ON machine.project_id=d.project_id AND machine.issuer_id=s.machine_id
WHERE e.seq>$3 AND e.seq<=$4 AND e.kind='message_delivery_queued' AND e.entity_kind='delivery'
  AND d.state='queued' AND d.acknowledged_at IS NULL AND d.external_outcome='never_dispatched'
  AND d.hook_state IS NULL AND NOT p.archived
  AND note.kind='note' AND note.reply_to IS NULL
  AND (note.task_id IS NULL OR t.id IS NOT NULL)
  AND (note.origin='owner_verified' OR (note.origin='agent'
      AND (note.task_id IS NOT NULL OR d.recipient_role='recipient')))
  AND note.created_at BETWEEN statement_timestamp()-interval '1 hour' AND statement_timestamp()+interval '60 seconds'
  AND s.machine_id=$1 AND b.machine_generation=$2 AND b.machine_grant_generation=machine.generation
  AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND s.authorization_generation=d.recipient_generation AND i.generation=s.authorization_generation
  AND i.principal=s.principal AND i.revoked_at IS NULL
  AND s.parent_session_id IS NULL AND s.native_subagent_id IS NULL
  AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
  AND sp.status='active' AND sp.generation=d.recipient_generation
  AND w.project_id=d.project_id AND w.machine_id=s.machine_id
  AND (w.binding_scope = s.provider || '_container'
       OR (s.provider IN ('claude','codex') AND w.binding_scope = s.provider || '_desktop'))
  AND b.attestation->>'binding_scope'=w.binding_scope
  AND s.provider IN ('claude','codex','gemini') AND m.providers ? s.provider AND b.attestation->'roles' ? 'worker'
  AND w.revision=b.workspace_revision AND w.revoked_at IS NULL
  AND worker.revoked_at IS NULL AND machine.revoked_at IS NULL
  AND checklist.capability_allows(worker.capabilities,'session_inbox',true)
  AND d.details->'recipient_grant'->>'project_grant_generation'=worker.generation::text
ORDER BY e.seq LIMIT $5
