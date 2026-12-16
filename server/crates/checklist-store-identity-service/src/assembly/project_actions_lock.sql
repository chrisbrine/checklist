-- Lock the target project's grant rows in the canonical m -> w -> wc -> g order
-- while projecting the exact broker_project_access($1, $2) columns in one query.
SELECT g.project_id::text AS project,
       g.generation::bigint,
       w.permission,
       b.attestation->'roles' AS roles,
       b.attestation->'capabilities' AS attested,
       b.owner_capabilities,
       g.capabilities AS agent,
       wc.capabilities AS workspace,
       m.capabilities AS machine
FROM checklist.identity_broker_sessions b
JOIN checklist.sessions s ON s.id = b.session_id
JOIN checklist.issuer_bindings caller
  ON caller.id = s.id AND caller.generation = s.authorization_generation
 AND caller.principal = s.principal
JOIN checklist.workspace_grants bw
  ON bw.id = b.workspace_id AND bw.machine_id = s.machine_id
JOIN checklist.issuer_bindings machine ON machine.id = s.machine_id
JOIN checklist.identity_machines im ON im.issuer_id = machine.id
JOIN checklist.project_grants mg
  ON mg.issuer_id = machine.id AND mg.project_id = bw.project_id
JOIN checklist.project_grants pg_primary
  ON pg_primary.issuer_id = s.id AND pg_primary.project_id = bw.project_id
JOIN checklist.project_grants g
  ON g.issuer_id = s.id AND g.project_id = $2
JOIN checklist.workspace_grants w
  ON w.id = COALESCE(g.workspace_id, b.workspace_id)
 AND w.machine_id = s.machine_id AND w.binding_scope = bw.binding_scope
 AND w.revoked_at IS NULL
JOIN checklist.identity_workspace_capabilities wc ON wc.workspace_id = w.id
JOIN checklist.project_grants m
  ON m.issuer_id = s.machine_id AND m.project_id = g.project_id
 AND m.revoked_at IS NULL AND (m.workspace_id IS NULL OR m.workspace_id = w.id)
WHERE s.id = $1 AND s.state = 'active' AND s.ended_at IS NULL
  AND caller.kind = 'agent_session' AND caller.revoked_at IS NULL
  AND bw.revision = b.workspace_revision AND bw.revoked_at IS NULL
  AND b.attestation->>'workspace_id' = bw.id
  AND b.attestation->>'root_ref' = bw.root_ref
  AND b.attestation->>'root_fingerprint' = encode(bw.root_fingerprint, 'hex')
  AND b.attestation->>'binding_scope' = bw.binding_scope
  AND im.providers ? (b.attestation->>'provider')
  AND machine.kind = 'machine' AND machine.revoked_at IS NULL
  AND machine.generation = b.machine_generation
  AND mg.generation = b.machine_grant_generation AND mg.revoked_at IS NULL
  AND (mg.workspace_id IS NULL OR mg.workspace_id = bw.id)
  AND pg_primary.workspace_id = bw.id AND pg_primary.revoked_at IS NULL
  AND g.revoked_at IS NULL
  AND ((g.workspace_id IS NOT NULL AND w.project_id = g.project_id
         AND (w.id = bw.id OR checklist.container_scope(bw.binding_scope)))
    OR (g.workspace_id IS NULL AND im.all_projects AND m.workspace_id IS NULL
         AND checklist.container_scope(bw.binding_scope)
         AND EXISTS (SELECT FROM checklist.projects p WHERE p.id = g.project_id AND NOT p.archived)))
FOR SHARE OF m, w, wc, g
