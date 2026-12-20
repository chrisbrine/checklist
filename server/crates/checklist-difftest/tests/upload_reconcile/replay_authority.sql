-- What a same-command replay's admission records beside readmit.sql: the submitting
-- issuer's identity on the operation's authority receipt, and the operation's job.
WITH authority AS (
    INSERT INTO checklist.internal_receipts
        (id,project_id,family,revision,subject_id,created_at,details)
    SELECT 'operation-authority:'||o.id::text,o.project_id,'operation_authority',1,o.id::text,
        clock_timestamp(),jsonb_build_object('removes_content',false,'proofless_readmit',false,
            'identity',jsonb_build_object('issuer',$2::text,'generation',b.generation,
                'authority_epoch',i.authority_epoch,'kind','owner_device'))
    FROM checklist.operations o, checklist.issuer_bindings b, checklist.installation i
    WHERE o.id=$1 AND b.id=$2 AND i.singleton
)
INSERT INTO checklist.worker_jobs(id,kind,dedupe_key,project_id,target_id,state,available_at)
SELECT gen_random_uuid(),'operation',o.id::text,o.project_id,o.id::text,'ready',clock_timestamp()
FROM checklist.operations o WHERE o.id=$1
