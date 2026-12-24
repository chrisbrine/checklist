SELECT DISTINCT ON (o.triage_id) o.triage_id::text,
    (o.details - 'execution_domain_digest'::text) || jsonb_strip_nulls(jsonb_build_object(
        'id',o.id,'session_id',o.session_id,'revision',o.revision,'started_at',o.started_at,
        'finished_at',o.ended_at,'previous_orchestration_id',o.prior_id,'state',o.state,
        'binding_generation',COALESCE((o.details->>'binding_generation')::bigint,o.authorization_generation::bigint),
        'authorization_generation',o.authorization_generation::bigint,
        'session_current_authorization_generation',s.authorization_generation::bigint,
        'session_authorization_generation',COALESCE(o.details->>'binding_generation',o.authorization_generation::text),
        'provider',s.provider,
        'superseded_by_newer_session',CASE WHEN sup.superseded THEN true END)),
    COALESCE(o.ended_at IS NULL AND o.state='active' AND NOT sup.superseded
        AND s.state IN ('active','connected') AND s.ended_at IS NULL
        AND s.authorization_generation=o.authorization_generation AND sp.status='active'
        AND COALESCE(o.details->'binding_generation',to_jsonb(o.authorization_generation))=to_jsonb(o.authorization_generation)
        AND g.revoked_at IS NULL AND g.issuer_id IS NOT NULL,false)
FROM checklist.triage_orchestrations o JOIN checklist.sessions s ON s.id=o.session_id
LEFT JOIN checklist.session_projects sp ON sp.project_id=o.project_id AND sp.session_id=o.session_id
LEFT JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=o.session_id
CROSS JOIN LATERAL (
    SELECT o.ended_at IS NULL AND o.state='active' AND s.machine_id IS NOT NULL AND EXISTS (
        SELECT 1 FROM checklist.sessions sn
        JOIN checklist.issuer_bindings io ON io.id=s.id JOIN checklist.issuer_bindings inew ON inew.id=sn.id AND inew.revoked_at IS NULL AND inew.created_at>io.created_at
        JOIN checklist.identity_broker_sessions bo ON bo.session_id=s.id JOIN checklist.identity_broker_sessions bn ON bn.session_id=sn.id
        JOIN checklist.session_projects spn ON spn.project_id=o.project_id AND spn.session_id=sn.id AND spn.status='active'
        JOIN checklist.project_grants gn ON gn.project_id=o.project_id AND gn.issuer_id=sn.id AND gn.revoked_at IS NULL
        WHERE sn.machine_id=s.machine_id AND sn.id<>s.id AND sn.ended_at IS NULL AND sn.state IN ('active','connected') AND s.provider IN ('codex','claude','gemini') AND sn.provider=s.provider AND sn.native_subagent_id IS NOT DISTINCT FROM s.native_subagent_id AND s.reported_uuid_collision IS NULL AND sn.reported_uuid_collision IS NULL
          AND bo.attestation->>'provider'=s.provider AND bo.attestation->>'native_installation'=s.native_installation AND bo.attestation->>'conversation'=s.native_conversation_id AND bo.attestation->>'subagent' IS NOT DISTINCT FROM s.native_subagent_id AND bn.attestation->>'provider'=sn.provider AND bn.attestation->>'native_installation'=sn.native_installation AND bn.attestation->>'conversation'=sn.native_conversation_id AND bn.attestation->>'subagent' IS NOT DISTINCT FROM sn.native_subagent_id AND NULLIF(bo.attestation->>'binding_scope','') IS NOT NULL AND bn.attestation->>'binding_scope'=bo.attestation->>'binding_scope'
          AND ((s.native_conversation_id IS NOT NULL AND sn.native_conversation_id=s.native_conversation_id) OR (s.reported_conversation_uuid IS NOT NULL AND sn.reported_conversation_uuid=s.reported_conversation_uuid AND s.native_subagent_id IS NULL AND sn.native_subagent_id IS NULL AND s.parent_session_id IS NULL AND sn.parent_session_id IS NULL))
    ) AS superseded OFFSET 0
) sup
WHERE o.project_id=$1 AND o.triage_id=ANY($2::text[])
ORDER BY o.triage_id,(o.ended_at IS NULL) DESC,o.started_at DESC,o.id DESC
