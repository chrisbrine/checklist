use super::*;
use crate::{
    identity_fixture::{native_binding, sign_command},
    objects::Gateway,
};
use checklist_api_objects::object_routes::{AttachmentCommand, ObjectCommands};

pub(crate) async fn source_backed_submit_recaptures_after_takeover() {
    let mut fixture = Fixture::new().await;
    let gateway = Gateway::start(&fixture).await;
    configure_backend(&mut fixture, &gateway.maintenance);
    let (archive, report) = capture_fixture();
    let (key, machine, worker, _) = enroll(&fixture, &report).await;
    let context = RegistrationContext {
        fixture: &fixture,
        worker: &worker,
        machine: &machine,
        key: &key,
        capture: &report,
    };
    let task = seed_with_acceptance(&fixture).await;
    let (mut fresh, new_capture) =
        recapture_after_takeover(&context, &gateway, &task, &archive).await;
    check_archive_states(&context, &gateway, &task, &fresh, &new_capture).await;
    let current_revision =
        check_stale_source_submission(&context, &task, &fresh, &new_capture).await;
    fresh["task"]["revision"] = json!(current_revision);
    fresh["task"]["revision"] =
        check_edited_acceptance(&context, &task, &fresh, &new_capture).await;
    let current_capture = capture(&context, &gateway, &task, &fresh, &archive).await;
    check_whole_read_replay(&context, &gateway, &current_capture).await;
    success(submit(&context, &task, &fresh, &current_capture).await);
    assert_submitted(&fixture, &task, &fresh).await;
}

async fn check_whole_read_replay(
    context: &RegistrationContext<'_>,
    gateway: &Gateway,
    capture: &Value,
) {
    let fixture = context.fixture;
    let token = &context.worker.access_token;
    let objects = ObjectCommands::new(
        fixture.service.clone(),
        fixture.pool.clone(),
        gateway.objects.clone(),
    );
    let args =
        json!({"attachment_id":capture["archive_attachment_id"],"representation":"original"});
    let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
    let command_id = admission.command_id.to_string();
    let original = AttachmentCommand::read(args.clone()).ok().unwrap();
    let old = objects
        .attachment(token, PROJECT, original, mutation(&admission, &command_id))
        .await
        .unwrap_or_else(|_| panic!("legacy whole-read receipt"));
    let broker = AttachmentCommand::read(args)
        .ok()
        .unwrap()
        .apply_read_mode(true, false);
    let replay = objects
        .attachment(
            token,
            PROJECT,
            broker,
            Mutation {
                command_id: &command_id,
                admission: None,
                signature: None,
            },
        )
        .await
        .unwrap_or_else(|_| {
            panic!("retained whole-read receipt replays under the original command ID")
        });
    for field in ["read_hold_id", "object_id", "object_version", "length"] {
        assert_eq!(replay["data"][field], old["data"][field]);
        assert!(!old["data"][field].is_null());
    }
}

async fn recapture_after_takeover(
    context: &RegistrationContext<'_>,
    gateway: &Gateway,
    task: &str,
    archive: &[u8],
) -> (Value, Value) {
    let first = claim_task(context.fixture, context.worker, task).await;
    let old_capture = capture(context, gateway, task, &first, archive).await;
    let fresh = recover_claim(context, task, &first, &old_capture).await;

    let new_capture = capture(context, gateway, task, &fresh, archive).await;
    assert_ne!(new_capture["capture_id"], old_capture["capture_id"]);
    assert_eq!(new_capture["sha256"], old_capture["sha256"]);
    (fresh, new_capture)
}

async fn seed_with_acceptance(fixture: &Fixture) -> String {
    let task = seed(fixture).await;
    sqlx::query(
        "UPDATE checklist.tickets SET brief='Verify synthetic capture', priority='normal',
            details=jsonb_set(details,'{acceptance}','[\"Synthetic check\"]')
         WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&task)
    .execute(&fixture.pool)
    .await
    .unwrap();
    task
}

