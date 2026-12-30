//! CL-694 Part 2 pre-merge review regressions: S1 (real attachment/object writes) & S6 (import commit/rollback).

use super::caching_fixture::MeasuredFixture;
use super::caching_part2::{body_json, read_rich, rich_spec};
use super::caching_part2_regressions::read_native_owner_tickets;
use super::fixtures::{OWNER_ID, OWNER_PRINCIPAL, PROJECT, sign_command};
use axum::{
    Router,
    body::Bytes,
    extract::{Path, State},
    http::{HeaderMap, StatusCode, header},
    response::IntoResponse,
    routing::head,
};
use checklist_api_objects::object_routes::{AttachmentCommand, ObjectCommands};
use checklist_api::project_transfer as transfer_api;
use checklist_domain::{
    browser_selector,
    identity::{BrowserCapability, Digest},
    project_transfer::{Method as TransferMethod, Stage},
};
use checklist_object_operations::{
    backend::{BucketNames, Maintenance, MaintenanceEndpoint, Signer},
    uploads::{Reserve, Upload},
    versions::{Issuer, Kind, Objects},
};
use checklist_store_admission::{
    Access, Authorize, Caller, IssuerKind, OperationRun, OperationState, Receipt, ReceiptOutcome,
    Scope, queues::WorkerLane,
};
use checklist_store_core::Error;
use checklist_store_project_transfer::service::{Input, StageReader};
use checklist_store_projects::Read;
use checklist_store_runtime::{
    activity::CursorKey,
    identity::browser_protocol::{ReadKind, ReadPath, ReadQuery},
    project_transfer::ProjectTransfer,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::{
    collections::BTreeMap,
    sync::{Arc, Mutex},
};
use tokio::task::JoinHandle;
use uuid::Uuid;

const BUCKET: &str = "synthetic-managed";
const IMPORT_SOURCE: &[u8] = include_bytes!("../../fixtures/3Hc/project.json");

type MemStore = Arc<Mutex<BTreeMap<String, Vec<u8>>>>;

struct MockS3 {
    store: MemStore,
    objects: Arc<Objects>,
    server: JoinHandle<()>,
}

impl Drop for MockS3 {
    fn drop(&mut self) {
        self.server.abort();
    }
}

fn s3_fetch(store: &MemStore, key: &str, with_body: bool) -> axum::response::Response {
    let map = store.lock().unwrap();
    match map.get(key) {
        Some(bytes) => {
            let hdrs = [
                (header::ETAG, "\"etag-1\"".to_owned()),
                (header::CONTENT_LENGTH, bytes.len().to_string()),
            ];
            if with_body {
                (StatusCode::OK, hdrs, bytes.clone()).into_response()
            } else {
                (StatusCode::OK, hdrs).into_response()
            }
        }
        None => StatusCode::NOT_FOUND.into_response(),
    }
}

async fn s3_head(State(store): State<MemStore>, Path(key): Path<String>) -> impl IntoResponse {
    s3_fetch(&store, &key, false)
}

async fn s3_get(State(store): State<MemStore>, Path(key): Path<String>) -> impl IntoResponse {
    s3_fetch(&store, &key, true)
}

async fn s3_put(
    State(store): State<MemStore>,
    Path(key): Path<String>,
    headers: HeaderMap,
    body: Bytes,
) -> impl IntoResponse {
    let mut map = store.lock().unwrap();
    if let Some(src) = headers.get("x-amz-copy-source").and_then(|v| v.to_str().ok()) {
        let stripped = src.trim_start_matches('/').strip_prefix(&format!("{BUCKET}/")).unwrap_or(src);
        let decoded = stripped.replace("%2F", "/").replace("%2f", "/");
        let Some(bytes) = map.get(&decoded).cloned() else {
            return StatusCode::NOT_FOUND.into_response();
        };
        map.insert(key, bytes);
        return (
            StatusCode::OK,
            [(header::CONTENT_TYPE, "application/xml")],
            "<?xml version=\"1.0\" encoding=\"UTF-8\"?><CopyObjectResult xmlns=\"http://s3.amazonaws.com/doc/2006-03-01/\"><ETag>&quot;etag-1&quot;</ETag><LastModified>2026-12-01T00:00:00.000Z</LastModified></CopyObjectResult>",
        ).into_response();
    }
    map.insert(key, body.to_vec());
    (StatusCode::OK, [(header::ETAG, "\"etag-1\"")]).into_response()
}

async fn start_mock_s3(m: &MeasuredFixture) -> MockS3 {
    let store: MemStore = Arc::new(Mutex::new(BTreeMap::new()));
    let router = Router::new()
        .route(&format!("/{BUCKET}"), head(|| async { StatusCode::OK }))
        .route(&format!("/{BUCKET}/"), head(|| async { StatusCode::OK }))
        .route(&format!("/{BUCKET}/{{*key}}"), head(s3_head).get(s3_get).put(s3_put))
        .with_state(store.clone());
    let tcp = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", tcp.local_addr().unwrap());
    let buckets = BucketNames::new(BUCKET, "synthetic-exports").unwrap();
    let backend = Maintenance::new(
        MaintenanceEndpoint { url: &url, region: "us-east-1", key: "fixture", secret: "fixture", ca: None },
        buckets.clone(),
        m.f.pool.clone(),
    ).unwrap();
    let signer = Signer::new("https://objects.test", "us-east-1", "fixture", "fixture", buckets.clone()).unwrap();
    let objects = Arc::new(Objects::new(buckets, backend, Some(signer)));
    let server = tokio::spawn(async move { axum::serve(tcp, router).await.unwrap() });
    MockS3 { store, objects, server }
}

async fn stage_attachment_upload(m: &MeasuredFixture, s3: &MockS3, name: &str, bytes: &[u8]) -> Upload {
    let owner_issuer = Issuer { id: OWNER_ID, owner: true, capability: "attachment_add", write: true };
    let mut tx = m.f.pool.begin().await.unwrap();
    let upload = s3.objects.reserve(
        &mut tx,
        PROJECT,
        &owner_issuer,
        &Reserve {
            task_id: Some(m.ticket_id.clone()),
            kind: Kind::Attachment,
            object_series_id: None,
            expected_object_id: None,
            name: name.into(),
            size: bytes.len() as u64,
            sha256: Digest::hash(bytes).to_string(),
        },
    ).await.unwrap();
    s3.objects.upload_handle(&mut tx, PROJECT, &owner_issuer, upload.upload_id).await.unwrap().unwrap();
    sqlx::query(
        "INSERT INTO checklist.transfer_admissions (id,grant_id,started_at,deadline,edge_ended_at,proxy_ended_at,finished_at)
         SELECT $1,id,t,t+interval '5 minutes',t,t,t
         FROM checklist.transfer_grants, (SELECT clock_timestamp() AS t) ts
         WHERE upload_id=$2 LIMIT 1",
    )
    .bind(Uuid::new_v4()).bind(upload.upload_id).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    s3.store.lock().unwrap().insert(format!("staging/{}/{name}", upload.upload_id), bytes.to_vec());
    upload
}

async fn read_needs_you(m: &MeasuredFixture, key: &CursorKey, inm: Option<&str>) -> checklist_store_runtime::identity::BrowserResponse {
    let q = ReadQuery::parse(ReadKind::NeedsYou, Some("surface=requests")).unwrap();
    m.f.service.project_access().browser_rich(
        m.browser_request(),
        key,
        checklist_store_runtime::identity::BrowserReadSpec {
            path: ReadPath { kind: ReadKind::NeedsYou, project: None, object: None, item: None },
            query: &q,
            capability: BrowserCapability::NeedsYouRead,
            validator: inm,
            draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
        },
    ).await.unwrap()
}

#[checklist_test_pg::pg_test]
async fn s1_real_attachment_add_update_and_settlement_invalidate_all_views() {
    let m = MeasuredFixture::with_connections(8).await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    let s3 = start_mock_s3(&m).await;
    let commands = ObjectCommands::new(m.f.service.clone(), m.f.pool.clone(), s3.objects.clone());
    let att_q = ReadQuery::parse(ReadKind::Attachments, None).unwrap();

    let a0 = read_rich(&m, &key, rich_spec(ReadKind::Attachments, &selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, None)).await.unwrap();
    let ny0 = read_needs_you(&m, &key, None).await;
    let (_, t_tag0) = read_native_owner_tickets(&m, None).await;
    assert_eq!(body_json(&a0.body)["data"]["rows"].as_array().unwrap().len(), 0);

    // 1. Real attachment_add / upload_commit
    let bytes = b"hello real managed attachment";
    let upload = stage_attachment_upload(&m, &s3, "spec.txt", bytes).await;
    let add_args = json!({"task_id": m.ticket_id, "staged_upload": upload.upload_id, "name": "spec.txt", "expected_sha256": Digest::hash(bytes)});
    let signed_add = sign_command(&m.f, "attachment_add", Some(PROJECT), &add_args).await;
    let add_cmd = AttachmentCommand::add(add_args, signed_add.mutation().command_id.parse().unwrap()).unwrap();
    let added = commands.attachment(&m.f.owner.access_token, PROJECT, add_cmd, signed_add.mutation()).await.unwrap();
    let att_id = added["data"]["id"].as_str().unwrap().to_owned();

    let a1 = read_rich(&m, &key, rich_spec(ReadKind::Attachments, &selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, a0.etag.as_deref())).await.unwrap();
    let ny1 = read_needs_you(&m, &key, ny0.etag.as_deref()).await;
    let (t1, t_tag1) = read_native_owner_tickets(&m, Some(&t_tag0)).await;
    assert!(!a1.not_modified && body_json(&a1.body)["data"]["rows"].as_array().unwrap().len() == 1, "S1: upload_commit must invalidate Attachments");
    // This ticket has no request and the reader has no Needs You grant. A ticket-only
    // upload must not reveal a change through the requests-only list validator.
    assert!(ny1.not_modified, "S1: unrelated upload changed the request list");
    assert_eq!(ny1.etag, ny0.etag);
    assert_eq!(t1["tickets_page"]["tasks"][0]["attachment_count"], 1, "S1: upload_commit must invalidate native Read::Tickets");

    // 2. Real attachment_update (unlink + restore_link)
    let unlink_args = json!({"attachment_id": att_id, "action": "unlink"});
    let signed_un = sign_command(&m.f, "attachment_update", Some(PROJECT), &unlink_args).await;
    commands.attachment(&m.f.owner.access_token, PROJECT, AttachmentCommand::update(unlink_args).unwrap(), signed_un.mutation()).await.unwrap();
    let a2 = read_rich(&m, &key, rich_spec(ReadKind::Attachments, &selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, a1.etag.as_deref())).await.unwrap();
    let (t2, t_tag2) = read_native_owner_tickets(&m, Some(&t_tag1)).await;
    assert!(!a2.not_modified && body_json(&a2.body)["data"]["rows"].as_array().unwrap().is_empty(), "S1: attachment_update(unlink) must invalidate Attachments");
    assert_eq!(t2["tickets_page"]["tasks"][0]["attachment_count"], 0, "S1: attachment_update(unlink) must invalidate native Read::Tickets");

    let restore_args = json!({"attachment_id": att_id, "action": "restore_link"});
    let signed_rs = sign_command(&m.f, "attachment_update", Some(PROJECT), &restore_args).await;
    commands.attachment(&m.f.owner.access_token, PROJECT, AttachmentCommand::update(restore_args).unwrap(), signed_rs.mutation()).await.unwrap();
    let a3 = read_rich(&m, &key, rich_spec(ReadKind::Attachments, &selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, a2.etag.as_deref())).await.unwrap();
    let (t3, t_tag3) = read_native_owner_tickets(&m, Some(&t_tag2)).await;
    assert!(!a3.not_modified && body_json(&a3.body)["data"]["rows"].as_array().unwrap().len() == 1);
    assert_eq!(t3["tickets_page"]["tasks"][0]["attachment_count"], 1, "S1: attachment_update(restore_link) must invalidate native Read::Tickets");

    // 3. Real attachment_missing_settle (finish_settlement)
    let final_key: String = sqlx::query_scalar("SELECT object_key FROM checklist.objects WHERE id=$1")
        .bind(upload.object_id).fetch_one(&m.f.pool).await.unwrap();
    s3.store.lock().unwrap().remove(&final_key);
    let ny_before_settle = read_needs_you(&m, &key, None).await;
    let settle_args = json!({"attachment_id": att_id, "expected_revision": 3});
    let signed_set = sign_command(&m.f, "attachment_missing_settle", Some(PROJECT), &settle_args).await;
    commands.attachment(&m.f.owner.access_token, PROJECT, AttachmentCommand::settle_original(settle_args).unwrap(), signed_set.mutation()).await.unwrap();

    let a4 = read_rich(&m, &key, rich_spec(ReadKind::Attachments, &selector, Some(&m.ticket_id), &att_q, BrowserCapability::TicketDetailRead, a3.etag.as_deref())).await.unwrap();
    let ny_after_settle = read_needs_you(&m, &key, ny_before_settle.etag.as_deref()).await;
    let (t4, _) = read_native_owner_tickets(&m, Some(&t_tag3)).await;
    assert!(!a4.not_modified && body_json(&a4.body)["data"]["rows"][0]["availability"] == "original_missing", "S1: finish_settlement must invalidate Attachments");
    assert!(ny_after_settle.not_modified, "S1: unrelated settlement changed the request list");
    assert_eq!(ny_after_settle.etag, ny_before_settle.etag);
    assert!(t4.get("tickets_page").is_some(), "S1: finish_settlement must invalidate native Read::Tickets");
}

struct StaticStage;
impl StageReader for StaticStage {
    async fn load(&self, _: Caller<'_>, _: Scope<'_>, _: &str) -> Result<Stage, Error> {
        Ok(Stage { document: IMPORT_SOURCE.to_vec(), files: Vec::new() })
    }
}

struct OwnerAuth;
impl Authorize for OwnerAuth {
    async fn authorize(&self, _: &mut PgConnection, _: Caller<'_>, _: Scope<'_>, _: Access<'_>) -> Result<(), Error> {
        Ok(())
    }
}

async fn run_transfer_op(
    m: &MeasuredFixture,
    transfer: &ProjectTransfer,
    method: TransferMethod,
    args: &Value,
) -> Value {
    let signed = sign_command(&m.f, method.name(), Some(PROJECT), args).await;
    let rcpt: Receipt = transfer_api::submit(transfer, &m.f.owner.access_token, PROJECT, method, args, signed.mutation()).await.unwrap();
    let ReceiptOutcome::Operation(op) = rcpt.outcome else { panic!("expected queued transfer op") };
    let lane = WorkerLane { kind: "operation", machine_id: None, owner: Uuid::new_v4() };
    let lease = m.f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    let caller = Caller::Issuer { principal: OWNER_PRINCIPAL, id: OWNER_ID, kind: IssuerKind::OwnerDevice, generation: 1, authority_epoch: 1 };
    let scope = Scope::Project { id: PROJECT, grant_generation: 1 };
    let run: OperationRun = m.f.store.start_operation(caller, scope, op.id, &lease, &OwnerAuth).await.unwrap();
    transfer.finish(Input { method, caller, scope, run: &run, lease: &lease }, &OwnerAuth, &StaticStage).await.unwrap();
    let done = m.f.service.owner_receipt(&m.f.owner.access_token, Some(PROJECT), signed.mutation().command_id).await.unwrap();
    let ReceiptOutcome::Operation(op) = done.outcome else { panic!("expected finished op") };
    let OperationState::Succeeded(body) = op.state else { panic!("transfer op failed: {:?}", op.state) };
    match body {
        checklist_store_admission::ReceiptBody::Inline(v) => v,
        checklist_store_admission::ReceiptBody::Payload(id) => {
            let mut tx = m.f.pool.begin().await.unwrap();
            checklist_store_admission::read_receipt_payload(&mut tx, id).await.unwrap()
        }
    }
}

struct S6Snapshot {
    b_tix: String,
    b_tax: String,
    b_ep: String,
    b_comp: String,
    n_tax: String,
    n_ep: String,
}

async fn snapshot_s6_etags(m: &MeasuredFixture, key: &CursorKey, selector: &str) -> S6Snapshot {
    let tix_q = ReadQuery::parse(ReadKind::Tickets, None).unwrap();
    let tax_q = ReadQuery::parse(ReadKind::Taxonomy, None).unwrap();
    let ep_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let b_tix = read_rich(m, key, rich_spec(ReadKind::Tickets, selector, None, &tix_q, BrowserCapability::TicketsRead, None)).await.unwrap().etag.unwrap();
    let b_tax = read_rich(m, key, rich_spec(ReadKind::Taxonomy, selector, None, &tax_q, BrowserCapability::ProjectsRead, None)).await.unwrap().etag.unwrap();
    let b_ep = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &ep_q, BrowserCapability::EpicsRead, None)).await.unwrap().etag.unwrap();
    let b_comp = m.f.service.project_access().browser_compact(m.browser_request(), key, selector, &tix_q, None).await.unwrap().etag.unwrap();
    let n_tax = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Taxonomy(PROJECT), &json!({}), None).await.unwrap().etag;
    let n_ep = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Epics(PROJECT), &json!({}), None).await.unwrap().etag;
    S6Snapshot { b_tix, b_tax, b_ep, b_comp, n_tax, n_ep }
}

