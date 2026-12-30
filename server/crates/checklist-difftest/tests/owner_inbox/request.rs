use crate::identity_fixture::{Fixture, OTHER_PROJECT, PROJECT};
use checklist_store_owner_service::owner_inbox::{
    WorkspaceCursorKey, WorkspaceQuery, request_detail, request_detail_from_row, validate_form,
    validate_form_from_row, validate_review_answer,
};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead};
use checklist_store_runtime::owner_inbox::workspace;
use serde_json::{Value, json};
use sqlx::{Postgres, Transaction};

#[checklist_test_pg::pg_test]
async fn selected_request_and_review_use_the_exact_form_and_target() {
    let fixture = Fixture::new().await;
    seed_selected_review(&fixture).await;
    let request = check_selected_request(&fixture).await;
    let mut db = fixture.pool.begin().await.unwrap();
    check_exact_form(&mut db, &request).await;
    check_exact_target(&fixture, &mut db).await;
    let mut historical = request;
    historical["state"] = json!("answered");
    assert_eq!(
        request_detail(&mut db, historical).await.unwrap()["owner_actions"],
        json!([])
    );
    db.commit().await.unwrap();
}

#[checklist_test_pg::pg_test]
async fn ticketless_host_notice_omits_answer_actions() {
    let fixture = Fixture::new().await;
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query(
        r#"INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,
             requester_label,form_revision,blocking,state,created_at,form,details)
           VALUES($1,'route-conflict:fixture',1,NULL,'system','Checklist container host',1,false,
             'pending',now(),'{"title":"Container route conflict: /workspaces/x","questions":[],
             "file_requests":[],"blocking":false}',
             '{"host_diagnostic":{"kind":"route_conflict"}}')"#,
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    let pending = json!({"project_id":PROJECT,"id":"route-conflict:fixture","task_id":null,
        "state":"pending","owner_snoozed":false,"responses":[]});
    assert_eq!(
        request_detail(&mut db, pending).await.unwrap()["owner_actions"],
        json!(["snooze", "cancel"])
    );
    let snoozed = json!({"project_id":PROJECT,"id":"route-conflict:fixture","task_id":null,
        "state":"pending","owner_snoozed":true,"responses":[]});
    assert_eq!(
        request_detail(&mut db, snoozed).await.unwrap()["owner_actions"],
        json!(["unsnooze", "cancel"])
    );
    db.commit().await.unwrap();
}

async fn seed_selected_review(fixture: &Fixture) {
    let mut db = fixture.pool.begin().await.unwrap();
    for statement in [
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'inbox-review-status',1,'Review','review',1)",
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
         VALUES($1,'inbox-epic','VIEW-E1',1,'Review fixture')",
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
         VALUES($1,'inbox-ticket','VIEW-1',1,'inbox-epic','inbox-review-status','Verify fixture','ready','work')",
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,digest,acceptance_revision,created_at)
         VALUES($1,'inbox-manifest',1,'inbox-ticket',decode(repeat('ab',32),'hex'),1,now())",
        "UPDATE checklist.tickets SET current_manifest_id='inbox-manifest' WHERE project_id=$1 AND id='inbox-ticket'",
        r#"INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at,details)
         VALUES($1,'inbox-review',4,'inbox-ticket','inbox-manifest','human_approval','human_pending',now(),
             '{"human_request_id":"inbox-request"}')"#,
        r#"INSERT INTO checklist.human_requests(project_id,id,revision,task_id,requester_kind,requester_label,
           form_revision,blocking,state,created_at,form,details,target_manifest_id)
         VALUES($1,'inbox-request',1,'inbox-ticket','system','Review fixture',2,true,'pending',now(),
           '{"title":"Check fixture","questions":[]}','{"review_request_id":"inbox-review"}','inbox-manifest')"#,
    ] {
        sqlx::query(statement).bind(PROJECT).execute(&mut *db).await.unwrap();
    }
    db.commit().await.unwrap();
}

