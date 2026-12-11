use super::Fixture;

pub(super) async fn seed(f: &Fixture) {
    for sql in [RECORDS, COMMUNICATION] {
        sqlx::raw_sql(sql).execute(&f.pool).await.unwrap();
    }
}

const RECORDS: &str =
    "INSERT INTO checklist.triages(project_id,id,key,revision,name,details)
         VALUES ('project-identity','triage','ID-T1',1,'Triage','{\"purpose\":\"Work\"}');
     INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
         VALUES ('project-identity','member',1,'triage','ticket-one',now());
     INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,trashed)
         VALUES ('project-identity','hidden','ID-9',1,'epic','ready','PRIVATE_MARKER','ready',true);
     INSERT INTO checklist.relations(project_id,id,revision,source_task_id,target_task_id,relation,required,state)
         VALUES ('project-identity','visible-link',1,'ticket-one','ticket-two','dependency',true,'active'),
                ('project-identity','hidden-link',1,'ticket-one','hidden','dependency',true,'active');
     INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES ('project-identity','manifest',1,'ticket-one',decode(repeat('2b',32),'hex'),1,now());
     UPDATE checklist.tickets SET current_manifest_id='manifest' WHERE project_id='project-identity' AND id='ticket-one';
     INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES ('project-identity','gate',1,'ticket-one','manifest','review','pending',now());
     INSERT INTO checklist.reviews (project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at)
         VALUES ('project-identity','verdict',1,'ticket-one','gate','manifest','fixture','review','reject',now());
     INSERT INTO checklist.findings (project_id,id,revision,task_id,gate,severity,state,first_review_id,created_at,details)
         VALUES ('project-identity','finding',1,'ticket-one','review','high','open','verdict',now(),'{\"text\":\"Evidence gap\"}');
     INSERT INTO checklist.attempts(project_id,id,revision,task_id,phase,state,started_at,details)
         VALUES ('project-identity','attempt',1,'ticket-one','implementation','released',now(),'{\"progress\":\"Checkpoint\"}');
     INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,details)
         VALUES ('project-identity','image',2,'ticket-one','Image','managed','available',decode(repeat('ab',32),'hex'),10,
                   '{\"content_type\":\"image/png\",\"local_ref\":\"PRIVATE_MARKER\"}');";

const COMMUNICATION: &str =
    "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state,details)
         VALUES ('agent',1,'codex',1,'active','{\"label\":\"Agent\",\"native_conversation_id\":\"PRIVATE_MARKER\"}');
     INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
         VALUES ('project-identity','agent',1,'active',0);
     UPDATE checklist.agents_roster_sessions SET machine_id='machine-test',item=item || '{\"machine_id\":\"machine-test\"}'
         WHERE project_id='project-identity' AND session_id='agent';
     INSERT INTO checklist.agents_roster_computers(project_id,machine_id,label)
         VALUES ('project-identity','machine-test','Machine');
     INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
         form_revision,target_manifest_id,target_digest,blocking,state,created_at,updated_at,form)
         VALUES ('project-identity','ask',1,'ticket-one','system','Checklist',1,'manifest',decode(repeat('2b',32),'hex'),
         true,'pending',now(),now(),'{\"title\":\"Approve evidence\",\"questions\":[{\"id\":\"q\",\"prompt\":\"Approve?\",\"type\":\"approval\"}]}');
     INSERT INTO checklist.conversations(project_id,id,revision,owner_participant,created_at)
         VALUES ('project-identity','owner-chat',1,true,now()),('project-identity','agent-chat',1,false,now());
     INSERT INTO checklist.messages(project_id,id,revision,task_id,conversation_id,author,author_kind,origin,kind,
         effective_audience,body,created_at)
         VALUES ('project-identity','owner-note',1,'ticket-one','owner-chat','system','system','service','note','all','Owner-visible note',now()),
                ('project-identity','private',1,'ticket-one','agent-chat','system','system','service','note','holder','Agent recipient text',now());
     INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,
         state,created_at,external_outcome)
         VALUES ('project-identity','delivery',1,'private','agent',1,'queued',now(),'never_dispatched');";

pub(super) async fn cross_ticket_references(f: &Fixture) {
    sqlx::raw_sql(
        "INSERT INTO checklist.objects (id,object_series_id,project_id,ticket_id,kind,revision,
            object_version,bucket,object_key,provider_version,display_name,size,sha256,state,created_at,updated_at)
         VALUES ('5373bda3-9137-4200-a2f6-bbfaaae44f31','5373bda3-9137-4200-a2f6-bbfaaae44f31',
            'project-identity','ticket-two','attachment',1,77,'checklist-managed','other-ticket-object',
            NULL,'Foreign object',10,decode(repeat('cc',32),'hex'),'available',now(),now()),
            ('5373bda3-9137-4200-a2f6-bbfaaae44f32','5373bda3-9137-4200-a2f6-bbfaaae44f32',
            'project-identity','ticket-one','attachment',1,88,'checklist-managed','provider-versioned-object',
            'provider-v88','Provider versioned object',10,decode(repeat('dd',32),'hex'),'available',now(),now());
         INSERT INTO checklist.object_references (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         SELECT object_id,'attachment','image',representation,'project-identity','ticket-one',true
         FROM unnest(ARRAY['5373bda3-9137-4200-a2f6-bbfaaae44f31'::uuid,'5373bda3-9137-4200-a2f6-bbfaaae44f32'::uuid]) AS object_id
         CROSS JOIN unnest(ARRAY['original','preview']) AS representation",
    )
    .execute(&f.pool)
    .await
    .unwrap();
}
