//! Owner storage policy and backup projection checks against disposable records.

#[path = "identity/fixtures.rs"]
pub mod identity_fixture;

use axum::{Json, response::IntoResponse};
use checklist_api::owner_settings_slice as settings_route;
use checklist_domain::{
    backup_records::Method,
    identity::{Permission, encode_secret},
    retention_records::ArchivePolicy,
};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_runtime::{
    backup_records::{BackupRecords, Selection, prune_preview},
    owner_settings_slice,
};
use identity_fixture::{
    Fixture, OTHER_PROJECT, OWNER_ID, OWNER_PRINCIPAL, PROJECT, Signed, sign_command,
};
use reqwest::{Client, StatusCode};
use serde_json::{Value, json};

#[tokio::test]
async fn signed_owner_project_context_is_revision_bound_and_keeps_provenance() {
    let fixture = Fixture::new().await;
    fixture.store.prepare_event_window().await.unwrap();
    sqlx::raw_sql(include_str!(
        "storage_projection_parity/context_tickets.sql"
    ))
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (client, base, server) = serve_settings(&fixture).await;
    let read = || {
        client
            .get(format!("{base}/v1/projects/{PROJECT}/settings"))
            .bearer_auth(&fixture.owner.access_token)
    };
    let (previous, etag) = settings(read()).await;
    let revision = previous["revision"].as_i64().unwrap();
    let args = json!({"expected_revision":revision,"brief":"Project brief. ".repeat(640),
        "pinned_decisions":[{"body":"Keep the original","task_kinds":["bug"],"tag_ids":[]}]});
    let proof = sign_command(&fixture, "project_settings_save", Some(PROJECT), &args).await;
    let send = || context_request(&fixture, &client, &base, &proof, PROJECT, args.clone());
    let receipt = context_reply(send()).await;
    let data = &receipt["data"];
    assert_eq!(data["revision"], revision + 1);
    assert_eq!(data["policy_revision"], previous["policy_revision"]);
    assert_eq!(data["brief"], args["brief"]);
    let pin = &data["pinned_decisions"][0];
    assert_eq!(pin["origin"], "human_ui");
    assert_eq!(pin["approved_by"], OWNER_PRINCIPAL);
    assert_eq!(pin["task_kinds"], json!(["bug"]));
    assert_eq!(context_reply(send()).await["data"], *data);
    assert!(
        context_request(
            &fixture,
            &client,
            &base,
            &proof,
            OTHER_PROJECT,
            args.clone()
        )
        .send()
        .await
        .unwrap()
        .status()
        .is_client_error()
    );
    let (saved, changed_tag) = settings(read()).await;
    assert_eq!(saved["brief"], args["brief"]);
    assert_ne!(changed_tag, etag);
    check_saved_owner_context(&fixture, &client, &base, revision, &proof).await;
    check_targeted_context_notice(
        &fixture,
        &client,
        &base,
        data["revision"].as_i64().unwrap(),
        pin,
    )
    .await;
    server.abort();
}

async fn context_reply(request: reqwest::RequestBuilder) -> Value {
    let response = request.send().await.unwrap();
    let status = response.status();
    let body = response.text().await.unwrap();
    assert_eq!(status, StatusCode::OK, "{body}");
    serde_json::from_str(&body).unwrap()
}

async fn check_saved_owner_context(
    fixture: &Fixture,
    client: &Client,
    base: &str,
    revision: i64,
    proof: &Signed,
) {
    let prior: Value = sqlx::query_scalar(
        "SELECT details::jsonb FROM checklist.project_revisions
         WHERE project_id=$1 AND family='project_context_revision' AND version=$2",
    )
    .bind(PROJECT)
    .bind(revision)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(prior["brief"], "");
    assert_eq!(prior["pinned_decisions"], json!([]));
    let proven = sqlx::query_scalar::<_, bool>(
        "SELECT EXISTS(SELECT FROM checklist.events e JOIN checklist.owner_proofs p
           ON p.challenge_id=e.owner_proof_id WHERE e.project_id=$1 AND e.kind='project_settings_saved'
           AND e.actor=p.principal AND p.challenge_id=$2 AND p.device_id=$3)",
    ).bind(PROJECT).bind(proof.headers.challenge_id).bind(OWNER_ID).fetch_one(&fixture.pool).await.unwrap();
    assert!(proven);
    let tickets = context_notices(fixture, proof).await;
    assert_eq!(tickets, ["context-bug", "context-work"]);
    let stale = json!({"expected_revision":revision,"brief":"Stale brief"});
    let proof = sign_command(fixture, "project_settings_save", Some(PROJECT), &stale).await;
    let response = context_request(fixture, client, base, &proof, PROJECT, stale)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::PRECONDITION_FAILED);
    let claimed_author = json!({"expected_revision":revision+1,
        "pinned_decisions":[{"body":"Untrusted","approved_by":"forged"}]});
    let response = context_request(fixture, client, base, &proof, PROJECT, claimed_author)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::BAD_REQUEST);
}