async fn check_selected_request(fixture: &Fixture) -> Value {
    let query: WorkspaceQuery = serde_json::from_value(json!({
        "surface":"requests","owner_inbox_status":"open"
    }))
    .unwrap();
    let page = workspace(
        &fixture.store,
        fixture.service.clone(),
        &fixture.owner.access_token,
        &query,
        &WorkspaceCursorKey::new(1, &[1; 32]),
    )
    .await
    .unwrap();
    let review_row = &page["owner_inbox"]["rows"][0];
    assert_eq!(review_row["kind"], "review");
    assert_eq!(review_row["id"], "inbox-review");
    assert_eq!(review_row["request_id"], "inbox-request");
    let projection = fixture
        .service
        .communication_read(
            &fixture.owner.access_token,
            CommunicationRead::Request {
                project: PROJECT,
                request: "inbox-request",
            },
        )
        .await
        .unwrap();
    let CommunicationProjection::Json(request) = projection else {
        panic!("request detail JSON");
    };
    request
}

async fn check_exact_form(db: &mut Transaction<'_, Postgres>, request: &Value) {
    assert_eq!(
        request["owner_actions"],
        json!([
            "answer",
            "partial",
            "clarification",
            "cannot_do",
            "snooze",
            "cancel"
        ])
    );
    assert_eq!(request["form_revision"], 2);
    let signed_form = json!({"form_revision":2,"form_identity":request["form_identity"]});
    let form = json!({"title":"Check fixture","questions":[]});
    let from_row =
        request_detail_from_row(db, request.clone(), &form, None, Some("inbox-manifest"))
            .await
            .unwrap();
    assert_eq!(from_row["form_identity"], request["form_identity"]);
    assert_eq!(from_row["target_manifest_id"], "inbox-manifest");
    validate_form_from_row(&form, 2, &signed_form).unwrap();
    assert!(matches!(
        validate_form_from_row(
            &json!({"title":"Changed form","questions":[]}),
            2,
            &signed_form
        ),
        Err(ReadError::Rule("REQUEST_CHANGED", _))
    ));
    validate_form(db, PROJECT, "inbox-request", &signed_form)
        .await
        .unwrap();
    assert!(matches!(
        validate_form(db, PROJECT, "inbox-request", &json!({"form_revision":1})).await,
        Err(ReadError::Rule("REQUEST_CHANGED", _))
    ));
}

async fn check_exact_target(fixture: &Fixture, db: &mut Transaction<'_, Postgres>) {
    let args = json!({"review_request_id":"inbox-review"});
    let read_context = |project| {
        fixture.service.workflow_read(
            &fixture.owner.access_token,
            Some(project),
            "review_context",
            &args,
        )
    };
    let review = read_context(PROJECT).await.unwrap();
    assert_eq!(review["task"]["id"], "inbox-ticket");
    assert_eq!(
        review["review_request"]["target_manifest_id"],
        "inbox-manifest"
    );
    assert_eq!(review["target_manifest"]["sha256"], "ab".repeat(32));
    assert!(
        review["direction_cursor"]
            .as_str()
            .is_some_and(|cursor| !cursor.is_empty())
    );
    assert_eq!(review, read_context(PROJECT).await.unwrap());
    assert!(read_context(OTHER_PROJECT).await.is_err());
    let mut answer = json!({"review_request_id":"inbox-review","target_manifest_id":"inbox-manifest",
        "target_manifest_sha256":review["target_manifest"]["sha256"],"expected_review_request_revision":4,
        "expected_task_revision":1,"inspected_evidence":[]});
    validate_review_answer(db, PROJECT, "inbox-request", &answer)
        .await
        .unwrap();
    answer["expected_review_request_revision"] = json!(3);
    assert!(matches!(
        validate_review_answer(db, PROJECT, "inbox-request", &answer).await,
        Err(ReadError::Rule("REVIEW_TARGET_MISMATCH", _))
    ));
}
