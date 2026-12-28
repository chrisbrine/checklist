-- A reassociation that simply repeats a name is not a rename. On a
-- timestamp tie default to reported, never promote an uncertain name.
WITH RECURSIVE latest_name AS (
    SELECT DISTINCT ON (computer_id) computer_id, name, by_owner
    FROM (
        SELECT computer_id, name, created_at, true AS by_owner
        FROM checklist.roster_host_history
        UNION ALL
        SELECT computer_id, name, created_at, false
        FROM checklist.roster_machine_host_history
        WHERE previous_name IS DISTINCT FROM name
    ) changes
    ORDER BY computer_id, created_at DESC, by_owner
), live_sessions AS MATERIALIZED (
    SELECT r.project_id,
           s.id AS session_id,
           s.principal,
           s.authorization_generation,
           display.computer_id,
           CASE
               WHEN m_ib.id IS NULL THEN 'Unknown computer'
               WHEN h.computer_id IS NOT NULL THEN h.name
               ELSE COALESCE(NULLIF(left(m_ib.display_label, 128), ''), 'Computer')
           END AS computer_label,
           CASE
               WHEN m_ib.id IS NULL THEN 'unknown'
               WHEN provenance.by_owner AND provenance.name = h.name THEN 'verified'
               WHEN h.computer_id IS NOT NULL THEN 'reported'
               WHEN NULLIF(btrim(m_ib.display_label), '') IS NOT NULL THEN 'verified'
               ELSE 'unknown'
           END AS name_source,
           CASE WHEN m_ib.id IS NOT NULL THEN h.platform END AS platform,
           CASE
               WHEN b.session_id IS NULL OR m_ib.id IS NULL THEN NULL
               WHEN b.attestation->>'binding_scope' IN ('claude_container', 'codex_container', 'gemini_container') THEN 'container'
               WHEN b.attestation ? 'binding_scope' THEN 'host'
           END AS environment,
           CASE WHEN m_ib.id IS NOT NULL AND m_ib.generation = b.machine_generation
                THEN s.last_seen END AS verified_seen,
           COALESCE(
               NULLIF(left(s.details->>'label', 128), ''),
               NULLIF(left(s.details->>'native_conversation_title', 128), ''),
               initcap(left(s.provider, 64)) || ' · ' || left(s.id, 8)
           ) AS label,
           left(s.provider, 64) AS provider,
           COALESCE(NULLIF(left(s.details->>'role', 64), ''), 'worker') AS role,
           CASE
               WHEN sr.statement IS NOT NULL AND NULLIF(left(sr.statement->>'role', 64), '') IS NOT NULL THEN
                   jsonb_strip_nulls(jsonb_build_object(
                       'role', left(sr.statement->>'role', 64),
                       'note', NULLIF(left(sr.statement->>'note', 256), ''),
                       'stated_at', NULLIF(left(sr.statement->>'stated_at', 64), '')
                   ))
           END AS stated_role,
           (
               r.is_current
               AND s.state IN ('active', 'connected', 'current')
               AND s.ended_at IS NULL
               AND COALESCE(sp.status = 'active', false)
               AND issuer.id IS NOT NULL
               AND issuer.revoked_at IS NULL
               AND issuer.generation = s.authorization_generation
           ) AS is_live,
           CASE
               WHEN issuer.revoked_at IS NOT NULL THEN 'revoked'
               WHEN (
                   r.is_current
                   AND s.state IN ('active', 'connected', 'current')
                   AND s.ended_at IS NULL
                   AND COALESCE(sp.status = 'active', false)
                   AND issuer.id IS NOT NULL
                   AND issuer.generation = s.authorization_generation
               ) THEN 'current'
               WHEN s.state IN ('active', 'connected', 'current') THEN 'ended'
               ELSE left(s.state, 64)
           END AS lifecycle
    FROM checklist.agents_roster_sessions r
    JOIN checklist.sessions s ON s.id = r.session_id
    LEFT JOIN checklist.session_projects sp
      ON sp.project_id = r.project_id AND sp.session_id = r.session_id
    LEFT JOIN checklist.issuer_bindings issuer
      ON issuer.id = s.id AND issuer.kind = 'agent_session'
    LEFT JOIN checklist.roster_session_roles sr ON sr.session_id = s.id
    LEFT JOIN checklist.identity_broker_sessions b ON b.session_id = s.id
    LEFT JOIN checklist.identity_machines machine
      ON machine.issuer_id = s.machine_id AND b.session_id IS NOT NULL
    LEFT JOIN checklist.issuer_bindings m_ib
      ON m_ib.id = machine.issuer_id AND m_ib.kind = 'machine'
     AND m_ib.revoked_at IS NULL AND m_ib.id <> 'unknown'
    LEFT JOIN checklist.roster_physical_hosts h
      ON h.computer_id = machine.physical_host_id AND m_ib.id IS NOT NULL
    LEFT JOIN latest_name provenance ON provenance.computer_id = h.computer_id
    -- One display-only selector per physical computer. Keep pre-host
    -- enrollments distinct without exposing their issuer as a selector.
    CROSS JOIN LATERAL (
        SELECT COALESCE(encode(sha256(convert_to(
            COALESCE('checklist:people:host:' || h.computer_id,
                     'checklist:people:legacy:' || m_ib.id), 'UTF8'
        )), 'hex'), 'unknown') AS computer_id
    ) display
