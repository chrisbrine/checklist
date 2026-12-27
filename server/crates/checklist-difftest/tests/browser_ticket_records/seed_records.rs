//! Rich PostgreSQL fixture seeding for all 11 CL-921 reads, privacy markers, and scaling proofs.

use crate::{
    fixtures::{Fixture, PROJECT},
    helpers::{AGENT_LABEL_MARKER, PRIVATE_MARKER},
    m2_seed, seed,
};
use checklist_domain::identity::Digest;
use serde_json::{Value, json};

pub(crate) const UNLINKED_OK_SHA: &str =
    "cccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccccc";

pub(crate) async fn seed_full(f: &Fixture) {
    seed::seed_tickets(f).await;
    m2_seed::seed(f).await;
    m2_seed::cross_ticket_references(f).await;
    seed_sessions_and_stays(f).await;
    seed_batches_and_requests(f).await;
    seed_health_files_and_sources(f).await;
    seed_submissions(f).await;
    seed_notes(f).await;
    seed_deliveries(f).await;
    mark_agent_observed(f).await;
}

async fn mark_agent_observed(f: &Fixture) {
    let sql = format!(
        "UPDATE checklist.agents_roster_sessions
            SET item = item || '{{\"label\":\"{AGENT_LABEL_MARKER}\",\"observation_state\":\"observed\"}}'
          WHERE project_id='{PROJECT}' AND session_id='agent-named';"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_sessions_and_stays(f: &Fixture) {
    let sql = format!(
        "INSERT INTO checklist.issuer_bindings(id,principal,kind,generation,display_label,created_at)
         VALUES ('agent-named','agent:named','agent_session',1,'{AGENT_LABEL_MARKER}',now());
         INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES ('{PROJECT}','agent-named',1,'[\"task_get\"]');
         INSERT INTO checklist.sessions(id,revision,principal,provider,authorization_generation,state,last_seen,details)
         VALUES ('agent-named',1,'agent:named','claude',1,'active',now(),
                 '{{\"label\":\"{AGENT_LABEL_MARKER}\",\"native_conversation_id\":\"{PRIVATE_MARKER}\"}}'),
                ('hidden-sess',1,'agent:hidden','codex',1,'active',now(),
                 '{{\"label\":\"HiddenSession-{PRIVATE_MARKER}\"}}');
         INSERT INTO checklist.session_projects(project_id,session_id,generation,status,inbox_ordinal)
         VALUES ('{PROJECT}','agent-named',1,'active',1);
         UPDATE checklist.triage_memberships
            SET actor='agent:named',
                details='{{\"join_reason\":\"Planned wave\",\"secret\":\"{PRIVATE_MARKER}\"}}'
          WHERE project_id='{PROJECT}' AND id='member';
         INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at,exited_at,exit_id,exit_reason,actor,details)
         VALUES ('{PROJECT}','stay-past',1,'triage','ticket-two',now()-interval '2 hours',now()-interval '1 hour','exit-1','Moved out','agent:named',
                 '{{\"join_reason\":\"Initial scope\",\"secret\":\"{PRIVATE_MARKER}\"}}'),
                ('{PROJECT}','stay-trashed',1,'triage','hidden',now()-interval '3 hours',NULL,NULL,NULL,'owner','{{}}');"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_batches_and_requests(f: &Fixture) {
    let sql = format!(
        "INSERT INTO checklist.batches(project_id,id,revision,triage_id,phase,policy_revision,triage_revision,digest,created_at,details)
         VALUES ('{PROJECT}','batch-1',2,'triage','implementation',1,1,decode(repeat('1a',32),'hex'),now()-interval '10 minutes',
                 '{{\"name\":\"Wave 1\",\"reason\":\"Parallel impl\",\"policy_snapshot\":\"{PRIVATE_MARKER}\",\"file_scopes\":[\"{PRIVATE_MARKER}\"]}}'),
                ('{PROJECT}','batch-2',1,'triage','review',1,1,decode(repeat('1b',32),'hex'),now()-interval '5 minutes',
                 '{{\"name\":\"Review wave\"}}');
         INSERT INTO checklist.batch_members(project_id,batch_id,ordinal,task_id,expected_revision,snapshot)
         VALUES ('{PROJECT}','batch-1',1,'ticket-one',1,'{{\"secret\":\"{PRIVATE_MARKER}\"}}'),
                ('{PROJECT}','batch-1',2,'ticket-two',1,'{{}}'),
                ('{PROJECT}','batch-1',3,'hidden',1,'{{}}');
         INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
         VALUES ('bclaim-1','{PROJECT}',NULL,'batch_claim',1,'batch-1','claimed','agent:named',now()-interval '9 minutes',
                 '{{\"reason\":\"Claimed wave\",\"secret\":\"{PRIVATE_MARKER}\"}}'),
                ('bdisp-1','{PROJECT}',NULL,'batch_disposition',1,'batch-1','completed','agent:named',now()-interval '1 minute',
                 '{{\"reason\":\"All done\",\"secret\":\"{PRIVATE_MARKER}\"}}');
         INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation,started_at,ended_at,details)
         VALUES ('{PROJECT}','att-b1-1',1,'ticket-one','agent-named','agent:named','implementation','submitted',1,
                 now()-interval '8 minutes',now()-interval '2 minutes',
                 ('{{\"batch_id\":\"batch-1\",\"batch_digest\":\"' || repeat('1a',32) || '\"}}')::jsonb);
         INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,requester_session_id,
                requester_generation,form_revision,blocking,state,created_at,updated_at,form,details)
         VALUES ('{PROJECT}','ask-answered',1,'ticket-one','worker','agent-named','agent-named',1,1,false,'answered',
                 now()-interval '30 minutes',now()-interval '20 minutes',
                 '{{\"title\":\"Confirm design\",\"questions\":[]}}','{{\"secret\":\"{PRIVATE_MARKER}\"}}'),
                ('{PROJECT}','ask-backup',1,'ticket-one','system','Checklist',NULL,NULL,1,false,'pending',
                 now()-interval '15 minutes',now()-interval '15 minutes',
                 '{{\"title\":\"Backup retention\",\"kind\":\"backup\",\"questions\":[]}}','{{\"kind\":\"backup\"}}');"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_health_files_and_sources(f: &Fixture) {
    let sql = format!(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ('{PROJECT}','in-progress',1,'In progress','active',2);
         UPDATE checklist.tickets SET status_id='in-progress' WHERE project_id='{PROJECT}' AND id='ticket-one';
         INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation,
                started_at,health_progress_at,details)
         VALUES ('{PROJECT}','att-live',1,'ticket-one','agent-named','agent:named','implementation','active',1,
                 now()-interval '5 minutes',now()-interval '2 minutes',
                 '{{\"progress\":\"Running check\",\"waiting_for_resource\":\"pg-slot\",\"last_checkpoint\":\"2026-12-26T17:00:00Z\",\"claim_token\":\"{PRIVATE_MARKER}\"}}');
         UPDATE checklist.tickets SET active_attempt_id='att-live' WHERE project_id='{PROJECT}' AND id='ticket-one';
         INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
         VALUES ('tsess-1','{PROJECT}','ticket-one','task_session',1,'agent-named','active','agent:named',now(),'{{\"role\":\"implementer\"}}'),
                ('src-cap-linked','{PROJECT}','ticket-one','source_capture',1,NULL,'verified','agent:named',now()-interval '4 minutes',
                 '{{\"kind\":\"git_capture\",\"base_revision\":\"abcdef123456\",\"bytes\":4096,\"changed_files\":3,\"git_version\":\"git version 2.45.0\",\"git_path\":\"/host/{PRIVATE_MARKER}\",\"workspace_id\":\"{PRIVATE_MARKER}\"}}'),
                ('src-cap-standalone','{PROJECT}','ticket-one','source_capture',1,NULL,'verified','agent:named',now()-interval '3 minutes',
                 '{{\"kind\":\"git_capture\",\"base_revision\":\"123456abcdef\",\"bytes\":2048,\"git_path\":\"/host/{PRIVATE_MARKER}\"}}'),
                ('src-exec-running','{PROJECT}','ticket-one','source_execution',1,NULL,'running','agent:named',now()-interval '1 minute',
                 '{{\"kind\":\"cargo_test\",\"manifest_id\":\"manifest\",\"suite\":\"smoke\",\"output_path\":\"/host/{PRIVATE_MARKER}\",\"working_directory\":\"/host/{PRIVATE_MARKER}\"}}');
         INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,unlinked,created_at,details)
         VALUES ('{PROJECT}','att-unlinked-ok',3,'ticket-one','old-shot.png','managed','available',decode('{UNLINKED_OK_SHA}','hex'),512,true,
                 now()-interval '40 minutes','{{\"description\":\"Old screenshot\",\"unlinked_at\":\"2026-12-26T16:00:00Z\",\"local_ref\":\"/host/{PRIVATE_MARKER}\"}}'),
                ('{PROJECT}','att-unlinked-cleaned',2,'ticket-one','expired.bin','managed','original_cleaned',decode(repeat('dd',32),'hex'),1024,true,
                 now()-interval '50 minutes','{{\"unlinked_at\":\"2026-12-26T15:00:00Z\"}}'),
                ('{PROJECT}','att-unlinked-ext',1,'ticket-one','ext.txt','external_reference','available',NULL,64,true,
                 now()-interval '60 minutes','{{\"local_ref\":\"/host/{PRIVATE_MARKER}\"}}');
         INSERT INTO checklist.objects(id,object_series_id,project_id,ticket_id,kind,revision,object_version,bucket,object_key,
                display_name,size,sha256,state,created_at,updated_at)
         VALUES ('11111111-1111-4111-8111-111111111111','11111111-1111-4111-8111-111111111111',
                 '{PROJECT}','ticket-one','attachment',1,1,'checklist-managed','unlinked-live-key',
                 'old-shot.png',512,decode('{UNLINKED_OK_SHA}','hex'),'available',now(),now());
         INSERT INTO checklist.object_references(object_id,ref_kind,ref_id,representation,project_id,ticket_id,active)
         VALUES ('11111111-1111-4111-8111-111111111111','attachment','att-unlinked-ok','original','{PROJECT}','ticket-one',true);"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_submissions(f: &Fixture) {
    let manifest_details = json!({
        "author_session_id": "agent-named",
        "policy_snapshot": PRIVATE_MARKER,
        "inspection_snapshots": [
            {"attachment_id": "att-missing", "name": "deleted-report.md", "sha256": "ee".repeat(32)}
        ],
        "evidence": {
            "kind": "artifact",
            "artifact_refs": [
                {"attachment_id": "image", "role": "screenshot", "sha256": "ab".repeat(32)},
                {"attachment_id": "att-unlinked-ok", "sha256": UNLINKED_OK_SHA},
                {"attachment_id": "att-missing", "sha256": "ee".repeat(32)}
            ],
            "checks": [{"name": "cargo test", "result": "pass", "detail": "all green"}],
            "measures": [{"name": "bundle_kb", "unit": "KB", "before": 120, "after": 95, "limit": 200}],
            "playtest_bundle": {
                "scenario": "smoke-run",
                "build": {"build_id": "b42", "version": "1.2.3", "platform": "macos"},
                "screenshots": [{"attachment_id": "image", "sha256": "ab".repeat(32)}]
            },
            "source_capture": {
                "capture_id": "src-cap-linked",
                "archive_attachment_id": "src-cap-linked"
            }
        }
    });
    sqlx::query("UPDATE checklist.manifests SET details=$1 WHERE project_id=$2 AND id='manifest'")
        .bind(&manifest_details)
        .bind(PROJECT)
        .execute(&f.pool)
        .await
        .unwrap();

    let decision_details = json!({
        "author_session_id": "agent-named",
        "evidence": {
            "kind": "decision",
            "decision": {"text": "Shipped via config"},
            "artifact_refs": []
        }
    });
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES ($1,'manifest-decision',1,'ticket-one',decode(repeat('2c',32),'hex'),1,now()-interval '20 minutes',$2)",
    )
    .bind(PROJECT)
    .bind(&decision_details)
    .execute(&f.pool)
    .await
    .unwrap();
}

