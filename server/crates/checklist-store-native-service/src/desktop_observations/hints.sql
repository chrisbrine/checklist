SELECT e.seq, d.recipient_session_id::text, d.message_id::text,
       d.project_id::text AS project, d.recipient_generation AS generation,
       d.details->'recipient_grant' AS grant,
       CASE WHEN checklist.container_scope(bw.binding_scope) THEN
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
JOIN checklist.issuer_bindings issuer ON issuer.id=s.machine_id AND issuer.kind='machine'
    AND issuer.generation=b.machine_generation AND issuer.revoked_at IS NULL
JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=issuer.id
    AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL AND bw.binding_scope=b.attestation->>'binding_scope'
JOIN checklist.project_grants pg_primary ON pg_primary.project_id=bw.project_id
    AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
JOIN checklist.project_grants mg_primary ON mg_primary.project_id=bw.project_id AND mg_primary.issuer_id=issuer.id
    AND mg_primary.generation=b.machine_grant_generation AND mg_primary.revoked_at IS NULL
    AND (mg_primary.workspace_id IS NULL OR mg_primary.workspace_id=bw.id)
JOIN checklist.project_grants worker ON worker.project_id=d.project_id AND worker.issuer_id=s.id
    AND worker.workspace_id IS NOT DISTINCT FROM sp.workspace_id AND worker.revoked_at IS NULL
JOIN checklist.project_grants machine ON machine.project_id=d.project_id AND machine.issuer_id=issuer.id
    AND machine.revoked_at IS NULL
LEFT JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.project_id=d.project_id
    AND w.machine_id=issuer.id AND w.binding_scope=bw.binding_scope AND w.revoked_at IS NULL
    AND (w.id=bw.id OR checklist.container_scope(bw.binding_scope))
    AND (machine.workspace_id IS NULL OR machine.workspace_id=w.id)
WHERE e.seq>$3 AND e.seq<=$4 AND e.kind='message_delivery_queued' AND e.entity_kind='delivery'
  AND d.state='queued' AND d.acknowledged_at IS NULL AND d.external_outcome='never_dispatched'
  AND d.hook_state IS NULL AND NOT p.archived
  AND note.kind='note' AND note.reply_to IS NULL
  AND (note.task_id IS NULL OR t.id IS NOT NULL)
  AND (note.origin='owner_verified' OR (note.origin='agent'
      AND (note.task_id IS NOT NULL OR d.recipient_role='recipient')))
  AND note.created_at BETWEEN statement_timestamp()-interval '1 hour' AND statement_timestamp()+interval '60 seconds'
  AND s.machine_id=$1 AND b.machine_generation=$2
  AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND s.authorization_generation=d.recipient_generation AND i.generation=s.authorization_generation
  AND i.principal=s.principal AND i.revoked_at IS NULL
  AND s.parent_session_id IS NULL AND s.native_subagent_id IS NULL
  AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
  AND sp.status='active' AND sp.generation=d.recipient_generation
  AND (w.id IS NOT NULL OR (sp.workspace_id IS NULL AND machine.workspace_id IS NULL
       AND m.all_projects AND checklist.container_scope(bw.binding_scope)))
  AND (bw.binding_scope = s.provider || '_container'
       OR (s.provider IN ('claude','codex') AND bw.binding_scope = s.provider || '_desktop'))
  AND s.provider IN ('claude','codex','gemini') AND m.providers ? s.provider AND b.attestation->'roles' ? 'worker'
  AND checklist.capability_allows(worker.capabilities,'session_inbox',true)
  AND d.details->'recipient_grant'->>'project_grant_generation'=worker.generation::text
ORDER BY e.seq LIMIT $5
