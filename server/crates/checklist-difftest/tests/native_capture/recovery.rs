use super::*;
use crate::{identity_fixture::native_binding, objects::Gateway};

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
    let task = seed(&fixture).await;
    let first = claim_task(&fixture, &worker, &task).await;
    let old_capture = capture(&context, &gateway, &task, &first, &archive).await;
    let fresh = recover_claim(&context, &task, &first, &old_capture).await;

    let new_capture = capture(&context, &gateway, &task, &fresh, &archive).await;
    assert_ne!(new_capture["capture_id"], old_capture["capture_id"]);
    assert_eq!(new_capture["sha256"], old_capture["sha256"]);
    success(submit(&context, &task, &fresh, &new_capture).await);
    let attempt: String = sqlx::query_scalar(
        "SELECT attempt_id::text FROM checklist.manifests WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&task)
    .fetch_one(&fixture.pool)
    .await
    .unwrap();
    assert_eq!(attempt, fresh["id"].as_str().unwrap());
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
    assert_failure(retry, "EVIDENCE_STALE");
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
    let args = json!({"task_id":task,"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["task"]["revision"],"acceptance_revision":1,
        "evidence_manifest":{"kind":"source","source_capture":{
            "capture_id":captured["capture_id"],"sha256":captured["sha256"]}}});
    workflow(context.fixture, context.worker, "work_submit", args).await
}

fn capture_fixture() -> (Vec<u8>, Value) {
    let mut binding = native_binding();
    binding.binding_scope = "codex_cli".into();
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