async fn seed_notes(f: &Fixture) {
    let raw_content = r#"{"schema_version":1,"blocks":[{"block_id":"b1","type":"markdown","fallback":"Owner-visible note"}]}"#;
    let body_text = "Owner-visible note";
    let pair = format!(
        r#"{{"content":{raw_content},"text":{}}}"#,
        serde_json::to_string(body_text).unwrap()
    );
    let digest = Digest::hash(pair.as_bytes()).to_string();
    let note_details = json!({
        "purpose": "status_update",
        "action_requested": "Review evidence",
        "expected_response": {"state": "pending"},
        "content_digest": digest,
        "human_request_id": "ask",
        "related_tickets": [{"task_id": "ticket-two"}, {"task_id": "hidden"}],
        "evidence_refs": [
            {"attachment_id": "image", "role": "screenshot"},
            {"attachment_id": "att-unlinked-ok"}
        ],
        "secret": PRIVATE_MARKER
    });
    sqlx::query(
        "UPDATE checklist.messages SET content_source=$1, details=$2 WHERE project_id=$3 AND id='owner-note'",
    )
    .bind(raw_content)
    .bind(&note_details)
    .bind(PROJECT)
    .execute(&f.pool)
    .await
    .unwrap();

    let sql = format!(
        "INSERT INTO checklist.messages(project_id,id,revision,task_id,triage_id,epic_id,conversation_id,
                author,author_kind,origin,kind,effective_audience,body,created_at,details)
         VALUES
           ('{PROJECT}','note-corr-public',1,'ticket-one',NULL,NULL,'owner-chat','owner','owner','service','correction','all','Clarified body',now()+interval '1 second','{{\"correction_of\":\"owner-note\"}}'),
           ('{PROJECT}','note-corr-private',1,'ticket-one',NULL,NULL,'agent-chat','system','system','service','correction','holder','{PRIVATE_MARKER}',now()+interval '2 seconds','{{\"correction_of\":\"owner-note\"}}'),
           ('{PROJECT}','triage-note',1,NULL,'triage',NULL,NULL,'owner','owner','service','note','all','Triage plan note',now(),'{{}}'),
           ('{PROJECT}','note-backup-req',1,'ticket-one',NULL,NULL,'owner-chat','owner','owner','service','note','all','Backup ref note',now(),'{{\"human_request_id\":\"ask-backup\"}}'),
           ('{PROJECT}','note-single-sess',1,'ticket-one',NULL,NULL,NULL,'system','system','service','note','all','{PRIVATE_MARKER}',now(),'{{\"recipient_kind\":\"session\"}}'),
           ('{PROJECT}','note-invalid',1,'ticket-one',NULL,NULL,'owner-chat','owner','owner','service','note','all','{PRIVATE_MARKER}',now(),'{{\"canonical_record_invalid\":true}}'),
           ('{PROJECT}','note-trashed-ticket',1,'hidden',NULL,NULL,'owner-chat','owner','owner','service','note','all','{PRIVATE_MARKER}',now(),'{{}}'),
           ('{PROJECT}','note-epic',1,NULL,NULL,'epic',NULL,'owner','owner','service','note','all','{PRIVATE_MARKER}',now(),'{{}}'),
           ('{PROJECT}','note-parentless',1,NULL,NULL,NULL,NULL,'owner','owner','service','note','all','{PRIVATE_MARKER}',now(),'{{}}'),
           ('other-project','note-foreign',1,'outside',NULL,NULL,NULL,'owner','owner','service','note','all','{PRIVATE_MARKER}',now(),'{{}}');"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

async fn seed_deliveries(f: &Fixture) {
    let sql = format!(
        "INSERT INTO checklist.deliveries(project_id,id,revision,message_id,recipient_session_id,recipient_generation,
                recipient_role,state,created_at,acknowledged_at,external_outcome,details)
         VALUES
           ('{PROJECT}','del-visible-1',1,'owner-note','agent-named',1,'implementer','acknowledged',now()-interval '3 minutes',now()-interval '2 minutes','acknowledged',
            '{{\"addressed_at\":1798304460,\"route_receipts\":[{{\"route\":\"t3_thread_send\",\"result\":\"relayed\",\"recorded_at\":1798304400,\"secret_token\":\"{PRIVATE_MARKER}\"}}]}}'),
           ('{PROJECT}','del-visible-2',1,'owner-note','agent',1,'reviewer','queued',now()-interval '2 minutes',NULL,'delivered',
            '{{\"transport_receipt\":{{\"route\":\"codex_app_queue\",\"result\":\"provider_accepted\",\"reason_code\":\"source_exec\",\"recorded_at\":1798304520,\"host_path\":\"/host/{PRIVATE_MARKER}\"}}}}'),
           ('{PROJECT}','del-fenced',1,'owner-note','agent',1,'reviewer','fenced',now()-interval '1 minute',NULL,'never_dispatched',
            '{{\"fenced_at\":1798304580,\"owner_disconnect_ref\":\"disc-1\"}}'),
           ('{PROJECT}','del-invalid',1,'owner-note','agent-named',1,'implementer','queued',now(),NULL,'never_dispatched','{{\"canonical_record_invalid\":true}}'),
           ('{PROJECT}','del-hidden-sess',1,'owner-note','hidden-sess',1,'observer','queued',now(),NULL,'never_dispatched','{{}}'),
           ('{PROJECT}','del-on-private',1,'note-single-sess','agent-named',1,'implementer','queued',now(),NULL,'never_dispatched','{{}}');"
    );
    sqlx::raw_sql(sqlx::AssertSqlSafe(sql))
        .execute(&f.pool)
        .await
        .unwrap();
}

