SELECT triage_id, key, name, expected_revision, orchestration_id, earlier_session_id, is_earlier
FROM (
    SELECT t.id::text AS triage_id, t.key, t.name, t.revision::bigint AS expected_revision,
           o.id::text AS orchestration_id, o.session_id::text AS earlier_session_id,
           false AS is_earlier, o.started_at, o.id AS orch_id
    FROM checklist.triage_orchestrations o
    JOIN checklist.triages t ON (t.project_id, t.id) = (o.project_id, o.triage_id)
    WHERE o.project_id = $1 AND o.session_id = $2 AND o.ended_at IS NULL AND o.state = 'active' AND NOT t.archived
    UNION ALL
    SELECT t.id::text AS triage_id, t.key, t.name, t.revision::bigint AS expected_revision,
           o.id::text AS orchestration_id, o.session_id::text AS earlier_session_id,
           true AS is_earlier, o.started_at, o.id AS orch_id
    FROM checklist.sessions sn
    JOIN checklist.issuer_bindings inew ON inew.id=sn.id AND inew.revoked_at IS NULL
    JOIN checklist.identity_broker_sessions bn ON bn.session_id=sn.id
    JOIN checklist.triage_orchestrations o ON o.project_id=$1 AND o.ended_at IS NULL AND o.state='active' AND o.session_id<>sn.id
    JOIN checklist.triages t ON (t.project_id,t.id)=(o.project_id,o.triage_id) AND NOT t.archived
    JOIN checklist.sessions so ON so.id=o.session_id
    JOIN checklist.issuer_bindings io ON io.id=so.id AND inew.created_at>io.created_at
    JOIN checklist.identity_broker_sessions bo ON bo.session_id=so.id
    WHERE $3 AND sn.id=$2 AND sn.machine_id IS NOT NULL AND sn.ended_at IS NULL AND sn.state IN ('active','connected')
      AND so.machine_id=sn.machine_id AND sn.provider IN ('codex','claude','gemini') AND so.provider=sn.provider AND so.native_subagent_id IS NOT DISTINCT FROM sn.native_subagent_id AND sn.reported_uuid_collision IS NULL AND so.reported_uuid_collision IS NULL
      AND bn.attestation->>'provider'=sn.provider AND bn.attestation->>'native_installation'=sn.native_installation AND bn.attestation->>'conversation'=sn.native_conversation_id AND bn.attestation->>'subagent' IS NOT DISTINCT FROM sn.native_subagent_id AND bo.attestation->>'provider'=so.provider AND bo.attestation->>'native_installation'=so.native_installation AND bo.attestation->>'conversation'=so.native_conversation_id AND bo.attestation->>'subagent' IS NOT DISTINCT FROM so.native_subagent_id AND NULLIF(bn.attestation->>'binding_scope','') IS NOT NULL AND bo.attestation->>'binding_scope'=bn.attestation->>'binding_scope'
      AND ((sn.native_conversation_id IS NOT NULL AND so.native_conversation_id=sn.native_conversation_id) OR (sn.reported_conversation_uuid IS NOT NULL AND so.reported_conversation_uuid=sn.reported_conversation_uuid AND sn.native_subagent_id IS NULL AND so.native_subagent_id IS NULL AND sn.parent_session_id IS NULL AND so.parent_session_id IS NULL))
) matched
ORDER BY is_earlier ASC, started_at DESC NULLS LAST, orch_id DESC
LIMIT 1
