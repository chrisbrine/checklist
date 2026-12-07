INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,created_at)
VALUES ('other-owner-device','fixture-owner','owner_device',1,statement_timestamp());

INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
    admitted_at,terminal_at,state,semantic_committed)
SELECT 'fixture-owner',c.id,c.project_id,'project_edit',sha256('fixture'),i.incarnation,
    statement_timestamp(),CASE WHEN c.state='succeeded' THEN statement_timestamp() END,
    c.state,c.state='succeeded'
FROM checklist.installation i CROSS JOIN (VALUES
    ('5ccbcdb8-6ff4-4549-927d-8febad0af344','project-identity','succeeded'),
    ('5ccbcdb8-6ff4-4549-927d-8febad0af345','project-identity','accepted'),
    ('5ccbcdb8-6ff4-4549-927d-8febad0af346','other-project','accepted'),
    ('5ccbcdb8-6ff4-4549-927d-8febad0af347','project-identity','accepted'),
    ('5ccbcdb8-6ff4-4549-927d-8febad0af348','project-identity','accepted')
) c(id,project_id,state);

INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,command_id,
    action,project_id,incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
SELECT gen_random_uuid(),CASE WHEN right(c.command_id,1)='7' THEN 'other-owner-device' ELSE 'owner-device' END,
    1,c.principal,c.command_id::uuid,c.method,c.project_id,c.incarnation,c.digest,sha256('synthetic-device'),
    decode(repeat('00',64),'hex'),'{}',statement_timestamp()
FROM checklist.commands c WHERE c.command_id LIKE '5ccbcdb8-6ff4-4549-927d-8febad0af34%';

INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,grant_generation,
    incarnation,intent_digest,state,removal_scope,created_at)
SELECT gen_random_uuid(),c.principal,c.command_id,c.project_id,1,c.method,
    g.generation-CASE WHEN right(c.command_id,1)='8' THEN -1 ELSE 0 END,
    c.incarnation,c.digest,'queued','project',statement_timestamp()
FROM checklist.commands c JOIN checklist.project_grants g ON g.project_id=c.project_id AND g.issuer_id='owner-device'
WHERE c.command_id LIKE '5ccbcdb8-6ff4-4549-927d-8febad0af34%' AND c.state='accepted';
