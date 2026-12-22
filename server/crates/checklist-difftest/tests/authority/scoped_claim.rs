use super::*;
use checklist_domain::{
    authority::{FILE_SCOPE_PURPOSE, FileScopeReport, SignedFileScopes},
    identity::{Envelope, Origin},
};
use checklist_store_admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_runtime::identity::Mutation;
use time::{Duration as TimeDuration, OffsetDateTime, format_description::well_known::Rfc3339};

const ORIGIN: &str = "https://identity.example";
const STORAGE: &str = "fleet-ext4-0000000000000001";
#[path = "scoped_claim/mcp.rs"]
mod mcp;
#[path = "scoped_claim/refusals.rs"]
mod refusals;
pub(crate) use mcp::{signed_scope_mcp_replay, signed_scope_mcp_request_budget};

pub(crate) async fn signed_scope_expires_during_ticket_lock() {
    let case = Case::new().await;
    case.ticket(PROJECT, "held", false, false).await;
    let mut blocker = case.fixture.pool.begin().await.unwrap();
    let pid: i32 = sqlx::query_scalar(
        "SELECT pg_backend_pid() FROM checklist.tickets WHERE id='held' FOR UPDATE",
    )
    .fetch_one(&mut *blocker)
    .await
    .unwrap();
    let mut tx = case.fixture.pool.begin().await.unwrap();
    let args = claim_args("held");
    let proof = case.proof(0, "/shared/app.rs", "/shared/app.rs");
    let prepared = prepare(&mut tx, "work_claim", PROJECT, &args, Some(&proof))
        .await
        .unwrap();
    let expires: i64 =
        sqlx::query_scalar("SELECT floor(extract(epoch FROM clock_timestamp()))::bigint + 3")
            .fetch_one(&mut *tx)
            .await
            .unwrap();
    let proof = proof.with_expiry(expires);
    let agent = &case.agents[0].session;
    let subject = Subject::Agent {
        session: &agent.issuer_id,
        principal: &agent.issuer_id,
        generation: agent.issuer_generation.parse().unwrap(),
    };
    let (result, ()) = tokio::join!(
        authority::apply(
            &mut tx,
            &prepared,
            "work_claim",
            &args,
            subject,
            Some(&proof)
        ),
        expire_while_waiting(&case.fixture.pool, blocker, pid, expires),
    );
    let Err(checklist_store_projects::ReadError::Rule(code, details)) = result else {
        panic!("expected expired proof refusal");
    };
    assert_eq!(code, "FILE_ACCESS_REQUIRED");
    assert_eq!(details["reason"], "file_scope_proof_expired");
    tx.commit().await.unwrap();
    let attempts: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.attempts WHERE task_id='held'")
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert_eq!(attempts, 0);
}

async fn expire_while_waiting(
    pool: &sqlx::PgPool,
    mut blocker: sqlx::Transaction<'_, sqlx::Postgres>,
    pid: i32,
    expires: i64,
) {
    tokio::time::timeout(Duration::from_secs(2), async {
        while !blocked_by(pool, pid).await {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("claim reached the held ticket lock before expiry");
    sqlx::query("SELECT pg_sleep_until(to_timestamp($1::bigint))")
        .bind(expires)
        .execute(&mut *blocker)
        .await
        .unwrap();
    blocker.rollback().await.unwrap();
}

async fn blocked_by(pool: &sqlx::PgPool, pid: i32) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM pg_stat_activity WHERE $1 = ANY(pg_blocking_pids(pid)))",
    )
    .bind(pid)
    .fetch_one(pool)
    .await
    .unwrap()
}

