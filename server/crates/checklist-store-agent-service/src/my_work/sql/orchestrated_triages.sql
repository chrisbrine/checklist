SELECT q.held_by_earlier_session, q.name, q.triage_id,
  jsonb_strip_nulls(jsonb_build_object(
    'project_id', q.project_id,
    'triage_id', q.triage_id,
    'key', q.key,
    'name', q.name,
    'revision', q.revision,
    'member_count', q.members,
    'progress', q.progress,
    'kind', CASE WHEN q.held_by_earlier_session THEN 'earlier_session_triage' END,
    'recovery_required', q.recovery_required,
    'held_by_earlier_session', CASE WHEN q.held_by_earlier_session THEN true END,
    'earlier_session_id', CASE WHEN q.held_by_earlier_session THEN q.earlier_session_id END,
    'orchestration_id', CASE WHEN q.held_by_earlier_session THEN q.orchestration_id END,
    'orchestration_connection', CASE
        WHEN q.held_by_earlier_session THEN 'earlier_session'
        WHEN q.superseded_by_newer_session THEN 'recovery_required'
    END,
    'superseded_by_newer_session', CASE WHEN q.superseded_by_newer_session THEN true END,
    'responsible_role', 'coordinator',
    'reason', CASE
        WHEN q.held_by_earlier_session THEN
            'This verified conversation still holds active Triage ' || q.key || ' under earlier session ' || q.earlier_session_id || '; explicit takeover required.'
        WHEN q.superseded_by_newer_session THEN
            'A newer live session of this verified conversation exists; take over the Triage from that newer session.'
        WHEN q.recovery_required THEN
            'Orchestration authorization generation changed; explicit resume required.'
        ELSE
            'Active Triage orchestrated by your session.'
    END,
    'takeover_command', CASE WHEN q.held_by_earlier_session THEN
        jsonb_build_object('method', 'triage_orchestrate', 'arguments', jsonb_build_object(
            'project_id', q.project_id, 'triage_id', q.triage_id, 'action', 'takeover',
            'expected_revision', q.revision,
            'reason', 'Same verified native conversation continuing Triage ' || q.key || ' from earlier session ' || q.earlier_session_id))
    END,
    'next_action', CASE
        WHEN q.held_by_earlier_session THEN
            jsonb_build_object('tool', 'triage_orchestrate', 'kind', 'command', 'arguments', jsonb_build_object(
                'project_id', q.project_id, 'triage_id', q.triage_id, 'action', 'takeover',
                'expected_revision', q.revision,
                'reason', 'Same verified native conversation continuing Triage ' || q.key || ' from earlier session ' || q.earlier_session_id))
        WHEN q.recovery_required AND NOT q.superseded_by_newer_session THEN
            jsonb_build_object('tool', 'triage_orchestrate', 'kind', 'command', 'arguments', jsonb_build_object(
                'project_id', q.project_id, 'triage_id', q.triage_id, 'action', 'resume',
                'expected_revision', q.revision,
                'reason', 'Resume orchestration after session authorization generation changed'))
        ELSE
            jsonb_build_object('tool', 'triage_list', 'kind', 'read', 'arguments', jsonb_build_object(
                'project_id', q.project_id, 'triage_id', q.triage_id, 'detail_level', 'full'))
    END
  )) AS item
