WITH selected AS MATERIALIZED (
    SELECT e.seq, d.id AS delivery_id, d.recipient_session_id::text, d.message_id::text,
           d.project_id, d.project_id::text AS project, d.message_id AS raw_message_id,
           d.recipient_generation AS generation, d.recipient_role,
           d.details->'recipient_grant' AS grant, d.details->>'label' AS delivery_label,
           checklist.container_scope(bw.binding_scope) AS is_container,
           note.created_at AS note_created_at, note.task_id, note.triage_id, note.epic_id,
           note.author_session_id, note.author_kind, note.origin, note.kind,
           note.requires_action, note.details AS note_details,
           p.name AS project_name, p.key_prefix AS project_key_prefix,
           t.key AS ticket_key, t.title AS ticket_title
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
)
SELECT sel.seq, sel.recipient_session_id, sel.message_id, sel.project, sel.generation, sel.grant,
       CASE WHEN sel.is_container THEN
           jsonb_build_object(
               'delivery_id', sel.delivery_id,
               'recipient_generation', sel.generation,
               'created_at', to_char(sel.note_created_at AT TIME ZONE 'UTC','YYYY-MM-DD"T"HH24:MI:SS.US"Z"'),
               'ticket_key', sel.ticket_key
           )
       END AS wake,
       CASE WHEN sel.is_container THEN
           jsonb_build_object(
               'project_name', sel.project_name,
               'subject_kind', CASE WHEN sel.task_id IS NOT NULL THEN 'ticket'
                                    WHEN sel.triage_id IS NOT NULL THEN 'triage'
                                    WHEN sel.epic_id IS NOT NULL THEN 'epic'
                                    ELSE 'project' END,
               'subject_key', CASE WHEN sel.task_id IS NOT NULL THEN sel.ticket_key
                                   WHEN sel.triage_id IS NOT NULL THEN g.key
                                   WHEN sel.epic_id IS NOT NULL THEN ep.key
                                   ELSE sel.project_key_prefix END,
               'subject_title', CASE WHEN sel.task_id IS NOT NULL THEN sel.ticket_title
                                     WHEN sel.triage_id IS NOT NULL THEN g.name
                                     WHEN sel.epic_id IS NOT NULL THEN ep.name
                                     ELSE sel.project_name END,
               'origin', sel.origin,
               'kind', sel.kind,
               'requires_action', sel.requires_action,
               'protected_notice', sel.note_details->>'protected_notice',
               'has_delivery_notice', sel.note_details ? 'delivery_notice',
               'has_triage_takeover', sel.note_details ? 'from_orchestration_id',
               'author_display', CASE sel.author_kind
                   WHEN 'owner' THEN 'Owner'
                   WHEN 'system' THEN 'Checklist'
                   ELSE COALESCE(
                       NULLIF(left(author_s.details->>'label', 128), ''),
                       NULLIF(left(author_s.details->>'native_conversation_title', 128), ''),
                       NULLIF(left(sel.note_details->>'author_display', 128), ''),
                       CASE WHEN author_s.id IS NOT NULL
                            THEN initcap(left(author_s.provider, 64)) || ' · ' || left(author_s.id, 8) END,
                       'Agent'
                   )
               END,
               'recipient_role', sel.recipient_role,
               'recipient_label', left(sel.delivery_label, 256),
               'body_prefix', msg.body_prefix,
               'body_longer', COALESCE(msg.body_longer, false)
           )
       END AS wake_context
FROM selected sel
LEFT JOIN LATERAL (
    SELECT left(m.body, 2048) AS body_prefix, char_length(m.body) > 2048 AS body_longer
    FROM checklist.messages m
    WHERE sel.is_container AND m.project_id=sel.project_id AND m.id=sel.raw_message_id
) msg ON true
LEFT JOIN LATERAL (
    SELECT g.key, g.name FROM checklist.triages g
    WHERE sel.is_container AND sel.triage_id IS NOT NULL AND g.project_id=sel.project_id AND g.id=sel.triage_id
) g ON true
LEFT JOIN LATERAL (
    SELECT ep.key, ep.name FROM checklist.epics ep
    WHERE sel.is_container AND sel.epic_id IS NOT NULL AND ep.project_id=sel.project_id AND ep.id=sel.epic_id
) ep ON true
LEFT JOIN LATERAL (
    SELECT a.id, a.provider, a.details FROM checklist.sessions a
    WHERE sel.is_container AND sel.author_session_id IS NOT NULL AND a.id=sel.author_session_id
) author_s ON true
ORDER BY sel.seq
