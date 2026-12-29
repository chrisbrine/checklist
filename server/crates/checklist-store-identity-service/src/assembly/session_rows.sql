WITH task_candidates AS (
  SELECT link.parent_id AS session_id
  FROM checklist.workflow_records link
  WHERE $2::text IS NOT NULL AND link.project_id = $1 AND link.task_id = $2
    AND link.family = 'task_session' AND link.state = 'linked'
  UNION
  SELECT a.session_id
  FROM checklist.attempts a
  WHERE $2::text IS NOT NULL AND a.project_id = $1 AND a.task_id = $2
),
page AS MATERIALIZED (
  (
    SELECT sp.project_id, sp.status, sp.generation, sp.workspace_id,
           s.id, s.revision, s.details, s.provider, s.last_seen, s.authorization_generation,
           s.state, s.ended_at, s.native_installation, s.native_conversation_id,
           s.native_subagent_id, s.parent_session_id, s.machine_id, s.principal
    FROM checklist.session_projects sp
    JOIN checklist.sessions s ON s.id = sp.session_id
    WHERE $2::text IS NULL AND sp.project_id = $1 AND ($4 OR s.ended_at IS NULL)
      AND ($5::text IS NULL OR sp.session_id > $5)
    ORDER BY sp.session_id
    LIMIT $6
  )
  UNION ALL
  (
    SELECT sp.project_id, sp.status, sp.generation, sp.workspace_id,
           s.id, s.revision, s.details, s.provider, s.last_seen, s.authorization_generation,
           s.state, s.ended_at, s.native_installation, s.native_conversation_id,
           s.native_subagent_id, s.parent_session_id, s.machine_id, s.principal
    FROM task_candidates tc
    JOIN checklist.session_projects sp ON sp.project_id = $1 AND sp.session_id = tc.session_id
    JOIN checklist.sessions s ON s.id = sp.session_id
    WHERE $2::text IS NOT NULL AND ($4 OR s.ended_at IS NULL)
      AND ($5::text IS NULL OR sp.session_id > $5)
      AND (
        EXISTS (
          SELECT FROM checklist.workflow_records link
          WHERE link.project_id = sp.project_id AND link.task_id = $2
            AND link.family = 'task_session' AND link.parent_id = s.id
            AND link.state = 'linked' AND (
              sp.status = 'active' AND s.state = 'active' AND s.ended_at IS NULL
                AND sp.generation = s.authorization_generation
                AND link.details->>'session_authorization_generation' = s.authorization_generation::text
              OR $3 AND sp.status = 'owner_disconnected'
                AND link.details->>'session_authorization_generation' = s.details->>'owner_disconnect_generation'
            )
        ) OR EXISTS (
          SELECT FROM checklist.attempts a
          WHERE a.project_id = sp.project_id AND a.task_id = $2 AND a.session_id = s.id
            AND (a.authorization_generation = s.authorization_generation
              OR $3 AND sp.status = 'owner_disconnected'
                AND a.authorization_generation::text = s.details->>'owner_disconnect_generation')
        )
      )
    ORDER BY sp.session_id
    LIMIT $6
  )
)
SELECT jsonb_strip_nulls(jsonb_build_object(
  'id', s.id, 'project_id', s.project_id, 'revision', s.revision, 'label', s.details->>'label',
  'provider', s.provider, 'last_seen', s.last_seen,
  'authorization_generation', s.authorization_generation::text,
  'state', CASE WHEN $3 AND s.status = 'owner_disconnected'
    THEN CASE WHEN s.state = 'fenced' THEN 'revoked' WHEN s.state = 'active' THEN 'reconnect_pending' ELSE s.state END
    ELSE s.state END,
  'role', CASE WHEN control.allowed THEN 'worker' END,
  'installation', CASE WHEN control.allowed THEN s.native_installation END,
  'owner_revoked', CASE WHEN control.allowed AND s.status = 'owner_disconnected'
    THEN s.details->'owner_revoked' END,
  'owner_reconnect_allowed', CASE WHEN control.allowed AND s.status = 'owner_disconnected'
    THEN s.details->'owner_reconnect_allowed' END
))
FROM page s
LEFT JOIN LATERAL (
  SELECT $3 AND $2::text IS NOT NULL AND EXISTS (
    SELECT FROM checklist.identity_broker_sessions b
    JOIN checklist.issuer_bindings i ON i.id = b.session_id AND i.kind = 'agent_session'
    JOIN checklist.issuer_bindings m ON m.id = s.machine_id AND m.kind = 'machine'
    JOIN checklist.project_grants sg ON sg.issuer_id = s.id AND sg.project_id = s.project_id
    JOIN checklist.project_grants mg ON mg.issuer_id = m.id AND mg.project_id = s.project_id
    JOIN checklist.workspace_grants w ON w.id = s.workspace_id AND w.id = sg.workspace_id
      AND w.id = b.workspace_id AND w.machine_id = m.id AND w.project_id = s.project_id
    WHERE b.session_id = s.id AND i.principal = s.principal AND i.generation = s.authorization_generation
      AND s.generation = s.authorization_generation AND s.provider IN ('codex', 'claude', 'gemini')
      AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
      AND s.native_subagent_id IS NULL AND s.parent_session_id IS NULL
      AND i.revoked_at IS NULL AND m.revoked_at IS NULL AND sg.revoked_at IS NULL AND mg.revoked_at IS NULL
      AND w.revoked_at IS NULL AND b.attestation->'roles' ? 'worker'
      AND b.workspace_revision = w.revision AND b.machine_generation = m.generation
      AND b.machine_grant_generation = mg.generation AND w.binding_scope = b.attestation->>'binding_scope'
      AND (s.status = 'active' AND s.state IN ('active', 'connected') AND s.ended_at IS NULL
        OR s.status = 'owner_disconnected' AND s.state IN ('fenced', 'active'))
  ) AS allowed
) control ON true
ORDER BY s.id