FROM (
    SELECT * FROM (
        SELECT o.project_id::text AS project_id, g.id::text AS triage_id, g.key, g.name,
               g.revision::bigint AS revision, COALESCE(o.details->>'progress', '') AS progress,
               o.id::text AS orchestration_id, o.session_id::text AS earlier_session_id,
               false AS held_by_earlier_session, sup.superseded AS superseded_by_newer_session,
               (o.authorization_generation::bigint <> $4
                OR COALESCE((o.details->>'binding_generation')::bigint, o.authorization_generation::bigint) <> $4
                OR o.state <> 'active' OR sup.superseded) AS recovery_required,
               (SELECT count(*) FROM checklist.triage_memberships m
                WHERE m.project_id = g.project_id AND m.triage_id = g.id AND m.exited_at IS NULL) AS members
        FROM checklist.triage_orchestrations o
        JOIN checklist.triages g ON g.project_id = o.project_id AND g.id = o.triage_id
        JOIN checklist.sessions s ON s.id = o.session_id
        CROSS JOIN LATERAL (
            SELECT o.state = 'active' AND s.machine_id IS NOT NULL AND EXISTS (
                SELECT 1 FROM checklist.sessions sn
                JOIN checklist.issuer_bindings io ON io.id = s.id
                JOIN checklist.issuer_bindings inew ON inew.id = sn.id AND inew.revoked_at IS NULL AND inew.created_at > io.created_at
                JOIN checklist.identity_broker_sessions bo ON bo.session_id = s.id
                JOIN checklist.identity_broker_sessions bn ON bn.session_id = sn.id
                JOIN checklist.session_projects spn ON spn.project_id = o.project_id AND spn.session_id = sn.id AND spn.status = 'active'
                JOIN checklist.project_grants gn ON gn.project_id = o.project_id AND gn.issuer_id = sn.id AND gn.revoked_at IS NULL
                WHERE sn.machine_id = s.machine_id AND sn.id <> s.id AND sn.ended_at IS NULL AND sn.state IN ('active', 'connected')
                  AND s.provider IN ('codex', 'claude', 'gemini') AND sn.provider = s.provider AND sn.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id
                  AND s.reported_uuid_collision IS NULL AND sn.reported_uuid_collision IS NULL
                  AND bo.attestation->>'provider' = s.provider AND bo.attestation->>'native_installation' = s.native_installation AND bo.attestation->>'conversation' = s.native_conversation_id AND bo.attestation->>'subagent' IS NOT DISTINCT FROM s.native_subagent_id
                  AND bn.attestation->>'provider' = sn.provider AND bn.attestation->>'native_installation' = sn.native_installation AND bn.attestation->>'conversation' = sn.native_conversation_id AND bn.attestation->>'subagent' IS NOT DISTINCT FROM sn.native_subagent_id
                  AND NULLIF(bo.attestation->>'binding_scope', '') IS NOT NULL AND bn.attestation->>'binding_scope' = bo.attestation->>'binding_scope'
                  AND ((s.native_conversation_id IS NOT NULL AND sn.native_conversation_id = s.native_conversation_id)
                    OR (s.reported_conversation_uuid IS NOT NULL AND sn.reported_conversation_uuid = s.reported_conversation_uuid AND s.native_subagent_id IS NULL AND sn.native_subagent_id IS NULL AND s.parent_session_id IS NULL AND sn.parent_session_id IS NULL))
            ) AS superseded
            OFFSET 0
        ) sup
        WHERE o.project_id = ANY($1::text[]) AND o.session_id = $2 AND o.ended_at IS NULL AND NOT g.archived
        UNION ALL
        SELECT o.project_id::text AS project_id, g.id::text AS triage_id, g.key, g.name,
               g.revision::bigint AS revision, COALESCE(o.details->>'progress', '') AS progress,
               o.id::text AS orchestration_id, o.session_id::text AS earlier_session_id,
               true AS held_by_earlier_session, false AS superseded_by_newer_session,
               true AS recovery_required,
               (SELECT count(*) FROM checklist.triage_memberships m
                WHERE m.project_id = g.project_id AND m.triage_id = g.id AND m.exited_at IS NULL) AS members
        FROM checklist.sessions sn
        JOIN checklist.issuer_bindings inew ON inew.id = sn.id AND inew.revoked_at IS NULL
        JOIN checklist.identity_broker_sessions bn ON bn.session_id = sn.id
        JOIN checklist.triage_orchestrations o ON o.project_id = ANY($1::text[]) AND o.ended_at IS NULL AND o.state = 'active' AND o.session_id <> sn.id
        JOIN checklist.triages g ON g.project_id = o.project_id AND g.id = o.triage_id AND NOT g.archived
        JOIN checklist.sessions so ON so.id = o.session_id
        JOIN checklist.issuer_bindings io ON io.id = so.id AND inew.created_at > io.created_at
        JOIN checklist.identity_broker_sessions bo ON bo.session_id = so.id
        WHERE sn.id = $2 AND sn.machine_id IS NOT NULL AND sn.ended_at IS NULL AND sn.state IN ('active', 'connected')
          AND so.machine_id = sn.machine_id AND sn.provider IN ('codex', 'claude', 'gemini') AND so.provider = sn.provider AND so.native_subagent_id IS NOT DISTINCT FROM sn.native_subagent_id
          AND sn.reported_uuid_collision IS NULL AND so.reported_uuid_collision IS NULL
          AND bn.attestation->>'provider' = sn.provider AND bn.attestation->>'native_installation' = sn.native_installation AND bn.attestation->>'conversation' = sn.native_conversation_id AND bn.attestation->>'subagent' IS NOT DISTINCT FROM sn.native_subagent_id
          AND bo.attestation->>'provider' = so.provider AND bo.attestation->>'native_installation' = so.native_installation AND bo.attestation->>'conversation' = so.native_conversation_id AND bo.attestation->>'subagent' IS NOT DISTINCT FROM so.native_subagent_id
          AND NULLIF(bn.attestation->>'binding_scope', '') IS NOT NULL AND bo.attestation->>'binding_scope' = bn.attestation->>'binding_scope'
          AND ((sn.native_conversation_id IS NOT NULL AND so.native_conversation_id = sn.native_conversation_id)
            OR (sn.reported_conversation_uuid IS NOT NULL AND so.reported_conversation_uuid = sn.reported_conversation_uuid AND sn.native_subagent_id IS NULL AND so.native_subagent_id IS NULL AND sn.parent_session_id IS NULL AND so.parent_session_id IS NULL))
    ) combined
    WHERE ($5::boolean IS NULL
           OR combined.held_by_earlier_session < $5
           OR (combined.held_by_earlier_session = $5 AND (combined.name, combined.triage_id) > ($6, $7)))
    ORDER BY combined.held_by_earlier_session DESC, combined.name, combined.triage_id
    LIMIT $3
) q
