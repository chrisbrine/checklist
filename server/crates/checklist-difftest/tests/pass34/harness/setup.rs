//! Database seeding, enrollment, TLS and HTTPS bootstrap for Pass 34 fixtures.

use super::*;
use crate::identity_fixture::{OTHER_PROJECT, add_other_project_workspace, machine_approval, native_binding};
use axum::{Json, http::header, response::IntoResponse};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{Config, ObjectServices, Registry};
use checklist_domain::identity::{BrokerBinding, KeyPurpose, Origin, Permission};
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use reqwest::Certificate;
use sqlx::PgPool;
use std::{net::TcpListener, sync::Arc, time::{Duration, Instant}};
use tokio::sync::Semaphore;

const EPIC_B: &str = "p34-epic-b";
const TRIAGE_B: &str = "p34-triage-b";
const TASK_B1: &str = "p34-task-b1";
const RAW_BUDGET: usize = 64 * 1024 * 1024;

const PASS34_CAPS: &[&str] = &[
    "service_info", "project_list", "project_resolve", "project_edit", "policy_get",
    "policy_preview", "policy_apply", "policy_acknowledge", "task_list", "task_get",
    "task_context", "task_create", "task_edit", "task_link", "task_transition", "task_archive",
    "task_complete", "triage_list", "triage_create", "triage_edit", "triage_orchestrate",
    "group_membership", "work_claim", "work_resume", "work_checkpoint", "work_release",
    "work_takeover", "work_delegate", "work_child_accept", "work_submit", "work_submit_prepare",
    "work_validate", "work_wait_record", "wait_notice_prepare", "wait_notice_send",
    "review_context", "review_prepare", "review_prepare_assessment", "review_batch_inputs", "review_record",
    "review_draft_save", "review_draft_submit", "review_evidence_add", "review_request",
    "batch_prepare", "batch_claim", "batch_submit", "batch_review_record", "batch_get",
    "batch_list", "attachment_add", "attachment_list", "attachment_read",
    "attachment_read_release", "attachment_update", "attachment_cleanup_preview",
    "human_request_create", "human_request_get", "message_send", "message_ack", "session_inbox",
    "session_list", "session_attach_task", "command_status", "operation_get", "my_work", "changes_list",
    "history_list",
];

impl Pass34Env {
    pub(crate) async fn seed_verified_capture_with(
        &self, task_id: &str, attempt_id: &str, cap_id: &str, files: &[&str], instruction_refs: Value,
    ) -> String {
        let sha = Digest::hash(cap_id.as_bytes()).to_string();
        let details = json!({"format": "imported-descriptor/1", "sha256": sha, "files": files, "instruction_refs": instruction_refs});
        sqlx::query("INSERT INTO checklist.workflow_records (project_id,id,revision,family,task_id,parent_id,state,details,created_at) VALUES($1,$2,1,'source_capture',$3,$4,'verified',$5,clock_timestamp())")
            .bind(PROJECT).bind(cap_id).bind(task_id).bind(attempt_id).bind(details)
            .execute(&self.fixture.pool).await.unwrap();
        sha
    }

    pub(crate) async fn seed_verified_capture(&self, task_id: &str, attempt_id: &str, cap_id: &str) -> String {
        self.seed_verified_capture_with(task_id, attempt_id, cap_id, &["src/lib.rs"], json!([])).await
    }

    async fn insert_owner_proof(&self, action: &str, seed: u8) -> Uuid {
        let proof_id = Uuid::new_v4();
        sqlx::query(
            "INSERT INTO checklist.owner_proofs
             (challenge_id,device_id,device_generation,principal,command_id,action,project_id,
              incarnation,payload_digest,key_fingerprint,signature,signed_envelope,admitted_at)
             VALUES($1,'owner-device',1,'fixture-owner',$2,$3,$4,$5,$6,$7,$8,'{}'::jsonb,clock_timestamp())",
        )
        .bind(proof_id).bind(Uuid::new_v4()).bind(action).bind(PROJECT)
        .bind(self.fixture.store.identity().incarnation)
        .bind(vec![seed; 32]).bind(vec![seed.wrapping_add(1); 32]).bind(vec![seed.wrapping_add(2); 64])
        .execute(&self.fixture.pool).await.unwrap();
        proof_id
    }

