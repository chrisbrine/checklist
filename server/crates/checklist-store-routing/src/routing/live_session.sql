SELECT s.id::text AS session_id,s.principal::text,s.authorization_generation::bigint AS generation,
   g.generation::bigint AS grant_generation,
   initcap(s.provider) || ' · ' || left(s.id::text,8) AS label
FROM checklist.sessions s
JOIN checklist.issuer_bindings i ON i.id=s.id AND i.kind='agent_session'
{binding}
CROSS JOIN LATERAL (SELECT b.attestation->'roles' ? 'worker' AS worker) roles
WHERE s.id=$2 AND s.state IN ('active','connected') AND s.ended_at IS NULL
  AND i.generation=s.authorization_generation AND i.principal=s.principal
  AND sp.status='active' AND sp.generation=s.authorization_generation
  AND machine.generation=b.machine_generation
  AND i.revoked_at IS NULL AND machine.revoked_at IS NULL AND g.revoked_at IS NULL
  AND (
    (w.id IS NOT NULL AND wc.workspace_id IS NOT NULL)
    OR (sp.workspace_id IS NULL AND g.workspace_id IS NULL AND mg.workspace_id IS NULL
        AND im.all_projects AND checklist.container_scope(bw.binding_scope) AND NOT p.archived)
  )
  AND ($3::text IS DISTINCT FROM 'session_inbox'
       OR (s.state='active' AND (b.attestation->'roles') ?| $4))
  AND ($3::text IS NULL OR (
      checklist.capability_allows(g.capabilities, $3, roles.worker)
      AND checklist.capability_allows(COALESCE(wc.capabilities,bwc.capabilities), $3, roles.worker)
      AND checklist.broker_capability_allows(b.attestation->'capabilities',
          b.owner_capabilities, $3, roles.worker)
      AND checklist.capability_allows(mg.capabilities, $3, true)))
FOR SHARE OF s,i,b,sp,g,bw,bwc,machine,im,pg_primary,mg_primary,mg
