UPDATE checklist.installation SET codex_desktop_activated_at = clock_timestamp();

DO $$
DECLARE month_start timestamptz := date_trunc('month', clock_timestamp(), 'UTC');
BEGIN
    EXECUTE format(
        'CREATE TABLE checklist.cl1024_events PARTITION OF checklist.events FOR VALUES FROM (%L) TO (%L)',
        month_start, month_start + interval '1 month'
    );
END;
$$;

INSERT INTO checklist.projects (
    id, revision, name, key_prefix, agent_rule_changes, policy_revision,
    taxonomy_revision, settings_revision, context_revision, closed_days,
    next_ticket_number, next_epic_number, next_triage_number
) VALUES ('proj-cl1024', 1, 'Darklord fixture', 'DL', 'owner_only', 1, 1, 1, 1, 30, 2, 1, 1);
INSERT INTO checklist.project_removal_fences(project_id) VALUES ('proj-cl1024');
INSERT INTO checklist.epics(project_id, id, key, revision, name)
VALUES ('proj-cl1024', 'epic-1', 'DL-E1', 1, 'Cloud saves');
INSERT INTO checklist.statuses(project_id, id, revision, name, category, sort_order)
VALUES ('proj-cl1024', 'status-done', 1, 'Done', 'done', 1),
       ('proj-cl1024', 'status-active', 1, 'In progress', 'active', 2);
INSERT INTO checklist.tickets(project_id, id, key, revision, epic_id, status_id, title, readiness)
VALUES ('proj-cl1024', 'ticket-done', 'DL-1297', 1, 'epic-1', 'status-done', 'Synchronize saves', 'ready'),
       ('proj-cl1024', 'ticket-active', 'DL-1298', 1, 'epic-1', 'status-active', 'Recover attempt', 'ready');
INSERT INTO checklist.triages(project_id, id, key, revision, name, archived, details)
VALUES ('proj-cl1024', 'triage-1', 'DL-T52', 1, 'Cloud saves pass', false, '{"plan":false}'::jsonb);
INSERT INTO checklist.triage_memberships(project_id, id, revision, triage_id, task_id, joined_at)
VALUES ('proj-cl1024', 'member-1', 1, 'triage-1', 'ticket-done', clock_timestamp());

INSERT INTO checklist.issuer_bindings(id, principal, kind, generation, created_at)
VALUES ('orch-session', 'orch-session', 'agent_session', 2, clock_timestamp()),
       ('worker-session', 'worker-session', 'agent_session', 1, clock_timestamp()),
       ('machine-orch', 'machine-orch', 'machine', 1, clock_timestamp()),
       ('machine-worker', 'machine-worker', 'machine', 1, clock_timestamp());

INSERT INTO checklist.identity_machines(issuer_id, providers)
SELECT id, '["codex","claude","gemini"]'::jsonb FROM checklist.issuer_bindings WHERE kind = 'machine';

INSERT INTO checklist.workspace_grants (
    id, project_id, machine_id, revision, root_ref, root_fingerprint, binding_scope, permission
)
VALUES ('ws-orch', 'proj-cl1024', 'machine-orch', 1, 'root-orch', decode(repeat('11', 32), 'hex'), 'codex_container', 'write'),
       ('ws-worker', 'proj-cl1024', 'machine-worker', 1, 'root-worker', decode(repeat('22', 32), 'hex'), 'codex_container', 'write');

INSERT INTO checklist.sessions (
    id, revision, principal, machine_id, provider, native_installation, native_conversation_id,
    authorization_generation, state
)
VALUES ('orch-session', 2, 'orch-session', 'machine-orch', 'codex', 't3code-codex', 'thread-orch', 2, 'active'),
       ('worker-session', 1, 'worker-session', 'machine-worker', 'codex', 't3code-codex', 'thread-worker', 1, 'active');

INSERT INTO checklist.identity_workspace_capabilities(workspace_id, capabilities)
VALUES ('ws-orch', '["full"]'::jsonb),
       ('ws-worker', '["full"]'::jsonb);

INSERT INTO checklist.project_grants(project_id, issuer_id, generation, workspace_id, capabilities)
VALUES ('proj-cl1024', 'machine-orch', 1, 'ws-orch', '["full"]'::jsonb),
       ('proj-cl1024', 'machine-worker', 1, 'ws-worker', '["full"]'::jsonb),
       ('proj-cl1024', 'orch-session', 2, 'ws-orch', '["full"]'::jsonb),
       ('proj-cl1024', 'worker-session', 1, 'ws-worker', '["full"]'::jsonb);

INSERT INTO checklist.identity_broker_sessions(
    session_id, machine_generation, workspace_id, workspace_revision, machine_grant_generation, attestation
)
VALUES ('orch-session', 1, 'ws-orch', 1, 1,
        '{"provider":"codex","workspace_id":"ws-orch","root_ref":"root-orch","root_fingerprint":"1111111111111111111111111111111111111111111111111111111111111111","binding_scope":"codex_container","roles":["worker","orchestrator"],"capabilities":["full"]}'::jsonb),
       ('worker-session', 1, 'ws-worker', 1, 1,
        '{"provider":"codex","workspace_id":"ws-worker","root_ref":"root-worker","root_fingerprint":"2222222222222222222222222222222222222222222222222222222222222222","binding_scope":"codex_container","roles":["worker"],"capabilities":["full"]}'::jsonb);

INSERT INTO checklist.session_projects(project_id, session_id, workspace_id, generation, status, inbox_ordinal)
VALUES ('proj-cl1024', 'orch-session', 'ws-orch', 2, 'active', 0),
       ('proj-cl1024', 'worker-session', 'ws-worker', 1, 'active', 0);

INSERT INTO checklist.triage_orchestrations(
    project_id, id, revision, triage_id, session_id, authorization_generation, state, started_at, details
)
VALUES ('proj-cl1024', 'orch-gen2', 1, 'triage-1', 'orch-session', 2, 'active', clock_timestamp(),
        '{"binding_generation":2,"provider":"codex","principal":"orch-session"}'::jsonb);