async fn assert_s6_all_invalidated(m: &MeasuredFixture, key: &CursorKey, selector: &str, snap: &S6Snapshot, phase: &str) {
    let tix_q = ReadQuery::parse(ReadKind::Tickets, None).unwrap();
    let tax_q = ReadQuery::parse(ReadKind::Taxonomy, None).unwrap();
    let ep_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let bt = read_rich(m, key, rich_spec(ReadKind::Tickets, selector, None, &tix_q, BrowserCapability::TicketsRead, Some(&snap.b_tix))).await.unwrap();
    let btax = read_rich(m, key, rich_spec(ReadKind::Taxonomy, selector, None, &tax_q, BrowserCapability::ProjectsRead, Some(&snap.b_tax))).await.unwrap();
    let bep = read_rich(m, key, rich_spec(ReadKind::Epics, selector, None, &ep_q, BrowserCapability::EpicsRead, Some(&snap.b_ep))).await.unwrap();
    let bc = m.f.service.project_access().browser_compact(m.browser_request(), key, selector, &tix_q, Some(&snap.b_comp)).await.unwrap();
    let ntax = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Taxonomy(PROJECT), &json!({}), Some(&snap.n_tax)).await.unwrap();
    let nep = m.f.service.read_project_resource_conditional(&m.f.owner.access_token, Read::Epics(PROJECT), &json!({}), Some(&snap.n_ep)).await.unwrap();
    assert!(!bt.not_modified, "S6 {phase}: browser Tickets");
    assert!(!btax.not_modified, "S6 {phase}: browser Taxonomy");
    assert!(!bep.not_modified, "S6 {phase}: browser Epics");
    assert!(!bc.not_modified, "S6 {phase}: browser compact Tickets");
    assert_ne!(ntax.data, Value::Null, "S6 {phase}: native Taxonomy");
    assert_ne!(nep.data, Value::Null, "S6 {phase}: native Epics");
}