async fn check_targeted_context_notice(
    fixture: &Fixture,
    client: &Client,
    base: &str,
    revision: i64,
    pin: &Value,
) {
    let args = json!({"expected_revision":revision,"pinned_decisions":[
        {"id":pin["id"],"body":"Keep the changed decision","task_kinds":["bug"],"tag_ids":[]}
    ]});
    let proof = sign_command(fixture, "project_settings_save", Some(PROJECT), &args).await;
    let response = context_request(fixture, client, base, &proof, PROJECT, args)
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), StatusCode::OK);
    assert_eq!(context_notices(fixture, &proof).await, ["context-bug"]);
}

async fn context_notices(fixture: &Fixture, proof: &Signed) -> Vec<String> {
    sqlx::query_scalar(
        "SELECT task_id::text FROM checklist.messages WHERE project_id=$1
           AND owner_proof_id=$2 AND author=$3 AND NOT requires_action ORDER BY task_id",
    )
    .bind(PROJECT)
    .bind(proof.headers.challenge_id)
    .bind(OWNER_PRINCIPAL)
    .fetch_all(&fixture.pool)
    .await
    .unwrap()
}

fn context_request(
    fixture: &Fixture,
    client: &Client,
    base: &str,
    signed: &Signed,
    project: &str,
    mut args: Value,
) -> reqwest::RequestBuilder {
    args["project_id"] = json!(project);
    let mutation = signed.mutation();
    let headers = &signed.headers;
    client
        .post(format!("{base}/v1/commands/project_settings_save"))
        .bearer_auth(&fixture.owner.access_token)
        .header("checklist-command-id", mutation.command_id)
        .header("checklist-command-admission", mutation.admission.unwrap())
        .header("checklist-device-id", &headers.device_id)
        .header("checklist-challenge-id", headers.challenge_id.to_string())
        .header(
            "checklist-signature",
            encode_secret(headers.signature.as_bytes()),
        )
        .header("content-type", "application/json")
        .body(args.to_string())
}