pub(crate) async fn seed_bulk_submission(
    f: &Fixture,
    task_id: &str,
    manifest_id: &str,
    file_count: usize,
) {
    let mut refs: Vec<Value> = Vec::with_capacity(file_count);
    for i in 0..file_count {
        let att_id = format!("{manifest_id}-att-{i:03}");
        sqlx::query(
            "INSERT INTO checklist.attachments(project_id,id,revision,task_id,name,mode,availability,sha256,size,details)
             VALUES ($1,$2,1,$3,$4,'managed','available',decode(repeat('ab',32),'hex'),100,'{}')",
        )
        .bind(PROJECT)
        .bind(&att_id)
        .bind(task_id)
        .bind(format!("file-{i:03}.txt"))
        .execute(&f.pool)
        .await
        .unwrap();
        refs.push(json!({"attachment_id": att_id, "sha256": "ab".repeat(32)}));
    }
    let details = json!({"evidence": {"kind": "artifact", "artifact_refs": refs}});
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at,details)
         VALUES ($1,$2,1,$3,decode(repeat('3d',32),'hex'),1,now(),$4)",
    )
    .bind(PROJECT)
    .bind(manifest_id)
    .bind(task_id)
    .bind(&details)
    .execute(&f.pool)
    .await
    .unwrap();
}
