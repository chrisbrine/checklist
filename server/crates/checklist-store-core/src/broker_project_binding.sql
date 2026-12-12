JOIN checklist.identity_broker_sessions b ON b.session_id=s.id
JOIN checklist.session_projects sp ON sp.session_id=s.id AND sp.project_id=$1
JOIN checklist.project_grants g ON g.issuer_id=s.id AND g.project_id=sp.project_id
JOIN checklist.issuer_bindings machine ON machine.id=s.machine_id AND machine.kind='machine'
JOIN checklist.identity_machines im ON im.issuer_id=machine.id AND im.providers ? s.provider
JOIN checklist.workspace_grants bw ON bw.id=b.workspace_id AND bw.machine_id=machine.id
    AND bw.revision=b.workspace_revision AND bw.revoked_at IS NULL
    AND bw.binding_scope=b.attestation->>'binding_scope'
JOIN checklist.identity_workspace_capabilities bwc ON bwc.workspace_id=bw.id
JOIN checklist.project_grants pg_primary ON pg_primary.project_id=bw.project_id
    AND pg_primary.issuer_id=s.id AND pg_primary.workspace_id=bw.id AND pg_primary.revoked_at IS NULL
JOIN checklist.project_grants mg_primary ON mg_primary.project_id=bw.project_id
    AND mg_primary.issuer_id=machine.id AND mg_primary.generation=b.machine_grant_generation
    AND mg_primary.revoked_at IS NULL AND (mg_primary.workspace_id IS NULL OR mg_primary.workspace_id=bw.id)
JOIN checklist.project_grants mg ON mg.project_id=sp.project_id AND mg.issuer_id=machine.id
    AND mg.revoked_at IS NULL
JOIN checklist.projects p ON p.id=sp.project_id
LEFT JOIN checklist.workspace_grants w ON w.id=sp.workspace_id AND w.id=g.workspace_id
    AND w.project_id=sp.project_id AND w.machine_id=machine.id AND w.binding_scope=bw.binding_scope
    AND w.revoked_at IS NULL AND (w.id=bw.id OR checklist.container_scope(bw.binding_scope))
    AND (mg.workspace_id IS NULL OR mg.workspace_id=w.id)
LEFT JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id=w.id
