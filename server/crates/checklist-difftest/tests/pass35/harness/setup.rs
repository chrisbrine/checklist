//! Database bootstrap, TLS generation, HTTPS server startup, and worker enrollment for Pass 35.

use super::{EPIC_PRIMARY, EPIC_SECONDARY, OTHER_PROJECT, PROJECT, TASK_A1, TASK_B1};
use crate::identity_fixture::{
    Fixture, Key, RECOVERY_TEST_KEY, add_other_project_workspace, machine_approval, native_binding,
};
use crate::s3_stub::ObjectStack;
use axum::{Json, http::header, response::IntoResponse};
use axum_server::tls_rustls::RustlsConfig;
use checklist_api_registry::registry::{Config, ObjectServices, Registry};
use checklist_domain::identity::{BrokerBinding, Digest, KeyPurpose, Origin, Permission};
use checklist_store_identity::Credentials;
use rcgen::{BasicConstraints, CertificateParams, CertifiedIssuer, ExtendedKeyUsagePurpose, IsCa, KeyPair};
use reqwest::{Certificate, Client};
use sqlx::PgPool;
use std::{
    net::TcpListener,
    sync::Arc,
    time::{Duration, Instant},
};
use tokio::{sync::Semaphore, task::JoinHandle};
use uuid::Uuid;

const TRIAGE_PRIMARY: &str = "p35-triage-a";
const TRIAGE_SECONDARY: &str = "p35-triage-b";
const EGRESS_PERMITS: usize = 64 * 1024 * 1024;

const WORKER_CAPABILITIES: &[&str] = &[
    "service_info", "project_list", "project_resolve", "task_list", "task_get", "task_context",
    "task_create", "task_edit", "task_link", "task_transition", "task_archive", "task_complete",
    "task_bulk_edit", "task_bulk_undo", "triage_list", "triage_create", "triage_edit",
    "triage_orchestrate", "triage_overview", "triage_outcome", "group_membership", "work_claim",
    "work_resume", "work_checkpoint", "work_release", "work_takeover", "work_submit",
    "review_context", "review_record", "review_evidence_add", "attachment_add", "attachment_list",
    "attachment_read", "attachment_read_release", "attachment_update",
    "attachment_cleanup_preview", "human_request_create", "human_request_get", "message_send",
    "message_ack", "session_inbox", "session_list", "command_status", "operation_get",
    "operation_wait", "my_work", "changes_list", "history_list",
];

pub(super) async fn bootstrap_projects(fixture: &Fixture) {
    fixture.store.prepare_event_window().await.expect("event window");
    sqlx::query("INSERT INTO checklist.reservation_storage(id) VALUES('p35-storage')")
        .execute(&fixture.pool)
        .await
        .expect("reservation storage");
    let specs = [
        (PROJECT, "P35A", EPIC_PRIMARY, TRIAGE_PRIMARY, TASK_A1),
        (OTHER_PROJECT, "P35B", EPIC_SECONDARY, TRIAGE_SECONDARY, TASK_B1),
    ];
    for (proj, prefix, epic, triage, task) in specs {
        init_one_project(&fixture.pool, proj, prefix, epic, triage, task).await;
    }
}

async fn init_one_project(
    pool: &PgPool,
    proj: &str,
    prefix: &str,
    epic: &str,
    triage: &str,
    task: &str,
) {
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(proj)
        .execute(pool)
        .await
        .expect("work fence");
    sqlx::query(
        "UPDATE checklist.projects
         SET agent_rule_changes='allowed', key_prefix=$2, next_ticket_number=50, next_triage_number=20
         WHERE id=$1",
    )
    .bind(proj)
    .bind(prefix)
    .execute(pool)
    .await
    .expect("project settings");
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         SELECT $1,st,1,st,st,ord
         FROM unnest(ARRAY['queued','active','review','blocked','done','canceled']) WITH ORDINALITY s(st,ord)",
    )
    .bind(proj)
    .execute(pool)
    .await
    .expect("statuses");
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,$2,$3||'-E1',1,'Pass 35 Epic')")
        .bind(proj).bind(epic).bind(prefix).execute(pool).await.expect("epic");
    sqlx::query("INSERT INTO checklist.triages(project_id,id,key,revision,name) VALUES($1,$2,$3||'-T1',1,'Pass 35 Triage')")
        .bind(proj).bind(triage).bind(prefix).execute(pool).await.expect("triage");
    sqlx::query(
        "INSERT INTO checklist.tickets
         (project_id,id,key,revision,epic_id,status_id,title,brief,kind,priority,readiness,details)
         VALUES($1,$2,$3||'-1',1,$4,'queued','Seed ticket','Pass 35 seed','work','normal','ready',
                '{\"acceptance\":[\"Verify pass35\"],\"acceptance_revision\":1}'::jsonb)",
    )
    .bind(proj).bind(task).bind(prefix).bind(epic).execute(pool).await.expect("seed ticket");
}

pub(super) async fn enroll_workers(
    fixture: &Fixture,
) -> (Key, Credentials, Credentials, Credentials) {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = true;
    approval.workspaces[0].binding_scope = "codex_container".into();
    approval.workspaces[0].capabilities = WORKER_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect();
    add_other_project_workspace(&mut approval);
    let target = key.target("p35-host", KeyPurpose::MachineAttestation);
    let machine = fixture.enroll_machine_target(&key, target, approval).await;
    let first = fixture.agent(&key, &machine, &codex_binding("p35-conv-a")).await;
    let second = fixture.agent(&key, &machine, &codex_binding("p35-conv-b")).await;
    (key, machine, first, second)
}

