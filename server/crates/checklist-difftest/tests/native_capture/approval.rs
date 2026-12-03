use super::{
    Fixture, ORIGIN, PROJECT, ReadError, assert_failure, configure_backend, enroll, mutation, seed,
    success, workflow,
};
use crate::{
    identity_fixture::{Signed, sign_command},
    objects::{Gateway, missing_archive},
};
use checklist_domain::identity::{Audience, Digest, Origin, Permission};
use checklist_object_operations::uploads::Upload;
use checklist_store_identity::Credentials;
use serde_json::{Value, json};
use std::{fs, path::Path};
use uuid::Uuid;

const TARGET: &[u8] = b"Exact attachment for the synthetic human approval";

pub(crate) async fn exercise_mixed_approval(root: &Path) {
    let archive = fs::read(root.join("6d-source.archive")).unwrap();
    let capture: Value =
        serde_json::from_slice(&fs::read(root.join("6d-source.json")).unwrap()).unwrap();
    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (key, machine, worker, _) = enroll(&fixture, &capture).await;
    let task = seed(&fixture).await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details,'{policy}',$2) WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(json!({"required_gates":["human_approval"]}))
    .execute(&fixture.pool)
    .await
    .unwrap();
    let claim = super::claim_task(&fixture, &worker, &task).await;
    let upload = gateway
        .put(&fixture, &worker.issuer_id, &task, &archive, true)
        .await;
    let attachment = gateway
        .put_approval_target(&fixture, &worker.issuer_id, &task, TARGET)
        .await;
    let target_digest = Digest::hash(TARGET);
    let registration_context = super::RegistrationContext {
        fixture: &fixture,
        worker: &worker,
        machine: &machine,
        key: &key,
        capture: &capture,
    };
    let admission = registration_context.admission().await;
    let report = registration_context.attest(&admission, &task, &claim, &upload);
    let registration = success(
        registration_context
            .register(&Origin::parse(ORIGIN).unwrap(), &admission, &report)
            .await,
    );
    let request = open_approval_request(
        &fixture,
        &worker,
        &task,
        &claim,
        &attachment,
        (&registration, target_digest),
    )
    .await;
    assert_approval_and_replay(
        &mut fixture,
        &gateway,
        &task,
        &request,
        upload.object_id,
        target_digest,
    )
    .await;
}

async fn open_approval_request(
    fixture: &Fixture,
    worker: &Credentials,
    task: &str,
    claim: &Value,
    attachment: &Upload,
    evidence: (&Value, Digest),
) -> Value {
    let (registration, target_digest) = evidence;
    let submission = success(workflow(fixture, worker, "work_submit", json!({
        "task_id":task,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["task"]["revision"],"acceptance_revision":1,
        "evidence_manifest":{"kind":"source","source_capture":{
            "capture_id":registration["capture_id"],"sha256":registration["sha256"],
        },"artifact_refs":[{"artifact_id":attachment.object_series_id,"sha256":target_digest}]}
    })).await);
    let manifest = submission["manifest_id"].as_str().unwrap();
    let review: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests
         WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='human_approval'",
    )
    .bind(PROJECT)
    .bind(task)
    .bind(manifest)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    let args = json!({"task_id":task,"title":"Inspect exact original","blocking":true,
        "target_attachment_id":attachment.object_series_id,"review_request_id":review,
        "target_manifest_id":manifest,"questions":[{"id":"approve","type":"approval","prompt":"Approve?"}]});
    let write_request = async |method, args: &Value| {
        let admission = fixture
            .service
            .mint(&worker.access_token, Audience::Agent)
            .await
            .unwrap();
        let wire = admission.command_id.to_string();
        fixture
            .service
            .submit_worker_communication(
                &worker.access_token,
                checklist_store_runtime::identity::AgentCommand {
                    project: PROJECT,
                    action: checklist_store_identity_service::assembly::AgentAction {
                        method,
                        capability: method,
                        role: "worker",
                        permission: Permission::Write,
                    },
                    args,
                    mutation: mutation(&admission, &wire),
                },
                Some(fixture.store.clone()),
            )
            .await
            .map_err(ReadError::from)
    };
    let request = success(write_request("human_request_create", &args).await);
    let revised = json!({"request_id":request["id"],"expected_revision":request["revision"],
        "patch":{"title":"Inspect the exact attachment and source"}});
    success(write_request("human_request_revise", &revised).await)
}

