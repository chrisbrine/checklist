//! Owner Activity and Overview through the real workspace router and an isolated store.

pub(crate) use checklist_difftest_support::identity as identity_fixture;

use axum::{Json, response::IntoResponse};
use checklist_api_identity::owner_workspace as owner_inbox;
use checklist_api_registry::registry::{Access, deployment_routes};
use checklist_domain::identity::Permission;
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_runtime::owner_inbox::WorkspaceCursorKey;
use checklist_store_runtime::projects::Read;
use identity_fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT};
use reqwest::{Client, StatusCode, Url};
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "activity.rs"]
mod activity;
#[path = "activity_multipage.rs"]
mod activity_multipage;
use activity::{Reader, data, open_seeded, revoke_other_owner};

#[test]
fn owner_projections_use_existing_deployment_routes() {
    let routes = deployment_routes().unwrap();
    for path in ["/v1/workspace", "/v1/projects/{project_id}/epics"] {
        assert!(routes.iter().any(|r| r.method == "GET" && r.path == path && r.access == Access::Client));
    }
}

#[checklist_test_pg::pg_test]
async fn owner_epic_catalog_filters_before_paging_and_fences_progress_changes() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("epics.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let active = json!({"text":"match","archived":false,"limit":1});
    let first = epics(&fixture, PROJECT, &active).await.unwrap();
    let row = &first["groups"][0];
    assert_eq!(row["id"], "active-1");
    assert_eq!(row["ticket_count"], 2);
    assert_eq!(row["completed_count"], 1);
    assert!(row.get("members").is_none() && row.get("brief").is_none());
    let archived = epics(&fixture, PROJECT, &json!({"text":"match","archived":true}))
        .await
        .unwrap();
    assert_eq!(archived["groups"][0]["id"], "archived-epic");
    let exact = epics(&fixture, PROJECT, &json!({"epic_id":"active-1"}))
        .await
        .unwrap();
    assert_eq!(exact["groups"][0]["brief"], "Exact brief");
    assert_eq!(exact["groups"][0]["members"].as_array().unwrap().len(), 2);
    check_epic_fences(&fixture, active, first["next_cursor"].clone()).await;
}

async fn check_epic_fences(fixture: &Fixture, mut query: Value, cursor: Value) {
    query["cursor"] = cursor;
    let second = epics(fixture, PROJECT, &query).await.unwrap();
    assert_eq!(second["groups"][0]["id"], "active-2");
    assert_eq!(second["groups"][0]["name"].as_str().unwrap().len(), 200);
    assert_eq!(second["groups"][0]["key"].as_str().unwrap().len(), 128);
    for (key, value) in [
        ("text", json!("Different text")),
        ("archived", json!(true)),
        ("limit", json!(2)),
    ] {
        let mut changed = query.clone();
        changed[key] = value;
        check_epic_error(fixture, PROJECT, &changed, "CURSOR_RESET").await;
    }
    check_epic_error(fixture, OTHER_PROJECT, &query, "CURSOR_RESET").await;
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='done' WHERE project_id=$1 AND id='active-ticket'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    check_epic_error(fixture, PROJECT, &query, "CURSOR_RESET").await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    check_epic_error(
        fixture,
        PROJECT,
        &json!({"projection":"summary"}),
        "FORBIDDEN",
    )
    .await;
}

async fn check_epic_error(fixture: &Fixture, project: &str, args: &Value, expected: &str) {
    let result = epics(fixture, project, args).await;
    assert!(matches!(result,
        Err(checklist_store_runtime::projects::ReadError::Auth(error)) if error.code()==expected));
}

async fn epics(
    fixture: &Fixture,
    project: &str,
    args: &Value,
) -> Result<Value, checklist_store_runtime::projects::ReadError> {
    fixture
        .service
        .read_project_resource(&fixture.owner.access_token, Read::Epics(project), args)
        .await
        .map(|view| view.data)
}

