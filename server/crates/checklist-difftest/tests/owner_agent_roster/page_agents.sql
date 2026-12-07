INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
SELECT 'bulk-agent-'||n,'bulk-agent-'||n,'agent_session',1,'2026-12-01T10:11:12Z'
FROM generate_series(1,410) n;

INSERT INTO checklist.sessions (id,revision,principal,provider,authorization_generation,state,details)
SELECT id,1,principal,'codex',1,'active',jsonb_build_object('label',repeat('λ',119))
FROM checklist.issuer_bindings WHERE id LIKE 'bulk-agent-%';

INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
SELECT p.id,s.id,1,'active',row_number() OVER (PARTITION BY s.id ORDER BY p.id)
FROM checklist.projects p CROSS JOIN checklist.sessions s
WHERE p.id LIKE 'bulk-%' AND s.id LIKE 'bulk-agent-%';
INSERT INTO checklist.project_grants (project_id,issuer_id,generation,capabilities)
SELECT p.id,s.id,1,'[]' FROM checklist.projects p CROSS JOIN checklist.sessions s
WHERE p.id LIKE 'bulk-%' AND s.id LIKE 'bulk-agent-%';
