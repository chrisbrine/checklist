WITH object AS (
    INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,
        object_key,display_name,size,sha256,state,created_at,updated_at)
    VALUES($3::uuid,$3,$1,$2,'attachment',1,1,'fixture',$3::text,'installed.txt',38,$6,'available',now(),now())
), attachment AS (
    INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,details)
    VALUES($1,$3::text,1,$2,$3::text,'installed.txt','managed','available',$6,38,
        jsonb_build_object('author',$4::text,'origin','worker','description','checklist-fixture-build-17') ||
        CASE WHEN $10::text='review_evidence_add' THEN jsonb_build_object(
            'author_session_id',$4::text,'evidence_class','reviewer_report','review_object_id',$3::text,
            'review_report_title',$9::text)
        ELSE '{}'::jsonb END)
), link AS (
    INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
    VALUES($3,'attachment',$3::text,'original',$1,$2,true)
), upload AS (
    INSERT INTO checklist.uploads(id,object_id,principal,grant_generation,staging_key,expires_at,state,revision,
        issuer_id,issuer_generation,authority_epoch,incarnation,capability,commit_command_id)
    SELECT $7::uuid,$3,$4,1,'fixture-staged/'||$3::text,now(),'published',1,$4,$5,i.authority_epoch,
        i.incarnation,CASE WHEN $10='review_evidence_add' THEN $10 ELSE 'upload_reserve' END,$8::uuid
    FROM checklist.installation i WHERE i.singleton
), receipt AS (
    INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,state,semantic_committed)
    SELECT $4,$8,$1,$10,$6,i.incarnation,'expired',true FROM checklist.installation i WHERE i.singleton
)
INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,grant_generation,incarnation,
    intent_digest,state,removal_scope,captured_removal_epoch,intent,created_at,terminal_at)
SELECT gen_random_uuid(),$4,$8,$1,1,$10,1,i.incarnation,$6,'succeeded','project',1,
    CASE WHEN $10='attachment_add' THEN jsonb_build_object(
        'upload_id',$7::text,'description',$9::text,'proof_digest',encode($6,'hex'))
    ELSE jsonb_build_object('task_id',$2::text,'sha256',encode($6,'hex'),'size',38) END,now(),now()
FROM checklist.installation i WHERE i.singleton
