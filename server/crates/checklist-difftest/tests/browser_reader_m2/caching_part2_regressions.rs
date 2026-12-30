//! CL-694 Part 2 pre-merge review regressions: S2, S3, S4, S5, S7, S8 on live PG 19.

use super::caching_fixture::MeasuredFixture;
use super::caching_part2::{body_json, owner_write, read_rich, rich_spec};
use super::fixtures::{Key, OWNER_PRINCIPAL, PROJECT, machine_approval, sign_command};
use checklist_domain::browser_selector;
use checklist_domain::identity::{BrowserCapability, Permission};
use checklist_store_admission::{OperationState, ReceiptOutcome, queues::WorkerLane};
use checklist_store_events::finish_transaction;
use checklist_store_projects::{Actor, Read};
use checklist_store_runtime::{
    activity::CursorKey,
    identity::{
        BrowserProjection,
        browser_protocol::{ReadKind, ReadQuery},
    },
};
use checklist_store_triage::TriageWrite;
use serde_json::{Value, json};
use uuid::Uuid;

async fn read_native_projects(m: &MeasuredFixture, args: &Value, inm: Option<&str>) -> (Value, String) {
    let view = m
        .f
        .service
        .read_project_resource_conditional(&m.f.owner.access_token, Read::Projects, args, inm)
        .await
        .unwrap();
    (view.data, view.etag)
}

pub(super) async fn read_native_owner_tickets(m: &MeasuredFixture, inm: Option<&str>) -> (Value, String) {
    let args = json!({
        "view": {"surface": "tickets", "status_filter": "all", "tag_filter": "all",
                 "group_by": "status", "order_by": "manual"},
        "http_summary": inm.unwrap_or(""),
    });
    let view = m
        .f
        .service
        .read_project_resource_conditional(&m.f.owner.access_token, Read::Tickets(Some(PROJECT)), &args, inm)
        .await
        .unwrap();
    let etag = view.data["_http_ticket_etag"].as_str().unwrap().to_owned();
    (view.data, etag)
}

fn find_project<'a>(data: &'a Value, id: &str) -> &'a Value {
    data["projects"]
        .as_array()
        .unwrap()
        .iter()
        .find(|p| p["id"] == id)
        .unwrap()
}

async fn create_triage(m: &MeasuredFixture, name: &str) -> String {
    let actor = Actor {
        principal: OWNER_PRINCIPAL.into(),
        issuer: m.f.owner.issuer_id.clone(),
        generation: 1,
        key_version: 1,
        command_id: Uuid::new_v4().to_string(),
        proof: None,
    };
    let mut tx = m.f.pool.begin().await.unwrap();
    let mut write = TriageWrite { project: PROJECT, actor: &actor, events: Vec::new() };
    let id = write.create(&mut tx, name, json!({"purpose": ""})).await.unwrap();
    finish_transaction(tx, write.events, false).await.unwrap();
    id
}

#[checklist_test_pg::pg_test]
async fn s2_native_projects_invalidates_on_task_epic_and_triage_create() {
    let m = MeasuredFixture::new().await;
    let (data0, tag0) = read_native_projects(&m, &json!({}), None).await;
    let (_, compact0) = read_native_projects(&m, &json!({"detail_level": "compact"}), None).await;
    assert_eq!(find_project(&data0, PROJECT)["next_number"], 2);
    let (hit, _) = read_native_projects(&m, &json!({}), Some(&tag0)).await;
    assert_eq!(hit, Value::Null, "unchanged full projects should 304");

    owner_write(&m, "task_create", &json!({"title": "S2 task", "kind": "work", "epic_id": "epic-cache-1"})).await;
    let (data1, tag1) = read_native_projects(&m, &json!({}), Some(&tag0)).await;
    assert_ne!(data1, Value::Null, "S2: task_create must invalidate full Read::Projects");
    assert_eq!(find_project(&data1, PROJECT)["next_number"], 3);
    let (compact_hit, _) = read_native_projects(&m, &json!({"detail_level": "compact"}), Some(&compact0)).await;
    assert_eq!(compact_hit, Value::Null, "compact Read::Projects omits counters and stays 304");

    owner_write(&m, "epic_create", &json!({"name": "S2 epic"})).await;
    let (data2, tag2) = read_native_projects(&m, &json!({}), Some(&tag1)).await;
    assert_ne!(data2, Value::Null, "S2: epic_create must invalidate full Read::Projects");
    assert_eq!(find_project(&data2, PROJECT)["next_epic_number"], 3);

    create_triage(&m, "S2 triage").await;
    let (data3, _) = read_native_projects(&m, &json!({}), Some(&tag2)).await;
    assert_ne!(data3, Value::Null, "S2: triage_create must invalidate full Read::Projects");
    assert_eq!(find_project(&data3, PROJECT)["next_triage_number"], 2);
}

