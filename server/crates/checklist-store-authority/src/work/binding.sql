SELECT s.id::text AS session, s.principal::text, s.authorization_generation::bigint AS generation,
s.provider, s.native_installation::text AS installation, bw.binding_scope::text AS domain,
COALESCE(w.id,bw.id)::text AS workspace, COALESCE(w.revision,bw.revision)::bigint AS workspace_revision, COALESCE(w.root_fingerprint,bw.root_fingerprint)::bytea AS root_fingerprint,
-- Owner decision, 6 December 2026: a full worker session holds every agent role.
CASE WHEN b.attestation->'roles' ? 'worker'
  AND COALESCE(b.owner_capabilities,b.attestation->'capabilities')='["full"]'::jsonb
  AND g.capabilities='["full"]'::jsonb AND COALESCE(wc.capabilities,bwc.capabilities)='["full"]'::jsonb
  THEN (b.attestation->'roles')||'["reviewer","orchestrator"]'::jsonb
  ELSE b.attestation->'roles' END AS roles
FROM checklist.sessions s
JOIN checklist.issuer_bindings i ON i.id=s.id
{binding}
WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND s.native_installation IS NOT NULL AND s.native_conversation_id IS NOT NULL
  AND i.kind='agent_session' AND i.generation=s.authorization_generation AND i.principal=s.principal
  AND sp.status='active' AND sp.generation=s.authorization_generation
  AND machine.generation=b.machine_generation
  AND i.revoked_at IS NULL AND machine.revoked_at IS NULL AND g.revoked_at IS NULL
  AND (
    (w.id IS NOT NULL AND wc.workspace_id IS NOT NULL AND w.permission='write')
    OR (sp.workspace_id IS NULL AND g.workspace_id IS NULL AND mg.workspace_id IS NULL
        AND im.all_projects AND checklist.container_scope(bw.binding_scope) AND NOT p.archived AND bw.permission='write')
  )
FOR SHARE OF s,i,b,sp,g,bw,bwc,machine,im,pg_primary,mg_primary,mg
