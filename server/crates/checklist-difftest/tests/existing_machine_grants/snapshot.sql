SELECT jsonb_build_object(
    'identity',jsonb_build_object(
        'machine',m.id,'issuer_revision',m.generation,'session',s.id,
        'session_revision',s.authorization_generation,'session_state',s.state,
        'attestation',b.attestation,'workspace',w.id,'workspace_revision',w.revision,
        'workspace_permission',w.permission,
        'agent_projects',(SELECT jsonb_agg(project_id ORDER BY project_id)
            FROM checklist.project_grants WHERE issuer_id=s.id AND revoked_at IS NULL),
        'machine_projects',(SELECT jsonb_agg(project_id ORDER BY project_id)
            FROM checklist.project_grants WHERE issuer_id=m.id AND revoked_at IS NULL)
    ),
    'effective',b.owner_capabilities,
    'machine_capabilities',mg.capabilities,
    'workspace_capabilities',wc.capabilities,
    'agent_capabilities',ag.capabilities,
    'project_generation',mg.generation,
    'broker_grant_generation',b.machine_grant_generation,
    'agent_generation',ag.generation
)
FROM checklist.sessions s
JOIN checklist.issuer_bindings m ON m.id=s.machine_id
JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.workspace_grants w ON w.id=b.workspace_id
JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
JOIN checklist.project_grants mg ON mg.issuer_id=m.id AND mg.project_id=w.project_id
JOIN checklist.project_grants ag ON ag.issuer_id=s.id AND ag.project_id=w.project_id
WHERE s.id=$1 AND m.id=$2 AND w.project_id=$3
