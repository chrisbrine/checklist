//! PG 19 refusal parity for signed file-scope reservations on `work_claim` and `batch_claim` (CL-553).

use super::*;
use checklist_domain::authority::FileScopeBinding;
use checklist_store_admission::Admission;

#[checklist_test_pg::pg_test]
async fn signed_scope_refuses_stale_binding_foreign_session_and_path_escape() {
    let case = Case::build(|n| format!("scope-refusal-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    for task in ["escape-path", "foreign-sess", "stale-rev", "revoked-grant"] {
        case.ticket(PROJECT, task, false, false).await;
    }
    assert_path_escape_refused(&case).await;

    let foreign_args = claim_args("foreign-sess");
    assert_foreign_proof_invalid(&case, ("work_claim", &foreign_args), &["app.rs"]).await;
    let proof_a = case.proof(0, "/shared/app.rs", "/shared/app.rs");
    assert_eq!(
        denied(case.claim(1, PROJECT, "foreign-sess", Some(&proof_a)).await),
        "FILE_ACCESS_REQUIRED"
    );
    assert_eq!(attempts_for(&case, &["foreign-sess"]).await, 0);

    let stale_args = claim_args("stale-rev");
    assert_stale_proof_invalid(&case, ("work_claim", &stale_args), &["app.rs"]).await;
    let stale_verified = case.proof(0, "/shared/app.rs", "/shared/app.rs");
    assert_eq!(
        denied(
            case.claim(0, PROJECT, "stale-rev", Some(&stale_verified))
                .await
        ),
        "FILE_ACCESS_REQUIRED"
    );
    assert_eq!(attempts_for(&case, &["stale-rev"]).await, 0);

    assert_revoked_grant_refused(&case).await;
}

#[checklist_test_pg::pg_test]
async fn signed_scope_batch_enforces_absent_proof_overlap_and_foreign_session() {
    let case = Case::build(|n| format!("scope-batch-refusal-{n}"), "codex_container").await;
    case.fixture.store.prepare_event_window().await.unwrap();
    for task in ["blocker", "member-one", "member-two"] {
        case.ticket(PROJECT, task, false, false).await;
    }
    seed_triage(&case, &["member-one", "member-two"]).await;
    let prepare = json!({
        "triage_id": "triage",
        "phase": "implementation",
        "expected_revision": 1,
        "tasks": [
            batch_member("member-one", "unique.rs"),
            batch_member("member-two", "shared.rs"),
        ],
    });
    let files = ["unique.rs", "shared.rs"];
    let batch = success(command(&case, 0, "batch_prepare", prepare, &files).await);
    let claim = json!({
        "batch_id": batch["id"],
        "expected_revision": batch["revision"],
        "policy_revision": batch["policy_revision"],
    });
    let batch_tasks = ["member-one", "member-two"];

    let absent = command(&case, 0, "batch_claim", claim.clone(), &[]).await;
    assert_eq!(failure(absent), "FILE_ACCESS_REQUIRED");
    assert_eq!(attempts_for(&case, &batch_tasks).await, 0);

    let block_args = json!({
        "task_id": "blocker",
        "phase": "implementation",
        "expected_revision": 1,
        "file_scopes": [{"path": "shared.rs", "access": "write"}],
    });
    let _ = success(command(&case, 1, "work_claim", block_args, &["shared.rs"]).await);
    let overlap = command(&case, 0, "batch_claim", claim.clone(), &files).await;
    assert_eq!(failure(overlap), "SCOPE_CONFLICT");
    assert_eq!(attempts_for(&case, &batch_tasks).await, 0);

    assert_foreign_proof_invalid(&case, ("batch_claim", &claim), &files).await;
    assert_stale_proof_invalid(&case, ("batch_claim", &claim), &files).await;
    assert_eq!(attempts_for(&case, &batch_tasks).await, 0);
}

async fn assert_path_escape_refused(case: &Case) {
    let args = claim_args("escape-path");
    for escaped in ["/outside/app.rs", "/shared-escape/app.rs"] {
        let (admission, binding) = mint(case, 0).await;
        let report = FileScopeReport {
            binding,
            root: "/shared".into(),
            storage: STORAGE.into(),
            files: vec![FileScope {
                storage_id: STORAGE.into(),
                canonical_path: escaped.into(),
                declared_path: "/shared/app.rs".into(),
                access: Access::Write,
            }],
        };
        let proof = sign_report(
            case,
            "work_claim",
            &args,
            (admission.command_id.as_uuid(), admission.proof()),
            report,
        );
        let receipt = write_with_proof(case, 0, ("work_claim", &args), &admission, Some(&proof))
            .await
            .unwrap();
        assert_invalid(receipt);
    }
    assert_eq!(attempts_for(case, &["escape-path"]).await, 0);
}

async fn assert_foreign_proof_invalid(
    case: &Case,
    (method, args): (&'static str, &Value),
    files: &[&str],
) {
    let (_, binding_a) = mint(case, 0).await;
    let (admission_b, _) = mint(case, 1).await;
    let proof = signed(
        case,
        method,
        args,
        (
            admission_b.command_id.as_uuid(),
            admission_b.proof(),
            binding_a,
        ),
        files,
    );
    let receipt = write_with_proof(case, 1, (method, args), &admission_b, Some(&proof))
        .await
        .unwrap();
    assert_invalid(receipt);
}

async fn assert_stale_proof_invalid(
    case: &Case,
    (method, args): (&'static str, &Value),
    files: &[&str],
) {
    let (admission, stale_binding) = mint(case, 0).await;
    bump_workspace_revision(case, &case.agents[0].binding.workspace_id).await;
    let proof = signed(
        case,
        method,
        args,
        (
            admission.command_id.as_uuid(),
            admission.proof(),
            stale_binding,
        ),
        files,
    );
    let receipt = write_with_proof(case, 0, (method, args), &admission, Some(&proof))
        .await
        .unwrap();
    assert_invalid(receipt);
}

async fn assert_revoked_grant_refused(case: &Case) {
    let args = claim_args("revoked-grant");
    revoke_workspace(case, "secondary-root").await;
    let (admission, mut secondary) = mint(case, 0).await;
    secondary.workspace_id = "secondary-root".into();
    let proof = signed(
        case,
        "work_claim",
        &args,
        (admission.command_id.as_uuid(), admission.proof(), secondary),
        &["app.rs"],
    );
    let receipt = write_with_proof(case, 0, ("work_claim", &args), &admission, Some(&proof))
        .await
        .unwrap();
    assert_invalid(receipt);

    let (admission, live_binding) = mint(case, 0).await;
    let live_proof = signed(
        case,
        "work_claim",
        &args,
        (
            admission.command_id.as_uuid(),
            admission.proof(),
            live_binding,
        ),
        &["app.rs"],
    );
    revoke_workspace(case, &case.agents[0].binding.workspace_id).await;
    let revoked = write_with_proof(
        case,
        0,
        ("work_claim", &args),
        &admission,
        Some(&live_proof),
    )
    .await;
    assert!(matches!(revoked, Err(ReadError::Auth(_))));
    assert_eq!(attempts_for(case, &["revoked-grant"]).await, 0);
}

async fn mint(case: &Case, actor: usize) -> (Admission, FileScopeBinding) {
    let (admission, binding, _) = case
        .fixture
        .service
        .mint_for_file_scopes(&case.agents[actor].session.access_token, None)
        .await
        .unwrap();
    (admission, binding)
}

async fn bump_workspace_revision(case: &Case, workspace_id: &str) {
    sqlx::query("UPDATE checklist.workspace_grants SET revision=revision+1 WHERE id=$1")
        .bind(workspace_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    sqlx::query(
        "UPDATE checklist.identity_broker_sessions
         SET workspace_revision=workspace_revision+1 WHERE workspace_id=$1",
    )
    .bind(workspace_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
}

async fn revoke_workspace(case: &Case, workspace_id: &str) {
    sqlx::query("UPDATE checklist.workspace_grants SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(workspace_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
}

async fn attempts_for(case: &Case, tasks: &[&str]) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=ANY($2)",
    )
    .bind(PROJECT)
    .bind(tasks)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}