pub(super) async fn enroll_isolated(fixture: &Fixture) -> Credentials {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.all_projects = false;
    let ws = &mut approval.workspaces[0];
    ws.project_id = OTHER_PROJECT.into();
    ws.id = "ws-p35-iso".into();
    ws.root_ref = "root-p35-iso".into();
    ws.root_fingerprint = Digest::hash(b"p35-isolated");
    ws.binding_scope = "codex_container".into();
    ws.capabilities = WORKER_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect();
    let target = key.target("p35-iso-host", KeyPurpose::MachineAttestation);
    let machine = fixture.enroll_machine_target(&key, target, approval).await;
    let mut binding = codex_binding("p35-conv-iso");
    binding.workspace_id = "ws-p35-iso".into();
    binding.root_ref = "root-p35-iso".into();
    binding.root_fingerprint = Digest::hash(b"p35-isolated");
    fixture.agent(&key, &machine, &binding).await
}

pub(super) fn codex_binding(conversation: &str) -> BrokerBinding {
    let mut b = native_binding();
    b.provider = "codex".into();
    b.binding_scope = "codex_container".into();
    b.roles = ["worker", "reviewer", "orchestrator"]
        .into_iter()
        .map(str::to_owned)
        .collect();
    b.capabilities = WORKER_CAPABILITIES.iter().map(|s| (*s).to_owned()).collect();
    b.conversation = conversation.into();
    b
}

pub(super) async fn build_tls() -> (String, RustlsConfig) {
    let mut root_params = CertificateParams::default();
    root_params.is_ca = IsCa::Ca(BasicConstraints::Unconstrained);
    let ca_key = KeyPair::generate().expect("ca key");
    let issuer = CertifiedIssuer::self_signed(root_params, ca_key).expect("ca cert");
    let mut srv_params = CertificateParams::new(vec!["localhost".to_owned()]).expect("srv cert");
    srv_params.extended_key_usages = vec![ExtendedKeyUsagePurpose::ServerAuth];
    let srv_key = KeyPair::generate().expect("srv key");
    let leaf = srv_params.signed_by(&srv_key, &issuer).expect("sign leaf");
    let cfg = RustlsConfig::from_pem(leaf.pem().into_bytes(), srv_key.serialize_pem().into_bytes())
        .await
        .expect("rustls config");
    (issuer.pem(), cfg)
}

pub(super) async fn serve_https(
    fixture: &Fixture,
    objects: &ObjectStack,
    tls: RustlsConfig,
) -> (String, JoinHandle<()>) {
    let sock = TcpListener::bind("127.0.0.1:0").expect("bind https");
    let origin = format!("https://localhost:{}", sock.local_addr().unwrap().port());
    let (_, wake_rx) = tokio::sync::watch::channel(());
    let obj_svcs = ObjectServices {
        objects: objects.services.objects.clone(),
        media: objects.services.media.clone(),
        maintenance: objects.services.maintenance.clone(),
    };
    let cfg = Config {
        objects: Some(obj_svcs),
        transfer_origin: Some(objects.transfer_origin.clone()),
        origin: Origin::parse(&origin).expect("origin"),
        key_version: 1,
        cursor_key: [35; 32],
        verifier: *RECOVERY_TEST_KEY,
        identity: fixture.service.clone(),
        store: fixture.store.clone(),
        pool: fixture.pool.clone(),
    };
    let registry = Registry::new(
        cfg,
        wake_rx,
        |_, val| Json(val.clone()).into_response(),
        |_, text| ([(header::CONTENT_TYPE, "application/json")], text.to_owned()).into_response(),
        |ext, len| {
            ext.get::<Arc<Semaphore>>()?
                .clone()
                .try_acquire_many_owned(len.try_into().ok()?)
                .ok()
        },
    );
    let routers = registry.routers();
    let app = routers
        .ordinary
        .merge(routers.mcp)
        .layer(axum::Extension(Arc::new(Semaphore::new(EGRESS_PERMITS))));
    let task = tokio::spawn(async move {
        let _ = axum_server::from_tcp_rustls(sock, tls)
            .expect("tls acceptor")
            .serve(app.into_make_service())
            .await;
    });
    (origin, task)
}

pub(super) fn https_client(roots_pem: &str) -> Client {
    let cert = Certificate::from_pem(roots_pem.as_bytes()).expect("root pem");
    Client::builder()
        .no_proxy()
        .add_root_certificate(cert)
        .build()
        .expect("reqwest client")
}

pub(super) async fn poll_transfer_closed(pool: &PgPool, upload_id: Uuid) {
    let limit = Instant::now() + Duration::from_secs(5);
    loop {
        let open: bool = sqlx::query_scalar(
            "SELECT EXISTS(
                SELECT 1 FROM checklist.transfer_admissions a
                JOIN checklist.transfer_grants g ON g.id=a.grant_id
                WHERE g.upload_id=$1 AND a.finished_at IS NULL AND a.deadline > clock_timestamp()
             )",
        )
        .bind(upload_id)
        .fetch_one(pool)
        .await
        .expect("poll transfer");
        if !open {
            return;
        }
        assert!(Instant::now() < limit, "transfer admission never settled");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}