async fn assert_submitted(fixture: &Fixture, task: &str, claim: &Value) {
    let attempt: String = sqlx::query_scalar(
        "SELECT attempt_id::text FROM checklist.manifests WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(attempt, claim["id"].as_str().unwrap());
}

async fn check_archive_states(
    context: &RegistrationContext<'_>,
    gateway: &Gateway,
    task: &str,
    claim: &Value,
    capture: &Value,
) {
    let fixture = context.fixture;
    let attempt = claim["id"].as_str().unwrap();
    let id = capture["capture_id"].as_str().unwrap();
    missing_archive_diagnostics(fixture, task, attempt, id).await;
    check_archive_revision(fixture, gateway, task, attempt, id).await;
    check_archive_hold(fixture, gateway, task, attempt, id).await;
}

async fn missing_archive_diagnostics(fixture: &Fixture, task: &str, attempt: &str, id: &str) {
    let object = Uuid::parse_str(id).unwrap();
    let (missing, listener, _) = crate::objects::missing_archive(fixture, object).await;
    assert_missing_target(fixture, task, attempt, id, &missing).await;
    listener.abort();
}

async fn check_archive_revision(
    fixture: &Fixture,
    gateway: &Gateway,
    task: &str,
    attempt: &str,
    id: &str,
) {
    let hold = hold_capture(fixture, task, attempt, id).await;
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let verified = [hold.verify(&gateway.maintenance, deadline).await];
    check_archive_unavailable(fixture, task, attempt, id, &verified).await;
    set_archive_unlinked(fixture, id, false).await;
    let result = load_under_fence(fixture, task, attempt, id, &verified).await;
    let details = stale_details(Err(result.unwrap_err()), "archive_revision_changed");
    assert_eq!(details["expected"]["attachment_revision"], 1);
    assert_eq!(details["actual"]["attachment_revision"], 3);
    hold.release(&mut fixture.pool.acquire().await.unwrap())
        .await
        .unwrap();
}

async fn check_archive_unavailable(
    fixture: &Fixture,
    task: &str,
    attempt: &str,
    id: &str,
    verified: &[source_capture::ArchiveVerification],
) {
    set_archive_unlinked(fixture, id, true).await;
    let result = load_under_fence(fixture, task, attempt, id, verified).await;
    let details = stale_details(Err(result.unwrap_err()), "archive_unavailable");
    assert_eq!(details["expected"]["object_version"], 1);
}

async fn check_archive_hold(
    fixture: &Fixture,
    gateway: &Gateway,
    task: &str,
    attempt: &str,
    id: &str,
) {
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(5);
    let hold = hold_capture(fixture, task, attempt, id).await;
    let verified = [hold.verify(&gateway.maintenance, deadline).await];
    hold.release(&mut fixture.pool.acquire().await.unwrap())
        .await
        .unwrap();
    let result = load_under_fence(fixture, task, attempt, id, &verified).await;
    stale_details(Err(result.unwrap_err()), "archive_hold_expired");
}

async fn set_archive_unlinked(fixture: &Fixture, id: &str, unlinked: bool) {
    sqlx::query("UPDATE checklist.attachments SET unlinked=$3,revision=revision+1 WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(id)
        .bind(unlinked)
        .execute(&fixture.pool)
        .await
        .unwrap();
}

async fn check_stale_source_submission(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) -> i64 {
    check_wrong_revision_inputs(context, task, claim, captured).await;
    let mut missing = captured.clone();
    missing["capture_id"] = json!(Uuid::new_v4());
    let details = stale_details(
        submit(context, task, claim, &missing).await,
        "capture_missing",
    );
    assert_eq!(details["expected"]["capture_id"], missing["capture_id"]);

    check_changed_capture_revision(context, task, claim, captured).await
}

async fn check_wrong_revision_inputs(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) {
    let mut args = submission(context, task, claim, captured).await;
    args["acceptance_revision"] = json!(0);
    let result = workflow(context.fixture, context.worker, "work_submit", args).await;
    let details = stale_details(result, "acceptance_revision_changed");
    assert_eq!(details["expected"]["acceptance_revision"], 1);
    assert_eq!(details["actual"]["acceptance_revision"], 0);

    let mut args = submission(context, task, claim, captured).await;
    args["expected_revision"] = json!(0);
    let result = workflow(context.fixture, context.worker, "work_submit", args).await;
    assert_failure(result, "REVISION_CONFLICT");
}

async fn check_changed_capture_revision(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) -> i64 {
    let current_revision: i64 = sqlx::query_scalar(
        "UPDATE checklist.tickets SET revision=revision+1 WHERE project_id=$1 AND id=$2 RETURNING revision",
    )
        .bind(PROJECT)
        .bind(task)
        .fetch_one(&context.fixture.pool)
        .await
        .unwrap();
    let details = stale_details(
        submit(context, task, claim, captured).await,
        "capture_ticket_revision_changed",
    );
    assert_eq!(
        details["actual"]["ticket_revision"],
        claim["task"]["revision"]
    );
    assert_eq!(details["expected"]["ticket_revision"], current_revision);
    current_revision
}

async fn check_edited_acceptance(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) -> Value {
    let fixture = context.fixture;
    let args = json!({"task_id":task,"expected_revision":claim["task"]["revision"],
        "patch":{"acceptance":["Edited synthetic check"]}});
    let signed = sign_command(fixture, "task_edit", Some(PROJECT), &args).await;
    let edited = success(
        fixture
            .service
            .write_project_resource(
                &fixture.owner.access_token,
                "task_edit",
                Some(PROJECT),
                &args,
                signed.mutation(),
            )
            .await
            .map_err(ReadError::from),
    );
    assert_eq!(edited["active_attempt_id"], claim["id"]);
    for explicit in [None, Some(json!(2))] {
        let mut args = submission(context, task, claim, captured).await;
        if let Some(revision) = explicit {
            args["acceptance_revision"] = revision;
        }
        let result = workflow(fixture, context.worker, "work_submit", args).await;
        let details = stale_details(result, "acceptance_changed");
        assert_eq!(details["expected"]["acceptance_revision"], 2);
        assert_eq!(details["actual"]["acceptance_revision"], 1);
        assert_eq!(details["next_step"], "Take a fresh capture.");
    }
    edited["revision"].clone()
}

async fn recover_claim(
    context: &RegistrationContext<'_>,
    task: &str,
    first: &Value,
    old_capture: &Value,
) -> Value {
    let mut stale = first.clone();
    stale["claim_token"] = json!("0".repeat(64));
    expect_recovery(submit(context, task, &stale, old_capture).await);

    let takeover = json!({"task_id":task,"expected_revision":first["task"]["revision"],
        "reason":"Recover a lost claim token"});
    let fresh = success(workflow(context.fixture, context.worker, "work_takeover", takeover).await);
    assert_ne!(fresh["id"], first["id"]);
    let retry = submit(context, task, &fresh, old_capture).await;
    let details = stale_details(retry, "capture_attempt_mismatch");
    assert_eq!(
        details["actual"],
        json!({"state":"capture belongs to an earlier attempt"})
    );
    assert_eq!(details["expected"]["attempt_id"], fresh["id"]);
    fresh
}

async fn capture(
    context: &RegistrationContext<'_>,
    gateway: &Gateway,
    task: &str,
    claim: &Value,
    archive: &[u8],
) -> Value {
    let upload = gateway
        .put_staged_capture(context.fixture, &context.worker.issuer_id, task, archive)
        .await;
    let admission = context.admission().await;
    let args = context.attest(&admission, task, claim, &upload);
    let origin = Origin::parse(ORIGIN).unwrap();
    success(context.register(&origin, &admission, &args).await)
}

async fn submit(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) -> Result<Receipt, ReadError> {
    let args = submission(context, task, claim, captured).await;
    workflow(context.fixture, context.worker, "work_submit", args).await
}

async fn submission(
    context: &RegistrationContext<'_>,
    task: &str,
    claim: &Value,
    captured: &Value,
) -> Value {
    let observed = context
        .fixture
        .service
        .workflow_read(
            &context.worker.access_token,
            Some(PROJECT),
            "task_context",
            &json!({"task_id":task}),
        )
        .await
        .unwrap();
    json!({"task_id":task,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":observed["task"]["revision"],"direction_cursor":observed["direction_cursor"],
        "acceptance_evidence":[{"item":0,"limitation":"Synthetic check did not run."}],
        "evidence_manifest":{"kind":"source","source_capture":{
            "capture_id":captured["capture_id"],"sha256":captured["sha256"]}}})
}

fn capture_fixture() -> (Vec<u8>, Value) {
    let mut binding = native_binding();
    binding.provider = "claude".into();
    binding.binding_scope = "claude_container".into();
    let index = Digest::hash(b"");
    let catalog = serde_json::to_vec(&json!({"base_revision":null,"index_sha256":index,
        "additional_paths":[],"files":{}}))
    .unwrap();
    let mut archive = b"checklist-source/1\n".to_vec();
    archive.extend_from_slice(&catalog);
    archive.extend_from_slice(&(catalog.len() as u64).to_be_bytes());
    let report = json!({"binding":binding,"capture":{
        "bytes":archive.len(),"archive_sha256":Digest::hash(&archive),"sha256":Digest::hash(&catalog),
        "base_revision":null,"index_sha256":index,"git_path":"/usr/bin/git",
        "git_version":"git version 2.50.0","instruction_refs":[]}});
    (archive, report)
}

fn expect_recovery(result: Result<Receipt, ReadError>) {
    let Ok(Receipt {
        outcome:
            ReceiptOutcome::Terminal(Terminal::Failure {
                code,
                body: Some(ReceiptBody::Inline(details)),
            }),
        ..
    }) = result
    else {
        panic!("expected a structured source recovery refusal");
    };
    assert_eq!(code, "CLAIM_RECOVERY_REQUIRED");
    assert_eq!(details["source_recapture_tool"], "work_source_capture");
}
