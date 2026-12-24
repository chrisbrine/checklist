SELECT EXISTS (
    SELECT 1
    FROM checklist.sessions so
    JOIN checklist.issuer_bindings io ON io.id=so.id
    JOIN checklist.identity_broker_sessions bo ON bo.session_id=so.id
    JOIN checklist.sessions sn ON sn.machine_id=so.machine_id AND sn.id<>so.id
      AND sn.ended_at IS NULL AND sn.state IN ('active','connected')
    JOIN checklist.issuer_bindings inew ON inew.id=sn.id AND inew.revoked_at IS NULL
      AND inew.created_at>io.created_at
    JOIN checklist.identity_broker_sessions bn ON bn.session_id=sn.id
    JOIN checklist.session_projects spn ON spn.project_id=$1 AND spn.session_id=sn.id AND spn.status='active'
    JOIN checklist.project_grants gn ON gn.project_id=$1 AND gn.issuer_id=sn.id AND gn.revoked_at IS NULL
    WHERE so.id=$2 AND so.machine_id IS NOT NULL
      AND so.provider IN ('codex','claude','gemini') AND sn.provider=so.provider
      AND sn.native_subagent_id IS NOT DISTINCT FROM so.native_subagent_id
      AND so.reported_uuid_collision IS NULL AND sn.reported_uuid_collision IS NULL
      AND bo.attestation->>'provider'=so.provider AND bo.attestation->>'native_installation'=so.native_installation
      AND bo.attestation->>'conversation'=so.native_conversation_id AND bo.attestation->>'subagent' IS NOT DISTINCT FROM so.native_subagent_id
      AND bn.attestation->>'provider'=sn.provider AND bn.attestation->>'native_installation'=sn.native_installation
      AND bn.attestation->>'conversation'=sn.native_conversation_id AND bn.attestation->>'subagent' IS NOT DISTINCT FROM sn.native_subagent_id
      AND NULLIF(bo.attestation->>'binding_scope','') IS NOT NULL
      AND bn.attestation->>'binding_scope'=bo.attestation->>'binding_scope'
      AND ((so.native_conversation_id IS NOT NULL AND sn.native_conversation_id=so.native_conversation_id)
        OR (so.reported_conversation_uuid IS NOT NULL AND sn.reported_conversation_uuid=so.reported_conversation_uuid
            AND so.native_subagent_id IS NULL AND sn.native_subagent_id IS NULL
            AND so.parent_session_id IS NULL AND sn.parent_session_id IS NULL))
)
