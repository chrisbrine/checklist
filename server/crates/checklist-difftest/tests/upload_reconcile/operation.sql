-- The accepted commit command and its operation, `$4` ago, with the intent its method
-- records and the issuer's grant and removal epoch, so the original issuer can replay it.
-- Interrupted ($6): failed, recoverable and outcome-unknown, as the reclaim turn leaves it.
-- Otherwise a running drive.
WITH command AS (
    INSERT INTO checklist.commands
        (principal,command_id,project_id,method,digest,incarnation,admitted_at,state,receipt_kind)
    SELECT u.principal,u.commit_command_id::text,$2,$3,sha256(convert_to(u.id::text,'UTF8')),
        i.incarnation,clock_timestamp()-$4::interval,'accepted','command'
    FROM checklist.uploads u, checklist.installation i WHERE u.id=$1 AND i.singleton
    RETURNING principal,command_id,incarnation,digest
), intent AS (
    SELECT CASE WHEN $3 = 'review_evidence_add'
        THEN jsonb_build_object('task_id',o.ticket_id,'sha256',encode(o.sha256,'hex'),'size',o.size)
        ELSE jsonb_build_object('upload_id',$1::text,'description','Reconciled fixture',
            'proof_digest','fixture-proof') END AS body,
        g.generation AS grant_generation, f.epoch AS removal_epoch
    FROM checklist.uploads u JOIN checklist.objects o ON o.id=u.object_id
    JOIN checklist.project_grants g ON g.project_id=o.project_id AND g.issuer_id=u.issuer_id
    JOIN checklist.project_removal_fences f ON f.project_id=o.project_id
    WHERE u.id=$1
)
INSERT INTO checklist.operations
    (id,principal,command_id,project_id,revision,method,incarnation,intent_digest,state,
     recoverable,outcome_unknown,interruption_code,interruption_replay_until,removal_scope,
     captured_removal_epoch,grant_generation,intent,created_at,started_at,terminal_at)
SELECT $5,c.principal,c.command_id,$2,CASE WHEN $6 THEN 3 ELSE 2 END,$3,c.incarnation,
    c.digest,CASE WHEN $6 THEN 'failed' ELSE 'running' END,$6,$6,
    CASE WHEN $6 THEN 'OPERATION_INTERRUPTED' END,
    CASE WHEN $6 THEN clock_timestamp()+interval '30 days' END,'project',
    intent.removal_epoch,intent.grant_generation,intent.body,
    clock_timestamp()-$4::interval,clock_timestamp()-$4::interval,
    CASE WHEN $6 THEN clock_timestamp()-$4::interval END
FROM command c, intent