pub(crate) async fn signed_scope_claim_and_adjustment() {
    let case = Case::build(|n| format!("scope-test-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    case.ticket(PROJECT, "first", false, false).await;
    case.ticket(PROJECT, "second", false, false).await;
    case.ticket(PROJECT, "expired", false, false).await;

    let first = command(&case, 0, "work_claim", claim_args("first"), &["app.rs"]).await;
    let claim = success(first);
    assert_eq!(claim["file_scopes"][0]["canonical_key"], "/shared/app.rs");
    absent_proof_and_overlap(&case).await;
    invalid_adjustment_preserves_claim(&case, &claim).await;

    let expired = case
        .proof(0, "/shared/expired", "/shared/expired")
        .with_expiry(1);
    assert_eq!(
        denied(case.claim(0, PROJECT, "expired", Some(&expired)).await),
        "FILE_ACCESS_REQUIRED"
    );
}

async fn absent_proof_and_overlap(case: &Case) {
    let args = claim_args("second");
    let missing = command(case, 1, "work_claim", args.clone(), &[]).await;
    assert_eq!(failure(missing), "FILE_ACCESS_REQUIRED");
    let overlap = command(case, 1, "work_claim", args, &["app.rs"]).await;
    assert_eq!(failure(overlap), "SCOPE_CONFLICT");
}

async fn invalid_adjustment_preserves_claim(case: &Case, claim: &Value) {
    let args = json!({"attempt_id":claim["id"],"claim_token":claim["claim_token"],
        "expected_revision":claim["revision"],"file_scopes":[{"path":"other.rs","access":"write"}]});
    let missing = command(case, 0, "work_scope_adjust", args.clone(), &[]).await;
    assert_eq!(failure(missing), "FILE_ACCESS_REQUIRED");
    assert_eq!(
        case.history(claim).await["file_scopes"],
        claim["file_scopes"]
    );
    let adjusted = success(command(case, 0, "work_scope_adjust", args, &["other.rs"]).await);
    assert_eq!(
        adjusted["file_scopes"][0]["canonical_key"],
        "/shared/other.rs"
    );
}

pub(crate) async fn signed_scope_batch() {
    let case = Case::build(|n| format!("scope-batch-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    for task in ["batch-one", "batch-two", "batch-three"] {
        case.ticket(PROJECT, task, false, false).await;
    }
    seed_triage(&case, &["batch-one", "batch-two", "batch-three"]).await;
    let prepare = json!({"triage_id":"triage","phase":"implementation","expected_revision":1,
        "tasks":[batch_member("batch-one","shared.rs"),batch_member("batch-two","shared.rs"),
                 batch_member("batch-three","unique.rs")]});
    let files = ["shared.rs", "shared.rs", "unique.rs"];
    let batch = success(command(&case, 0, "batch_prepare", prepare, &files).await);
    let claim = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],"policy_revision":batch["policy_revision"]});
    let missing = command(&case, 0, "batch_claim", claim.clone(), &["shared.rs"]).await;
    assert_invalid(missing);
    let swapped = command(
        &case,
        0,
        "batch_claim",
        claim.clone(),
        &["unique.rs", "shared.rs", "shared.rs"],
    )
    .await;
    assert_invalid(swapped);
    mcp::claim_frozen_batch(&case, claim, &files).await;
}

async fn seed_triage(case: &Case, tasks: &[&str]) {
    sqlx::query(
        "WITH plan AS (
        INSERT INTO checklist.triages(project_id,id,key,revision,name)
        VALUES($1,'triage','ID-T1',1,'Scoped batch') RETURNING project_id,id
      ) INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at)
        SELECT project_id, task, 1, id, task, clock_timestamp()
        FROM plan CROSS JOIN unnest($2::text[]) task",
    )
    .bind(PROJECT)
    .bind(tasks)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

fn batch_member(task: &str, path: &str) -> Value {
    json!({"task_id":task,"expected_revision":1,"file_scopes":[{"path":path,"access":"write"}]})
}

fn claim_args(task: &str) -> Value {
    json!({"task_id":task,"phase":"implementation","expected_revision":1,
        "file_scopes":[{"path":"app.rs","access":"write"}]})
}

