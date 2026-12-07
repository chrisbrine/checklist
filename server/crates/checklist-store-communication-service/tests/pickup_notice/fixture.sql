UPDATE checklist.installation SET codex_desktop_activated_at=clock_timestamp();

DO $$
DECLARE month_start timestamptz := date_trunc('month', clock_timestamp(), 'UTC');
BEGIN
    EXECUTE format(
        'CREATE TABLE checklist.notice_events PARTITION OF checklist.events FOR VALUES FROM (%L) TO (%L)',
        month_start, month_start + interval '1 month'
    );
END;
$$;

INSERT INTO checklist.projects (
    id, revision, name, key_prefix, agent_rule_changes, policy_revision,
    taxonomy_revision, settings_revision, context_revision, closed_days,
    next_ticket_number, next_epic_number, next_triage_number
) VALUES ('notice-project',1,'Notice fixture','NF','owner_only',1,1,1,1,30,1,1,1);
INSERT INTO checklist.project_removal_fences(project_id) VALUES ('notice-project');
INSERT INTO checklist.epics(project_id,id,key,revision,name)
VALUES ('notice-project','notice-epic','NF-E1',1,'Notice fixture epic');
INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
VALUES ('notice-project','notice-status',1,'Queued','queued',1);
INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
VALUES ('notice-project','notice-ticket','NF-1',1,'notice-epic','notice-status','Notice fixture ticket','ready');

INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
VALUES ('notice-sender','notice-sender','agent_session',1,clock_timestamp()),
       ('notice-recipient','notice-recipient','agent_session',1,clock_timestamp()),
       ('fixture-machine-a','fixture-machine-a','machine',1,clock_timestamp()),
       ('fixture-machine-b','fixture-machine-b','machine',1,clock_timestamp());

INSERT INTO checklist.identity_machines(issuer_id,providers)
SELECT id,'["codex","claude"]' FROM checklist.issuer_bindings WHERE kind='machine';

INSERT INTO checklist.workspace_grants (
    id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission
)
SELECT id,'notice-project',id,1,id,decode(repeat('00',32),'hex'),'codex_cli','write'
FROM checklist.issuer_bindings WHERE kind='machine';

INSERT INTO checklist.sessions (
    id,revision,principal,machine_id,provider,native_installation,native_conversation_id,
    authorization_generation,state
)
VALUES ('notice-sender',1,'notice-sender','fixture-machine-a','codex','fixture-installation','thread-a',1,'active'),
       ('notice-recipient',1,'notice-recipient','fixture-machine-b','codex','fixture-installation','thread-b',1,'active');

INSERT INTO checklist.identity_workspace_capabilities(workspace_id,capabilities)
SELECT id,'["message_send","session_inbox"]' FROM checklist.workspace_grants;

INSERT INTO checklist.project_grants(project_id,issuer_id,generation,workspace_id,capabilities)
SELECT 'notice-project',i.id,1,COALESCE(s.machine_id,i.id),'["message_send","session_inbox"]'
FROM checklist.issuer_bindings i LEFT JOIN checklist.sessions s ON s.id=i.id;

INSERT INTO checklist.identity_broker_sessions(
    session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation
)
SELECT id,1,machine_id,1,1,
    '{"roles":["worker"],"capabilities":["message_send","session_inbox"],"binding_scope":"codex_cli"}'
FROM checklist.sessions;

INSERT INTO checklist.session_projects(project_id,session_id,workspace_id,generation,status,inbox_ordinal)
SELECT 'notice-project',id,machine_id,1,'active',0 FROM checklist.sessions;