async fn assert_approval_and_replay(
    fixture: &mut Fixture,
    gateway: &Gateway,
    task: &str,
    request: &Value,
    upload_id: Uuid,
    target_digest: Digest,
) {
    const ANSWER: &str = "human_request_answer";
    let request_id = request["id"].as_str().unwrap();
    let revision = request["revision"].as_i64().unwrap();
    let args = json!({"request_id":request_id,"expected_revision":revision,"target_sha256":target_digest,
        "answers":[{"question_id":"approve","result":"approved"}]});
    let inspection =
        approval_inspection(fixture, gateway, request_id, revision, target_digest).await;

    let (unavailable, listener, _) = missing_archive(fixture, upload_id).await;
    configure_backend(fixture, &unavailable);
    let accept = async |fixture: &Fixture, signed: &Signed| {
        fixture
            .service
            .submit_owner_communication(
                &fixture.owner.access_token,
                signed.command(ANSWER, Some(PROJECT), &args),
                fixture.store.clone(),
                Some(inspection.clone()),
            )
            .await
            .map_err(ReadError::from)
    };
    let missing = sign_command(fixture, ANSWER, Some(PROJECT), &args).await;
    assert_failure(accept(fixture, &missing).await, "EVIDENCE_STALE");
    assert_eq!(response_count(fixture, request_id).await, 0);
    configure_backend(fixture, &gateway.maintenance);
    let valid = sign_command(fixture, ANSWER, Some(PROJECT), &args).await;
    let passed = success(accept(fixture, &valid).await);
    assert_passed_approval(fixture, task, &passed, target_digest).await;
    configure_backend(fixture, &unavailable);
    assert_eq!(success(accept(fixture, &valid).await), passed);
    assert_eq!(response_count(fixture, request_id).await, 1);
    listener.abort();
}

async fn approval_inspection(
    fixture: &Fixture,
    gateway: &Gateway,
    request_id: &str,
    revision: i64,
    target_digest: Digest,
) -> checklist_store_runtime::identity::ApprovalAttachment {
    let inspection = fixture
        .service
        .approval_attachment(&fixture.owner.access_token, PROJECT, request_id, revision)
        .await
        .unwrap()
        .unwrap();
    verify_approval_target(
        &gateway.maintenance,
        &inspection.bucket,
        &inspection.key,
        target_digest,
    )
    .await;

    inspection
}

async fn assert_passed_approval(
    fixture: &Fixture,
    task: &str,
    passed: &Value,
    target_digest: Digest,
) {
    assert_eq!(passed["responses"][0]["origin"], "human_ui");
    assert_eq!(
        passed["responses"][0]["target_sha256"],
        json!(target_digest)
    );
    let status: String = sqlx::query_scalar(
        "SELECT status_id::text FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(status, "done");
}

async fn response_count(fixture: &Fixture, request_id: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.request_responses WHERE project_id=$1 AND request_id=$2",
    )
    .bind(PROJECT)
    .bind(request_id)
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}

async fn verify_approval_target(
    backend: &checklist_object_operations::backend::Maintenance,
    bucket: &str,
    key: &str,
    target_digest: Digest,
) {
    let locator = checklist_object_operations::backend::Locator::new(bucket, key).unwrap();
    backend
        .verify(
            &locator,
            &checklist_object_operations::backend::ObjectProof {
                bytes: TARGET.len() as u64,
                sha256: target_digest.as_bytes().try_into().unwrap(),
            },
        )
        .await
        .unwrap();
}