async fn command(
    case: &Case,
    actor: usize,
    method: &'static str,
    args: Value,
    files: &[&str],
) -> Receipt {
    let access = &case.agents[actor].session.access_token;
    let (admission, binding, _) = case
        .fixture
        .service
        .mint_for_file_scopes(access, None)
        .await
        .unwrap();
    let proof = (!files.is_empty()).then(|| {
        signed(
            case,
            method,
            &args,
            (admission.command_id.as_uuid(), admission.proof(), binding),
            files,
        )
    });
    write_with_proof(case, actor, (method, &args), &admission, proof.as_ref())
        .await
        .unwrap()
}

async fn write_with_proof(
    case: &Case,
    actor: usize,
    (method, args): (&'static str, &Value),
    admission: &checklist_store_admission::Admission,
    proof: Option<&Value>,
) -> Result<Receipt, ReadError> {
    let origin = Origin::parse(ORIGIN).unwrap();
    let id = admission.command_id.to_string();
    let mutation = Mutation {
        command_id: &id,
        admission: Some(admission.proof()),
        signature: None,
    };
    case.fixture
        .service
        .write_workflow(
            &case.agents[actor].session.access_token,
            PROJECT,
            method,
            args,
            (mutation, proof.map(|proof| (&origin, proof))),
        )
        .await
}

fn signed(
    case: &Case,
    method: &str,
    args: &Value,
    (command_id, admission, binding): (
        uuid::Uuid,
        &str,
        checklist_domain::authority::FileScopeBinding,
    ),
    files: &[&str],
) -> Value {
    let storage = checklist_domain::authority::filesystem_storage_id(b"scoped-claim-fixture");
    let report = FileScopeReport {
        binding,
        root: "/shared".into(),
        storage: storage.clone(),
        files: files
            .iter()
            .map(|name| FileScope {
                storage_id: storage.clone(),
                canonical_path: format!("/shared/{name}"),
                declared_path: format!("/shared/{name}"),
                access: Access::Write,
            })
            .collect(),
    };
    sign_report(case, method, args, (command_id, admission), report)
}

fn sign_report(
    case: &Case,
    method: &str,
    args: &Value,
    (command_id, admission): (uuid::Uuid, &str),
    report: FileScopeReport,
) -> Value {
    let expiry = (OffsetDateTime::now_utc() + TimeDuration::seconds(30))
        .replace_nanosecond(0)
        .unwrap()
        .format(&Rfc3339)
        .unwrap();
    let identity = case.fixture.store.identity();
    let signature = case.key.sign(&Envelope {
        v: 1,
        purpose: FILE_SCOPE_PURPOSE.into(),
        server_id: identity.server_id,
        incarnation: identity.incarnation,
        origin: ORIGIN.into(),
        issuer_id: case.machine.issuer_id.clone(),
        issuer_generation: case.machine.issuer_generation.clone(),
        challenge_id: command_id,
        challenge_nonce: admission.strip_prefix("v1.").unwrap().into(),
        expires_at: expiry.clone(),
        method: method.into(),
        project_id: Some(PROJECT.into()),
        command_id,
        payload_sha256: report.payload(args.as_object().unwrap()).unwrap(),
    });
    serde_json::to_value(SignedFileScopes {
        report,
        expires_at: expiry,
        signature,
    })
    .unwrap()
}

fn success(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(data))) => data,
        _ => panic!("expected a scoped claim"),
    }
}

fn failure(receipt: Receipt) -> String {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Failure { code, .. }) => code,
        _ => panic!("expected a scoped claim refusal"),
    }
}

fn assert_invalid(receipt: Receipt) {
    let ReceiptOutcome::Terminal(Terminal::Failure {
        code,
        body: Some(ReceiptBody::Inline(details)),
    }) = receipt.outcome
    else {
        panic!("expected a structured scoped claim refusal");
    };
    assert_eq!(code, "FILE_ACCESS_REQUIRED");
    assert_eq!(details["reason"], "file_scope_proof_invalid");
}