#[tokio::test]
async fn owner_archive_storage_read_tracks_exact_project_and_revision() {
    let fixture = Fixture::new().await;
    let (client, base, server) = serve_settings(&fixture).await;
    let read = |project| {
        client
            .get(format!("{base}/v1/projects/{project}/settings"))
            .bearer_auth(&fixture.owner.access_token)
    };
    let (initial, tag) = settings(read(PROJECT)).await;
    assert_eq!(initial["archive_storage"], json!(ArchivePolicy::default()));
    let policy =
        json!({"preset":"keep_originals","large_original_bytes":100,"retained_budget_bytes":250});
    sqlx::query(
        "UPDATE checklist.projects SET revision=revision+1,settings_revision=settings_revision+1,
        details=details || jsonb_build_object('archive_storage',$2::jsonb) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(&policy)
    .execute(&fixture.pool)
    .await
    .unwrap();
    let (changed, changed_tag) = settings(read(PROJECT).header("If-None-Match", tag.clone())).await;
    assert_eq!(changed["archive_storage"], policy);
    assert_ne!(changed_tag, tag);
    assert!(
        owner_settings_slice::read(&fixture.service, &fixture.owner.access_token, PROJECT)
            .await
            .is_err()
    );
    sqlx::query("UPDATE checklist.project_grants SET revoked_at=clock_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(OTHER_PROJECT).bind(OWNER_ID).execute(&fixture.pool).await.unwrap();
    assert_eq!(
        read(OTHER_PROJECT).send().await.unwrap().status(),
        StatusCode::FORBIDDEN
    );
    server.abort();
}

async fn serve_settings(fixture: &Fixture) -> (Client, String, tokio::task::JoinHandle<()>) {
    let routes = settings_route::application_router(fixture.service.clone(), |_, data| {
        Json(data.clone()).into_response()
    });
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    let server = tokio::spawn(async move { axum::serve(listener, routes).await.unwrap() });
    (Client::builder().no_proxy().build().unwrap(), base, server)
}

async fn settings(request: reqwest::RequestBuilder) -> (Value, String) {
    let reply = request.send().await.unwrap();
    assert_eq!(reply.status(), StatusCode::OK);
    let tag = reply.headers()["etag"].to_str().unwrap().to_owned();
    let body: Value = serde_json::from_str(&reply.text().await.unwrap()).unwrap();
    (body["data"].clone(), tag)
}

#[tokio::test]
async fn owner_storage_status_and_retirement_preserve_verified_protection() {
    let fixture = Fixture::new().await;
    sqlx::raw_sql(include_str!("storage_projection_parity/records.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    let service = BackupRecords::new(fixture.store.clone(), fixture.service.clone());
    let token = &fixture.owner.access_token;
    let status = service.storage_status(token).await.unwrap();
    assert_eq!(status["latest"]["backup_id"], "latest-failure");
    assert_eq!(
        status["last_verified_backup"]["backup_id"],
        "newest-verified"
    );
    assert_eq!(status["managed_bytes"], 17);
    assert_eq!(status["retained_bytes"], 300);
    assert!(status["last_verified_rehearsal"].is_null());
    let (_, machine) = fixture.machine(Permission::Read).await;
    let error = service
        .storage_status(&machine.access_token)
        .await
        .err()
        .unwrap();
    assert_eq!(error.code(), "FORBIDDEN");
    check_protection(&fixture, &service).await;
}

async fn check_protection(fixture: &Fixture, service: &BackupRecords) {
    let before = preview(fixture).await;
    assert_eq!(
        decision(&before, "older-verified")["upgrade_protection"],
        "historical"
    );
    assert_eq!(
        decision(&before, "current")["upgrade_protection"],
        "current"
    );
    assert_eq!(
        decision(&before, "prepared")["upgrade_protection"],
        "prepared"
    );
    for blocked in ["current", "prepared", "newest-verified", "latest-failure"] {
        assert_eq!(
            retire(fixture, service, blocked)
                .await
                .err()
                .unwrap()
                .code(),
            "CONFLICT"
        );
    }
    let receipt = retire(fixture, service, "older-verified").await.unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) = receipt.outcome
    else {
        panic!("historical protection retirement did not commit");
    };
    assert!(value["upgrade_protection"].is_null());
    assert_eq!(
        retire(fixture, service, "older-verified")
            .await
            .err()
            .unwrap()
            .code(),
        "CONFLICT"
    );
    let after = preview(fixture).await;
    assert_ne!(before["preview_sha256"], after["preview_sha256"]);
    assert_eq!(
        decision(&after, "newest-verified")["upgrade_protection"],
        "historical"
    );
}

fn decision<'a>(preview: &'a Value, id: &str) -> &'a Value {
    preview["snapshots"]
        .as_array()
        .unwrap()
        .iter()
        .find(|row| row["backup_id"] == id)
        .unwrap()
}

async fn preview(fixture: &Fixture) -> Value {
    let mut db = fixture.pool.acquire().await.unwrap();
    prune_preview(&mut db, Selection::IncludeIncomplete)
        .await
        .unwrap()
}

async fn retire(
    fixture: &Fixture,
    service: &BackupRecords,
    id: &str,
) -> Result<Receipt, checklist_store_runtime::identity::AuthError> {
    let args = json!({"backup_id":id,"pinned":false,"retire_upgrade_protection":true});
    let signed = sign_command(fixture, "backup_pin", None, &args).await;
    service
        .submit(
            &fixture.owner.access_token,
            None,
            Method::Pin,
            &args,
            signed.mutation(),
        )
        .await
}