async fn bind_owner_workspace(m: &MeasuredFixture, machine_id: &str, label: &str) {
    let existing: Option<Uuid> = sqlx::query_scalar(
        "SELECT challenge_id FROM checklist.owner_proofs WHERE project_id=$1 LIMIT 1",
    )
    .bind(PROJECT)
    .fetch_optional(&m.f.pool)
    .await
    .unwrap();
    let challenge = match existing {
        Some(id) => id,
        None => {
            owner_write(m, "task_create", &json!({"title": "S3 proof seed", "kind": "work", "epic_id": "epic-cache-1"})).await;
            sqlx::query_scalar("SELECT challenge_id FROM checklist.owner_proofs WHERE project_id=$1 LIMIT 1")
                .bind(PROJECT)
                .fetch_one(&m.f.pool)
                .await
                .unwrap()
        }
    };
    sqlx::query(
        "INSERT INTO checklist.owner_workspaces
           (project_id,revision,machine_id,machine_generation,machine_grant_generation,
            incarnation,authority_epoch,root_ref,root_fingerprint,label,owner_proof_id)
         SELECT $1,1,m.id,m.generation,g.generation,i.incarnation,i.authority_epoch,$3,
                decode(repeat('ee',32),'hex'),$4,$5
         FROM checklist.issuer_bindings m
         JOIN checklist.project_grants g ON g.project_id=$1 AND g.issuer_id=m.id
         CROSS JOIN checklist.installation i
         WHERE m.id=$2 AND i.singleton
         ON CONFLICT (project_id) DO UPDATE SET
            revision=checklist.owner_workspaces.revision+1,
            machine_id=EXCLUDED.machine_id,
            machine_generation=EXCLUDED.machine_generation,
            machine_grant_generation=EXCLUDED.machine_grant_generation,
            label=EXCLUDED.label,
            owner_proof_id=EXCLUDED.owner_proof_id",
    )
    .bind(PROJECT).bind(machine_id).bind(Uuid::new_v4()).bind(label).bind(challenge)
    .execute(&m.f.pool).await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn s3_owner_projects_and_tickets_invalidate_on_machine_and_grant_revocation() {
    let m = MeasuredFixture::new().await;
    bind_owner_workspace(&m, &m.machine_issuer, "Mac Alpha").await;
    let (p0, p_tag0) = read_native_projects(&m, &json!({}), None).await;
    assert_eq!(find_project(&p0, PROJECT)["workspace_label"], "Mac Alpha");
    let (t0, t_tag0) = read_native_owner_tickets(&m, None).await;
    assert_eq!(find_project(&t0["tickets_page"], PROJECT)["workspace_label"], "Mac Alpha");
    assert_eq!(read_native_projects(&m, &json!({}), Some(&p_tag0)).await.0, Value::Null);
    assert_eq!(read_native_owner_tickets(&m, Some(&t_tag0)).await.0, json!({"_http_ticket_etag": t_tag0}));

    let grant_args = json!({"project_id": PROJECT, "issuer_id": m.machine_issuer});
    let signed = sign_command(&m.f, "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke", Some(PROJECT), &grant_args).await;
    m.f.service.revoke_grant(&m.f.owner.access_token, signed.mutation(), PROJECT, &m.machine_issuer).await.unwrap();

    let (p1, _) = read_native_projects(&m, &json!({}), Some(&p_tag0)).await;
    let (t1, _) = read_native_owner_tickets(&m, Some(&t_tag0)).await;
    assert_ne!(p1, Value::Null, "S3: machine grant revocation must invalidate Read::Projects");
    assert!(find_project(&p1, PROJECT).get("workspace_label").is_none());
    assert!(t1.get("tickets_page").is_some(), "S3: machine grant revocation must invalidate owner Read::Tickets");
    assert!(find_project(&t1["tickets_page"], PROJECT).get("workspace_label").is_none());

    let key2 = Key::new();
    let mut approval2 = machine_approval(Permission::Write);
    approval2.workspaces[0].id = "ws-s3-second".into();
    let machine2 = m.f.enroll_approved_machine("machine-s3-second", &key2, approval2).await;
    bind_owner_workspace(&m, &machine2.issuer_id, "Mac Beta").await;
    let (p2, p_tag2) = read_native_projects(&m, &json!({}), None).await;
    let (t2, t_tag2) = read_native_owner_tickets(&m, None).await;
    assert_eq!(find_project(&p2, PROJECT)["workspace_label"], "Mac Beta");
    assert_eq!(find_project(&t2["tickets_page"], PROJECT)["workspace_label"], "Mac Beta");

    let rev_args = json!({"issuer_id": machine2.issuer_id});
    let signed_rev = sign_command(&m.f, "POST /v1/auth/issuers/{id}/revoke", None, &rev_args).await;
    m.f.service.revoke_issuer(&m.f.owner.access_token, signed_rev.mutation(), &machine2.issuer_id).await.unwrap();

    let (p3, _) = read_native_projects(&m, &json!({}), Some(&p_tag2)).await;
    let (t3, _) = read_native_owner_tickets(&m, Some(&t_tag2)).await;
    assert_ne!(p3, Value::Null, "S3: machine issuer revocation must invalidate Read::Projects");
    assert!(find_project(&p3, PROJECT).get("workspace_label").is_none());
    assert!(t3.get("tickets_page").is_some(), "S3: machine issuer revocation must invalidate owner Read::Tickets");
}

#[checklist_test_pg::pg_test]
async fn s4_browser_triages_invalidates_on_tag_edit_and_tag_retire() {
    let m = MeasuredFixture::new().await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    owner_write(&m, "tag_create", &json!({"name": "OldTag", "color": "teal"})).await;
    let tag_id: String = sqlx::query_scalar("SELECT id::text FROM checklist.tags WHERE project_id=$1 AND name='OldTag'")
        .bind(PROJECT).fetch_one(&m.f.pool).await.unwrap();
    owner_write(&m, "task_edit", &json!({"task_id": m.ticket_id, "expected_revision": 1, "patch": {"tag_ids": [tag_id]}})).await;
    let triage_id = create_triage(&m, "Tag Triage").await;
    sqlx::query("INSERT INTO checklist.triage_memberships (project_id,id,revision,triage_id,task_id,joined_at) VALUES ($1,'tm-s4',1,$2,$3,clock_timestamp())")
        .bind(PROJECT).bind(&triage_id).bind(&m.ticket_id).execute(&m.f.pool).await.unwrap();

    let q_str = format!("triage_id={triage_id}");
    let q = ReadQuery::parse(ReadKind::Triages, Some(&q_str)).unwrap();
    let r0 = read_rich(&m, &key, rich_spec(ReadKind::Triages, &selector, None, &q, BrowserCapability::TicketsRead, None)).await.unwrap();
    let tag0 = r0.etag.unwrap();
    assert_eq!(body_json(&r0.body)["data"]["rows"][0]["tags"][0]["name"], "OldTag");

    owner_write(&m, "tag_edit", &json!({"tag_id": tag_id, "expected_revision": 1, "name": "NewTag"})).await;
    let r1 = read_rich(&m, &key, rich_spec(ReadKind::Triages, &selector, None, &q, BrowserCapability::TicketsRead, Some(&tag0))).await.unwrap();
    assert!(!r1.not_modified, "S4: tag_edit must invalidate browser_rich(Triages)");
    assert_eq!(body_json(&r1.body)["data"]["rows"][0]["tags"][0]["name"], "NewTag");
    let tag1 = r1.etag.unwrap();

    owner_write(&m, "tag_retire", &json!({"tag_id": tag_id, "expected_revision": 2})).await;
    let r2 = read_rich(&m, &key, rich_spec(ReadKind::Triages, &selector, None, &q, BrowserCapability::TicketsRead, Some(&tag1))).await.unwrap();
    assert!(!r2.not_modified, "S4: tag_retire must invalidate browser_rich(Triages)");
}

#[checklist_test_pg::pg_test]
async fn s5_browser_relations_invalidates_on_relation_import() {
    let m = MeasuredFixture::new().await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    owner_write(&m, "task_create", &json!({"title": "Target ticket", "kind": "work", "epic_id": "epic-cache-1"})).await;
    let target_id: String = sqlx::query_scalar("SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND title='Target ticket'")
        .bind(PROJECT).fetch_one(&m.f.pool).await.unwrap();

    let rel_q = ReadQuery::parse(ReadKind::Relations, None).unwrap();
    let r0 = read_rich(&m, &key, rich_spec(ReadKind::Relations, &selector, Some(&m.ticket_id), &rel_q, BrowserCapability::TicketDetailRead, None)).await.unwrap();
    let tag0 = r0.etag.unwrap();
    assert_eq!(body_json(&r0.body)["data"]["rows"].as_array().unwrap().len(), 0);

    let import_args = json!({
        "expected_revision": 1,
        "relations": [{"id": Uuid::new_v4(), "source_task_id": m.ticket_id, "target_task_id": target_id, "relation": "depends_on", "required": true}],
    });
    let signed = sign_command(&m.f, "relation_import", Some(PROJECT), &import_args).await;
    let rcpt = m.f.service.write_project_resource(&m.f.owner.access_token, "relation_import", Some(PROJECT), &import_args, signed.mutation()).await.unwrap();
    let ReceiptOutcome::Operation(op) = rcpt.outcome else { panic!("expected queued relation_import: {:?}", rcpt.outcome) };
    let lane = WorkerLane { kind: "operation", machine_id: None, owner: Uuid::new_v4() };
    let lease = m.f.store.claim_jobs(&lane, 1).await.unwrap().pop().unwrap();
    checklist_store_runtime::base::fixture::run_project_operation(&m.f.service, &lease).await.unwrap();
    let done = m.f.service.project_operation(&m.f.owner.access_token, op.id).await.unwrap();
    assert!(matches!(done.outcome, ReceiptOutcome::Operation(ref o) if matches!(o.state, OperationState::Succeeded(_))), "relation_import failed: {:?}", done.outcome);

    let r1 = read_rich(&m, &key, rich_spec(ReadKind::Relations, &selector, Some(&m.ticket_id), &rel_q, BrowserCapability::TicketDetailRead, Some(&tag0))).await.unwrap();
    assert!(!r1.not_modified, "S5: relation_import must invalidate browser_rich(Relations)");
    assert_eq!(body_json(&r1.body)["data"]["rows"].as_array().unwrap().len(), 1);
}

#[checklist_test_pg::pg_test]
async fn s7_cursor_key_rotation_invalidates_cursor_bearing_browser_routes() {
    let m = MeasuredFixture::new().await;
    owner_write(&m, "task_create", &json!({"title": "Page two ticket", "kind": "work", "epic_id": "epic-cache-1"})).await;
    let key_a = CursorKey::new(1, [77; 32]);
    let key_b = CursorKey::new(1, [88; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();

    // 1. /v1/workspace/bootstrap (carries event_cursor)
    let boot_a = m.f.service.project_access().browser_read(m.browser_request(), &key_a, BrowserProjection::Bootstrap, false, None).await.unwrap();
    let boot_tag_a = boot_a.etag.unwrap();
    let boot_hit = m.f.service.project_access().browser_read(m.browser_request(), &key_a, BrowserProjection::Bootstrap, false, Some(&boot_tag_a)).await.unwrap();
    assert!(boot_hit.not_modified);
    let boot_rot = m.f.service.project_access().browser_read(m.browser_request(), &key_b, BrowserProjection::Bootstrap, false, Some(&boot_tag_a)).await.unwrap();
    assert!(!boot_rot.not_modified, "S7: CursorKey rotation must invalidate /v1/workspace/bootstrap");
    assert_ne!(boot_rot.etag.as_deref(), Some(boot_tag_a.as_str()));

    // 2. Multi-page browser_rich(Tickets, limit=1) carries next_cursor
    let q_paged = ReadQuery::parse(ReadKind::Tickets, Some("limit=1")).unwrap();
    let rich_a = read_rich(&m, &key_a, rich_spec(ReadKind::Tickets, &selector, None, &q_paged, BrowserCapability::TicketsRead, None)).await.unwrap();
    assert_eq!(body_json(&rich_a.body)["data"]["tickets_page"]["has_more"], true);
    let rich_tag_a = rich_a.etag.unwrap();
    let rich_rot = read_rich(&m, &key_b, rich_spec(ReadKind::Tickets, &selector, None, &q_paged, BrowserCapability::TicketsRead, Some(&rich_tag_a))).await.unwrap();
    assert!(!rich_rot.not_modified, "S7: CursorKey rotation must invalidate multi-page browser_rich");

    // 3. Multi-page browser_compact(Tickets, limit=1) carries next_cursor
    let comp_a = m.f.service.project_access().browser_compact(m.browser_request(), &key_a, &selector, &q_paged, None).await.unwrap();
    assert_eq!(body_json(&comp_a.body)["data"]["has_more"], true);
    let comp_tag_a = comp_a.etag.unwrap();
    let comp_rot = m.f.service.project_access().browser_compact(m.browser_request(), &key_b, &selector, &q_paged, Some(&comp_tag_a)).await.unwrap();
    assert!(!comp_rot.not_modified, "S7: CursorKey rotation must invalidate multi-page browser_compact");

    // 4. Cursorless single-page route remains restart-resilient (304 across CursorKey rotation)
    let ep_q = ReadQuery::parse(ReadKind::Epics, None).unwrap();
    let ep_a = read_rich(&m, &key_a, rich_spec(ReadKind::Epics, &selector, None, &ep_q, BrowserCapability::EpicsRead, None)).await.unwrap();
    assert_eq!(body_json(&ep_a.body)["data"]["has_more"], false);
    let ep_rot = read_rich(&m, &key_b, rich_spec(ReadKind::Epics, &selector, None, &ep_q, BrowserCapability::EpicsRead, ep_a.etag.as_deref())).await.unwrap();
    assert!(ep_rot.not_modified, "cursorless single-page route should stay 304 across key rotation");
}

async fn seed_session_message_and_assignment(m: &MeasuredFixture) -> (String, String) {
    let sender = "session-s8-sender".to_owned();
    let recip = "session-s8-recip".to_owned();
    for (sid, label) in [(&sender, "Alpha Agent"), (&recip, "Recip Agent")] {
        sqlx::query(
            "INSERT INTO checklist.sessions (id,provider,state,revision,authorization_generation,machine_id,details,last_seen)
             VALUES ($1,'claude','active',1,1,$2,jsonb_build_object('label',$3::text),clock_timestamp())",
        )
        .bind(sid).bind(&m.machine_issuer).bind(label).execute(&m.f.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.session_projects (project_id,session_id,generation,status,inbox_ordinal)
             VALUES ($1,$2,1,'active',0)",
        )
        .bind(PROJECT).bind(sid).execute(&m.f.pool).await.unwrap();
    }
    sqlx::query("UPDATE checklist.tickets SET assigned_session_id=$2 WHERE project_id=$1 AND id=$3")
        .bind(PROJECT).bind(&sender).bind(&m.ticket_id).execute(&m.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.messages (project_id,id,revision,task_id,author,author_kind,author_session_id,origin,kind,effective_audience,body,details,created_at)
         VALUES ($1,'msg-s8',1,$2,$3,'worker',$3,'agent','note','all','Hello from Alpha','{}',clock_timestamp())",
    )
    .bind(PROJECT).bind(&m.ticket_id).bind(&sender).execute(&m.f.pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.deliveries (project_id,id,revision,message_id,recipient_session_id,recipient_generation,state,created_at,updated_at,external_outcome)
         VALUES ($1,'del-s8',1,'msg-s8',$2,1,'queued',clock_timestamp(),clock_timestamp(),'never_dispatched')",
    )
    .bind(PROJECT).bind(&recip).execute(&m.f.pool).await.unwrap();
    (sender, recip)
}

async fn read_received(
    m: &MeasuredFixture,
    key: &CursorKey,
    recip: &str,
    q: &ReadQuery,
    inm: Option<&str>,
) -> checklist_store_runtime::identity::BrowserResponse {
    m.f.service
        .project_access()
        .browser_rich(
            m.browser_request(),
            key,
            checklist_store_runtime::identity::BrowserReadSpec {
                path: checklist_store_runtime::identity::browser_protocol::ReadPath {
                    kind: ReadKind::Received,
                    project: None,
                    object: Some(recip),
                    item: None,
                },
                query: q,
                capability: BrowserCapability::AgentsRead,
                validator: inm,
                draft_readiness: |_, _, _, _| Box::pin(async { Ok(true) }),
            },
        )
        .await
        .unwrap()
}

#[checklist_test_pg::pg_test]
async fn s8_session_label_update_invalidates_history_received_and_ticket_detail() {
    let m = MeasuredFixture::new().await;
    let key = CursorKey::new(1, [77; 32]);
    let selector = browser_selector::encode(PROJECT).unwrap();
    let (sender, recip) = seed_session_message_and_assignment(&m).await;

    let hist_q = ReadQuery::parse(ReadKind::History, Some("task_id=ticket-cache-1")).unwrap();
    let recv_q_str = format!("project_id={selector}");
    let recv_q = ReadQuery::parse(ReadKind::Received, Some(&recv_q_str)).unwrap();
    let tix_q = ReadQuery::parse(ReadKind::Ticket, None).unwrap();

    let h0 = read_rich(&m, &key, rich_spec(ReadKind::History, &selector, None, &hist_q, BrowserCapability::TicketDetailRead, None)).await.unwrap();
    let r0 = read_received(&m, &key, &recip, &recv_q, None).await;
    let d0 = read_rich(&m, &key, rich_spec(ReadKind::Ticket, &selector, Some(&m.ticket_id), &tix_q, BrowserCapability::TicketDetailRead, None)).await.unwrap();
    assert_eq!(body_json(&h0.body)["data"]["rows"][0]["actor"], "Alpha Agent");
    assert_eq!(body_json(&r0.body)["data"]["rows"][0]["sender"], "Alpha Agent");
    assert_eq!(body_json(&d0.body)["data"]["item"]["summary"]["planned_assignee"], "Alpha Agent");

    sqlx::query("UPDATE checklist.sessions SET revision=revision+1,details=jsonb_build_object('label','Beta Agent') WHERE id=$1")
        .bind(&sender).execute(&m.f.pool).await.unwrap();

    let h1 = read_rich(&m, &key, rich_spec(ReadKind::History, &selector, None, &hist_q, BrowserCapability::TicketDetailRead, h0.etag.as_deref())).await.unwrap();
    let r1 = read_received(&m, &key, &recip, &recv_q, r0.etag.as_deref()).await;
    let d1 = read_rich(&m, &key, rich_spec(ReadKind::Ticket, &selector, Some(&m.ticket_id), &tix_q, BrowserCapability::TicketDetailRead, d0.etag.as_deref())).await.unwrap();
    assert!(!h1.not_modified && body_json(&h1.body)["data"]["rows"][0]["actor"] == "Beta Agent", "S8: History");
    assert!(!r1.not_modified && body_json(&r1.body)["data"]["rows"][0]["sender"] == "Beta Agent", "S8: Received");
    assert!(!d1.not_modified && body_json(&d1.body)["data"]["item"]["summary"]["planned_assignee"] == "Beta Agent", "S8: Ticket detail");
}
