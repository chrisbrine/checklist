INSERT INTO checklist.issuer_bindings (id,principal,kind,generation,created_at)
    VALUES ('fixture-machine','machine-principal','machine',1,clock_timestamp()),
           ('recipient-session','recipient-principal','agent_session',1,clock_timestamp());
INSERT INTO checklist.identity_machines (issuer_id,providers)
    VALUES ('fixture-machine','["codex"]');
INSERT INTO checklist.workspace_grants
    (id,project_id,machine_id,revision,root_ref,root_fingerprint,binding_scope,permission)
    VALUES ('fixture-workspace','test-project','fixture-machine',1,'fixture-root',
            decode(repeat('00',32),'hex'),'fixture-scope','write');
INSERT INTO checklist.project_grants (project_id,issuer_id,generation,workspace_id,capabilities)
    VALUES ('test-project','fixture-machine',1,NULL,'["session_inbox"]'),
           ('test-project','recipient-session',1,'fixture-workspace','["session_inbox"]');
INSERT INTO checklist.sessions (id,revision,principal,machine_id,provider,authorization_generation,state)
    VALUES ('recipient-session',1,'recipient-principal','fixture-machine','codex',1,'active');
INSERT INTO checklist.session_projects
    (project_id,session_id,workspace_id,generation,status,inbox_ordinal)
    VALUES ('test-project','recipient-session','fixture-workspace',1,'active',0);
INSERT INTO checklist.identity_broker_sessions
    (session_id,machine_generation,workspace_id,workspace_revision,machine_grant_generation,attestation)
    VALUES ('recipient-session',1,'fixture-workspace',1,1,'{"roles":["worker"],"binding_scope":"fixture-scope","capabilities":["session_inbox"]}');
INSERT INTO checklist.identity_workspace_capabilities (workspace_id,capabilities)
    VALUES ('fixture-workspace','["session_inbox"]');
INSERT INTO checklist.deliveries
    (project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,
     external_outcome,details)
    VALUES ('test-project','fixture-delivery',1,'fixture-message','recipient-session',1,'queued',
            clock_timestamp(),'never_dispatched',
            '{"recipient_grant":{"project_grant_generation":1,"designation":null}}');