    pub(crate) async fn insert_owner_message(&self, task_id: &str, kind: &str, requires_action: bool, body: &str) -> String {
        let proof_id = self.insert_owner_proof("message_send", 11).await;
        let msg_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.messages
             (project_id,id,revision,task_id,author,author_kind,origin,owner_proof_id,kind,
              effective_audience,body,requires_action,created_at)
             VALUES($1,$2,1,$3,'fixture-owner','owner','owner_verified',$4,$5,'all',$6,$7,clock_timestamp())",
        )
        .bind(PROJECT).bind(&msg_id).bind(task_id).bind(proof_id).bind(kind).bind(body).bind(requires_action)
        .execute(&self.fixture.pool).await.unwrap();
        msg_id
    }

    pub(crate) async fn answer_human_request(&self, request_id: &str, payload: Value) -> String {
        let proof_id = self.insert_owner_proof("human_request_answer", 21).await;
        let resp_id = Uuid::new_v4().to_string();
        sqlx::query(
            "INSERT INTO checklist.request_responses
             (project_id,id,request_id,revision,form_revision,origin,proof_id,created_at,payload)
             VALUES($1,$2,$3,1,1,'owner_verified',$4,clock_timestamp(),$5)",
        )
        .bind(PROJECT).bind(&resp_id).bind(request_id).bind(proof_id).bind(payload)
        .execute(&self.fixture.pool).await.unwrap();
        sqlx::query(
            "UPDATE checklist.human_requests SET state='answered', revision=revision+1, updated_at=clock_timestamp()
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT).bind(request_id).execute(&self.fixture.pool).await.unwrap();
        resp_id
    }

    pub(crate) async fn seed_ticket(&self, id: &str, key: &str, title: &str, acceptance: Value) {
        let details = json!({"acceptance": acceptance, "acceptance_revision": 1});
        sqlx::query("INSERT INTO checklist.tickets (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details) VALUES($1,$2,$3,1,$4,'queued',$5,'Pass 34 fixture brief','work','normal','ready',$6)")
            .bind(PROJECT).bind(id).bind(key).bind(EPIC_A).bind(title).bind(details)
            .execute(&self.fixture.pool).await.unwrap();
    }
}

pub(super) async fn seed_all(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('fixture-namespace')")
        .execute(&fixture.pool).await.unwrap();
    for (proj, epic, triage, task, title) in [
        (PROJECT, EPIC_A, TRIAGE_A, TASK_1, "Pass 34 Primary Ticket"),
        (OTHER_PROJECT, EPIC_B, TRIAGE_B, TASK_B1, "Pass 34 Isolated Ticket"),
    ] {
        seed_project(fixture, (proj, epic, triage, task, title)).await;
    }
    for (id, key, title) in [
        (TASK_2, "P34-2", "Pass 34 Second Ticket"),
        (TASK_3, "P34-3", "Pass 34 Third Ticket"),
        (TASK_4, "P34-4", "Pass 34 Fourth Ticket"),
        (TASK_5, "P34-5", "Pass 34 Fifth Ticket"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.tickets
             (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
             VALUES($1,$2,$3,1,$4,'queued',$5,'Pass 34 fixture brief','work','normal','ready',
                    '{\"acceptance\":[\"Verify behavior\"],\"acceptance_revision\":1}'::jsonb)",
        )
        .bind(PROJECT).bind(id).bind(key).bind(EPIC_A).bind(title)
        .execute(&fixture.pool).await.unwrap();
    }
}

async fn seed_project(fixture: &Fixture, (proj, epic, triage, task, title): (&str, &str, &str, &str, &str)) {
    for sql in [
        "INSERT INTO checklist.project_work_fences(project_id) VALUES($1)",
        "UPDATE checklist.projects SET agent_rule_changes='allowed', key_prefix='P34', next_ticket_number=20, next_triage_number=10,
         details = jsonb_set(COALESCE(details,'{}'::jsonb), '{policy}', COALESCE(details->'policy','{}'::jsonb) || '{\"release_set_holds\":true}'::jsonb, true) WHERE id=$1",
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,name,1,name,name,position
         FROM unnest(ARRAY['queued','active','review','blocked','done','canceled']) WITH ORDINALITY s(name,position)",
    ] {
        sqlx::query(sql).bind(proj).execute(&fixture.pool).await.unwrap();
    }
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,'P34-E1',1,'Pass 34 Epic')")
        .bind(proj).bind(epic).execute(&fixture.pool).await.unwrap();
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,'P34-T1',1,'Pass 34 Triage')")
        .bind(proj).bind(triage).execute(&fixture.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
         VALUES($1,$2,'P34-1',1,$3,'queued',$4,'Pass 34 fixture brief','work','normal','ready',
                '{\"acceptance\":[\"Verify behavior\"],\"acceptance_revision\":1}'::jsonb)",
    )
    .bind(proj).bind(task).bind(epic).bind(title)
    .execute(&fixture.pool).await.unwrap();
}