#[checklist_test_pg::pg_test]
async fn s6_import_commit_and_rollback_invalidate_projections_taxonomy_and_epics() {
    let m = MeasuredFixture::new().await;
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1) ON CONFLICT DO NOTHING")
        .bind(PROJECT).execute(&m.f.pool).await.unwrap();
    let transfer = ProjectTransfer::new(m.f.store.clone(), m.f.service.clone());
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();

    let preview_args = json!({
        "source_format": "checklist-project/1", "source_namespace": "s6-ns",
        "staged_upload": "stage-fixture", "epic_id": "epic-cache-1",
    });
    let preview = run_transfer_op(&m, &transfer, TransferMethod::Preview, &preview_args).await;
    let before_commit = snapshot_s6_etags(&m, &key, &selector).await;

    let commit_args = json!({
        "source_format": "checklist-project/1", "source_namespace": "s6-ns",
        "staged_upload": "stage-fixture", "epic_id": "epic-cache-1",
        "expected_revision": preview["destination_revision"], "preview_digest": preview["preview_digest"],
    });
    let committed = run_transfer_op(&m, &transfer, TransferMethod::Commit, &commit_args).await;
    assert_s6_all_invalidated(&m, &key, &selector, &before_commit, "import_commit").await;

    let before_rollback = snapshot_s6_etags(&m, &key, &selector).await;
    let rollback_args = json!({"receipt_id": committed["receipt_id"], "expected_revision": 1});
    run_transfer_op(&m, &transfer, TransferMethod::Rollback, &rollback_args).await;
    assert_s6_all_invalidated(&m, &key, &selector, &before_rollback, "import_rollback").await;
}