#[checklist_test_pg::pg_test]
async fn owner_overview_groups_use_exact_scope_eligibility_and_completion_cutoff() {
    let (fixture, read, server) = open_seeded(include_str!("overview.sql")).await;
    let params = [
        ("surface", "overview"),
        ("project_id", PROJECT),
        ("since", "2026-12-01T00:00:00Z"),
    ];
    let data = data(read.fetch(params).await).await;
    assert_eq!(
        data["groups"]["project_counts"]["rows"][0]["ticket_count"],
        5
    );
    assert_eq!(data["groups"]["needs_pickup"]["total"], 2);
    assert_eq!(
        data["groups"]["needs_review"]["rows"][0]["id"],
        "review-ticket"
    );
    assert_eq!(data["groups"]["recent_reviews"]["total"], 3);
    assert_eq!(
        data["groups"]["recent_reviews"]["rows"][0]["id"],
        "review-4"
    );
    assert_eq!(
        data["groups"]["completed_since"]["rows"][0]["id"],
        "done-ticket"
    );
    assert_eq!(
        data["groups"]["completed_since"]["rows"][1]["id"],
        "imported-done"
    );
    check_overview_pages(&fixture, &read).await;
    check_project_counts(&fixture, &read).await;
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let foreign = read
        .fetch([("surface", "overview"), ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    server.abort();
}

async fn check_project_counts(fixture: &Fixture, read: &Reader) {
    let query = [("surface", "project_counts"), ("limit", "1")];
    let first = data(read.fetch(query).await).await;
    assert_eq!(first["total"], 2);
    let cursor = first["next_cursor"].as_str().unwrap();
    let next = [query[0], query[1], ("cursor", cursor)];
    let second = data(read.fetch(next).await).await;
    assert_eq!(second["rows"][0]["project_id"], OTHER_PROJECT);
    assert_eq!(second["rows"][0]["ticket_count"], 1);
    sqlx::query(
        "UPDATE checklist.tickets SET archived=true WHERE project_id=$1 AND id='pickup-old'",
    )
    .bind(PROJECT)
    .execute(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(read.fetch(next).await.status(), StatusCode::CONFLICT);
}

async fn check_overview_pages(fixture: &Fixture, read: &Reader) {
    let first = data(
        read.fetch([("surface", "needs_pickup"), ("limit", "1")])
            .await,
    )
    .await;
    assert_eq!(first["total"], 3);
    let next = first["next_cursor"].as_str().unwrap();
    let mismatched = read
        .fetch([
            ("surface", "recent_reviews"),
            ("limit", "1"),
            ("cursor", next),
        ])
        .await;
    assert_eq!(mismatched.status(), StatusCode::CONFLICT);
    let next_query = [
        ("surface", "needs_pickup"),
        ("limit", "1"),
        ("cursor", next),
    ];
    let second = data(read.fetch(next_query).await).await;
    assert_ne!(second["rows"][0]["id"], first["rows"][0]["id"]);
    assert!(second["previous_cursor"].is_string());
    sqlx::query("UPDATE checklist.tickets SET title='Changed fixture row' WHERE project_id=$1 AND id='pickup-new'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(read.fetch(next_query).await.status(), StatusCode::CONFLICT);
}

#[checklist_test_pg::pg_test]
async fn owner_admission_reads_only_original_device_receipts_and_live_queues() {
    let (fixture, read, server) = open_seeded(include_str!("admission.sql")).await;
    let query = [("surface", "admission"), ("project_id", PROJECT)];
    let scoped = data(read.fetch(query).await).await;
    assert_eq!(scoped["write_admission"], "writable");
    assert_eq!(scoped["pending_count"], 1);
    assert_eq!(
        scoped["pending"][0]["command_id"],
        "5ccbcdb8-6ff4-4549-927d-8febad0af345"
    );
    assert_eq!(
        scoped["last_change"]["command_id"],
        "5ccbcdb8-6ff4-4549-927d-8febad0af344"
    );
    check_admission_fences(&fixture, &read).await;
    server.abort();
}

async fn check_admission_fences(fixture: &Fixture, read: &Reader) {
    let global = [("surface", "admission")];
    assert_eq!(data(read.fetch(global).await).await["pending_count"], 2);
    let machine = read.machine_reader(fixture).await;
    assert_eq!(machine.fetch(global).await.status(), StatusCode::FORBIDDEN);
    revoke_other_owner(fixture).await;
    let foreign = read.fetch([global[0], ("project_id", OTHER_PROJECT)]).await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
    sqlx::query("UPDATE checklist.installation SET admission_mode='read_only'")
        .execute(&fixture.pool)
        .await
        .unwrap();
    let current = data(read.fetch(global).await).await;
    assert_eq!(current["write_admission"], "read_only");
    assert_eq!(current["pending_count"], 1);
}

#[checklist_test_pg::pg_test]
async fn owner_request_search_matches_scoped_text_before_pagination() {
    let (fixture, read, server) = open_seeded(include_str!("request_search.sql")).await;
    let query = [
        ("surface", "requests"),
        ("text", "straße"),
        ("project_id", PROJECT),
        ("limit", "1"),
    ];
    let first = data(read.fetch(query).await).await;
    let inbox = &first["owner_inbox"];
    assert_eq!(inbox["total"], 2);
    assert_eq!(inbox["rows"][0]["id"], "b-title");
    let cursor = ("cursor", inbox["next_cursor"].as_str().unwrap());
    let next = [query[0], query[1], query[2], query[3], cursor];
    let second = data(read.fetch(next).await).await;
    assert_eq!(second["owner_inbox"]["rows"][0]["id"], "c-message");
    let answered = data(
        read.fetch([
            query[0],
            query[1],
            query[2],
            ("owner_inbox_status", "answered"),
        ])
        .await,
    )
    .await;
    assert_eq!(answered["owner_inbox"]["rows"][0]["id"], "d-response");
    assert_eq!(answered["owner_inbox"]["actionable_count"], 0);
    check_request_search_fences(&fixture, &read, next).await;
    server.abort();
}

async fn check_request_search_fences(
    fixture: &Fixture,
    read: &Reader,
    next: [(&str, &str); 5],
) {
    let changed = [next[0], ("text", "Unmatched"), next[2], next[3], next[4]];
    assert_eq!(read.fetch(changed).await.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.messages SET body='Changed message' WHERE project_id=$1 AND id='visible-message'")
        .bind(PROJECT).execute(&fixture.pool).await.unwrap();
    assert_eq!(read.fetch(next).await.status(), StatusCode::CONFLICT);
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=statement_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    let foreign = read
        .fetch([next[0], next[1], ("project_id", OTHER_PROJECT)])
        .await;
    assert_eq!(foreign.status(), StatusCode::FORBIDDEN);
}

async fn seed_browser_admission_ops(pool: &sqlx::PgPool, reader_id: &str) {
    for (cmd, project, grant_gen) in [
        ("6ccbcdb8-6ff4-4549-927d-8febad0af341", Some(PROJECT), Some(1i64)),
        ("6ccbcdb8-6ff4-4549-927d-8febad0af342", None, None),
        ("6ccbcdb8-6ff4-4549-927d-8febad0af343", Some(PROJECT), Some(2i64)),
    ] {
        sqlx::query(
            "INSERT INTO checklist.commands(principal,command_id,project_id,method,digest,incarnation,
                admitted_at,state,semantic_committed)
             SELECT 'fixture-owner',$1,$2,'project_edit',sha256('fixture'),i.incarnation,
                statement_timestamp(),'accepted',false FROM checklist.installation i",
        )
        .bind(cmd).bind(project).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.owner_proofs(challenge_id,device_id,device_generation,principal,
                command_id,action,project_id,incarnation,payload_digest,key_fingerprint,signature,
                signed_envelope,admitted_at,proof_kind)
             SELECT gen_random_uuid(),$1,1,'fixture-owner',$2::uuid,'project_edit',$3,i.incarnation,
                sha256('fixture'),sha256('browser'),decode(repeat('00',64),'hex'),'{}',
                statement_timestamp(),'browser_authelia_session' FROM checklist.installation i",
        )
        .bind(reader_id).bind(cmd).bind(project).execute(pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.operations(id,principal,command_id,project_id,revision,method,
                grant_generation,incarnation,intent_digest,state,removal_scope,created_at)
             SELECT gen_random_uuid(),'fixture-owner',$1,$2,1,'project_edit',$3,i.incarnation,
                sha256('fixture'),'queued',CASE WHEN $2 IS NULL THEN 'store' ELSE 'project' END,
                statement_timestamp() FROM checklist.installation i",
        )
        .bind(cmd).bind(project).bind(grant_gen).execute(pool).await.unwrap();
    }
}

async fn read_browser_admission(
    fixture: &Fixture,
    reader: &checklist_difftest_support::browser::reader::Reader,
    project: Option<&str>,
) -> Result<Value, checklist_store_core::AuthError> {
    use checklist_difftest_support::browser::reader::{LOGIN, ORIGIN};
    use checklist_store_core::{VerifiedBrowserOwner, with_verified_browser_owner};
    use checklist_store_runtime::owner_inbox::{WorkspaceAdmissionQuery, WorkspaceRead, workspace};

    let cursors = WorkspaceCursorKey::new(1, &[41; 32]);
    let raw = match project {
        Some(id) => json!({"surface": "admission", "project_id": id}),
        None => json!({"surface": "admission"}),
    };
    let query: WorkspaceAdmissionQuery = serde_json::from_value(raw).unwrap();
    let verified = VerifiedBrowserOwner {
        login: LOGIN.into(),
        origin: ORIGIN.into(),
        session: reader.session.clone(),
    };
    with_verified_browser_owner(
        verified,
        workspace(
            &fixture.store,
            fixture.service.clone(),
            &reader.credentials.access_token,
            WorkspaceRead::Admission(&query),
            &cursors,
        ),
    )
    .await
}

#[checklist_test_pg::pg_test]
async fn browser_reader_admission_reads_project_scoped_pending_ops() {
    use checklist_difftest_support::browser::reader::enroll;
    use checklist_store_runtime::owner_inbox::{WorkspaceAdmissionQuery, WorkspaceRead, workspace};

    let fixture = Fixture::new().await;
    let reader = enroll(&fixture).await;
    let has_grant: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM checklist.project_grants WHERE issuer_id=$1)",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert!(!has_grant);
    seed_browser_admission_ops(&fixture.pool, &reader.credentials.issuer_id).await;

    let scoped = read_browser_admission(&fixture, &reader, Some(PROJECT)).await.unwrap();
    assert_eq!(scoped["pending_count"], 1);
    assert_eq!(scoped["pending"][0]["command_id"], "6ccbcdb8-6ff4-4549-927d-8febad0af341");
    let global = read_browser_admission(&fixture, &reader, None).await.unwrap();
    assert_eq!(global["pending_count"], 2);

    let (_, machine) = fixture.machine(Permission::Read).await;
    let global_q: WorkspaceAdmissionQuery =
        serde_json::from_value(json!({"surface": "admission"})).unwrap();
    let cursors = WorkspaceCursorKey::new(1, &[41; 32]);
    assert!(
        workspace(
            &fixture.store,
            fixture.service.clone(),
            &machine.access_token,
            WorkspaceRead::Admission(&global_q),
            &cursors,
        )
        .await
        .is_err()
    );
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(&reader.credentials.issuer_id)
        .execute(&fixture.pool)
        .await
        .unwrap();
    assert!(read_browser_admission(&fixture, &reader, None).await.is_err());
}