pub(super) async fn enroll_team(fixture: &Fixture) -> (Key, Credentials, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = PASS34_CAPS.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let machine = fixture.enroll_machine_target(&key, key.target("p34-machine", KeyPurpose::MachineAttestation), approval).await;
    let a = fixture.agent(&key, &machine, &worker_binding("p34-worker-a")).await;
    let b = fixture.agent(&key, &machine, &worker_binding("p34-worker-b")).await;
    let c = fixture.agent(&key, &machine, &worker_binding("p34-checker-c")).await;
    (key, machine, a, b, c)
}

pub(super) async fn enroll_beta_worker(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = false;
    let ws = &mut approval.workspaces[0];
    ws.project_id = OTHER_PROJECT.into();
    ws.id = "ws-p34-beta".into();
    ws.root_ref = "root-p34-beta".into();
    ws.root_fingerprint = Digest::hash(b"p34-beta");
    ws.binding_scope = "codex_container".into();
    ws.capabilities = PASS34_CAPS.iter().map(|s| (*s).to_owned()).collect();
    let machine = fixture.enroll_machine_target(&key, key.target("p34-beta-machine", KeyPurpose::MachineAttestation), approval).await;
    let mut binding = worker_binding("p34-beta-worker");
    binding.workspace_id = "ws-p34-beta".into();
    binding.root_ref = "root-p34-beta".into();
    binding.root_fingerprint = Digest::hash(b"p34-beta");
    fixture.agent(&key, &machine, &binding).await
}

pub(super) fn worker_binding(conversation: &str) -> BrokerBinding {
    let mut binding = native_binding();
    binding.provider = "codex".into();
    binding.binding_scope = "codex_container".into();
    binding.roles = ["worker", "reviewer", "orchestrator"].into_iter().map(str::to_owned).collect();
    binding.capabilities = PASS34_CAPS.iter().map(|s| (*s).to_owned()).collect();
    binding.conversation = conversation.into();
    binding
}

pub(super) async fn generate_tls() -> (String, RustlsConfig) {
    let mut ca = CertificateParams::default();
    ca.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let issuer = CertifiedIssuer::self_signed(ca, KeyPair::generate().unwrap()).unwrap();
    let mut leaf = CertificateParams::new(vec!["localhost".to_owned()]).unwrap();
    leaf.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let key = KeyPair::generate().unwrap();
    let signed = leaf.signed_by(&key, &issuer).unwrap();
    let tls = RustlsConfig::from_pem(signed.pem().into_bytes(), key.serialize_pem().into_bytes()).await.unwrap();
    (issuer.pem(), tls)
}

pub(super) async fn start_https(fixture: &Fixture, objects: &ObjectStack, tls: RustlsConfig) -> (String, JoinHandle<()>) {
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let origin = format!("https://localhost:{}", listener.local_addr().unwrap().port());
    let (_, wakes) = tokio::sync::watch::channel(());
    let registry = Registry::new(
        Config {
            objects: Some(ObjectServices {
                objects: objects.services.objects.clone(), media: objects.services.media.clone(),
                maintenance: objects.services.maintenance.clone(),
            }),
            transfer_origin: Some(objects.transfer_origin.clone()), origin: Origin::parse(&origin).unwrap(),
            key_version: 1, cursor_key: [34; 32], verifier: *RECOVERY_TEST_KEY,
            identity: fixture.service.clone(), store: fixture.store.clone(), pool: fixture.pool.clone(),
        },
        wakes,
        |_, value| Json(value.clone()).into_response(),
        |_, body| ([(header::CONTENT_TYPE, "application/json")], body.to_owned()).into_response(),
        |ext, bytes| ext.get::<Arc<Semaphore>>()?.clone().try_acquire_many_owned(bytes.try_into().ok()?).ok(),
    );
    let routes = registry.routers();
    let app = routes.ordinary.merge(routes.mcp).layer(axum::Extension(Arc::new(Semaphore::new(RAW_BUDGET))));
    let handle = tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(listener, tls).unwrap().serve(app.into_make_service()).await;
    });
    (origin, handle)
}

pub(super) fn build_edge_client(ca_pem: &str) -> Client {
    Client::builder().no_proxy()
        .add_root_certificate(Certificate::from_pem(ca_pem.as_bytes()).unwrap())
        .build().unwrap()
}

pub(super) async fn wait_transfer_finished(pool: &PgPool, upload_id: Uuid) {
    let deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let active: bool = sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM checklist.transfer_admissions a JOIN checklist.transfer_grants g ON g.id=a.grant_id WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp())")
            .bind(upload_id).fetch_one(pool).await.unwrap();
        if !active { return; }
        assert!(Instant::now() < deadline, "edge transfer admission timed out");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
