//! Scenario fixture seeding for CL-726 PostgreSQL 19 integration tests.

use super::env::{Cl726Env, PROJECT, TRIAGE_PASS, json};

pub(super) async fn seed_scenarios(env: &Cl726Env) {
    let shared_path = "/server/crates/checklist-store-native/src/file_scopes.rs";
    seed_active_tickets(env, shared_path).await;
    seed_review_and_disjoint_tickets(env, shared_path).await;
    seed_regression_and_triage(env, shared_path).await;
    seed_manifests_and_attachments(env).await;
    seed_reviews_and_findings(env, shared_path).await;
}

async fn seed_active_tickets(env: &Cl726Env, shared_path: &str) {
    env.seed_ticket(
        PROJECT,
        ("t-shared", "CL-301", "active", "work"),
        (
            "Harden native file_scopes validation",
            "Tighten symlink handling in file_scopes.",
            json!(["Reject cross-root file_scopes escapes"]),
        ),
        (3, 2, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        ("att-shared", "t-shared", &env.worker_a.issuer_id, "active"),
        Some((shared_path, shared_path, "write")),
    )
    .await;
    env.seed_ticket(
        PROJECT,
        ("t-unscoped", "CL-302", "active", "work"),
        (
            "Parallel refactor without scopes",
            "Unscoped sibling task.",
            json!(["Complete cleanup"]),
        ),
        (1, 1, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        (
            "att-unscoped",
            "t-unscoped",
            &env.worker_b.issuer_id,
            "active",
        ),
        None,
    )
    .await;
}

async fn seed_review_and_disjoint_tickets(env: &Cl726Env, shared_path: &str) {
    env.seed_ticket(
        PROJECT,
        ("t-in-review", "CL-305", "review", "work"),
        (
            "Review file_scopes symlink checks",
            "Submitted manifest awaiting independent review over file_scopes.",
            json!(["Verify file_scopes canonical root check"]),
        ),
        (4, 2, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        (
            "att-impl-review",
            "t-in-review",
            &env.worker_a.issuer_id,
            "ended",
        ),
        Some((shared_path, shared_path, "write")),
    )
    .await;
    env.seed_ticket(
        PROJECT,
        ("t-disjoint", "CL-303", "review", "work"),
        (
            "Polish web viewer toolbar",
            "Update button spacing in apps/web/viewer.js.",
            json!(["Keep toolbar responsive"]),
        ),
        (1, 1, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        (
            "att-disjoint",
            "t-disjoint",
            &env.worker_b.issuer_id,
            "active",
        ),
        Some(("/apps/web/viewer.js", "/apps/web/viewer.js", "write")),
    )
    .await;
}

async fn seed_regression_and_triage(env: &Cl726Env, shared_path: &str) {
    env.seed_ticket(
        PROJECT,
        ("t-regression", "CL-304", "done", "bug"),
        (
            "Fix file_scopes symlink regression",
            "Prior regression in file_scopes canonical check.",
            json!(["Prevent file_scopes symlink regression"]),
        ),
        (5, 1, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        ("att-reg", "t-regression", &env.worker_a.issuer_id, "ended"),
        Some((shared_path, shared_path, "write")),
    )
    .await;
    for (mid, tid) in [
        ("tm-1", "t-shared"),
        ("tm-2", "t-unscoped"),
        ("tm-3", "t-disjoint"),
        ("tm-4", "t-in-review"),
    ] {
        sqlx::query(
            "INSERT INTO checklist.triage_memberships(project_id,id,revision,triage_id,task_id,joined_at,actor)
             VALUES($1,$2,1,$3,$4,statement_timestamp(),$5)",
        )
        .bind(PROJECT)
        .bind(mid)
        .bind(TRIAGE_PASS)
        .bind(tid)
        .bind(&env.worker_a.issuer_id)
        .execute(&env.fixture.pool)
        .await
        .unwrap();
    }
}

async fn seed_manifests_and_attachments(env: &Cl726Env) {
    let pool = &env.fixture.pool;
    let digest = vec![0xabu8; 32];
    let sha_hex = "ab".repeat(32);
    let manifest_details = json!({
        "author_principal": &env.worker_a.issuer_id,
        "evidence": {
            "source_capture": {
                "capture_id": "cap-shared-1", "sha256": sha_hex,
                "instruction_refs": [{"path": "server/crates/checklist-store-native/src/file_scopes.rs"}]
            },
            "artifact_refs": [{"artifact_id": "att-proof-1", "sha256": sha_hex}],
            "checks": [{"name": "checklist-store-native-unit", "result": "passed"}],
            "acceptance_evidence": [{
                "item": 0,
                "evidence_refs": [{
                    "kind": "carried", "producer": &env.worker_b.issuer_id,
                    "target": "man-prior-0", "sha256": sha_hex, "check_name": "carried_file_scope_gate"
                }]
            }]
        }
    });
    sqlx::query(
        "INSERT INTO checklist.manifests(project_id,id,revision,task_id,attempt_id,digest,acceptance_revision,created_at,details)
         VALUES($1,'man-shared-1',2,'t-in-review','att-impl-review',$2,2,statement_timestamp(),$3),
               ($1,'man-disjoint-1',1,'t-disjoint','att-disjoint',$2,1,statement_timestamp(),'{}'::jsonb),
               ($1,'man-reg-1',1,'t-regression','att-reg',$2,1,statement_timestamp(),'{}'::jsonb)",
    )
    .bind(PROJECT).bind(&digest).bind(manifest_details)
    .execute(pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET current_manifest_id='man-shared-1' WHERE project_id=$1 AND id='t-in-review'")
        .bind(PROJECT).execute(pool).await.unwrap();
    let cap_details = json!({
        "format": "checklist-source/1", "sha256": sha_hex, "base_revision": "1".repeat(40),
        "acceptance_revision": 2, "git_path": "/opt/homebrew/bin/git",
        "instruction_refs": [{"path": "server/crates/checklist-store-native/src/file_scopes.rs"}]
    });
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,actor,created_at,details)
         VALUES('cap-shared-1',$1,'t-in-review','source_capture',1,'att-impl-review','verified',$2,statement_timestamp(),$3)",
    )
    .bind(PROJECT).bind(&env.worker_a.issuer_id).bind(cap_details)
    .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,created_at,details)
         VALUES($1,'att-proof-1',1,'t-in-review','att-proof-1','file_scopes-report.txt','managed','available',$2,128,statement_timestamp(),'{\"local_path\":\"/Users/chris/secret.txt\"}'::jsonb)",
    )
    .bind(PROJECT).bind(&digest).execute(pool).await.unwrap();
}

async fn seed_reviews_and_findings(env: &Cl726Env, shared_path: &str) {
    let pool = &env.fixture.pool;
    sqlx::query(
        "INSERT INTO checklist.review_requests(project_id,id,revision,task_id,manifest_id,gate,state,created_at)
         VALUES($1,'rr-shared-open',2,'t-in-review','man-shared-1','review','queued',statement_timestamp()),
               ($1,'rr-disjoint-open',1,'t-disjoint','man-disjoint-1','review','queued',statement_timestamp()),
               ($1,'rr-reg-closed',1,'t-regression','man-reg-1','review','reject',statement_timestamp())",
    )
    .bind(PROJECT).execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,authorization_generation,review_request_id,manifest_id,gate,started_at)
         VALUES($1,'att-review-live',1,'t-in-review',$2,$2,'review','active',1,'rr-shared-open','man-shared-1','review',statement_timestamp())",
    )
    .bind(PROJECT).bind(&env.worker_b.issuer_id).execute(pool).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET active_attempt_id='att-review-live' WHERE project_id=$1 AND id='t-in-review'",
    )
    .bind(PROJECT).execute(pool).await.unwrap();
    let rev_details = json!({
        "reason": format!("Regression detected on {shared_path}"),
        "checks": [{"name": "prior_review_check", "result": "passed"}]
    });
    sqlx::query(
        "INSERT INTO checklist.reviews(project_id,id,revision,task_id,review_request_id,manifest_id,actor,gate,verdict,created_at,details)
         VALUES($1,'rev-reg-fail',2,'t-regression','rr-reg-closed','man-reg-1',$2,'review','reject',statement_timestamp(),$3)",
    )
    .bind(PROJECT).bind(&env.worker_b.issuer_id).bind(rev_details)
    .execute(pool).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.findings(project_id,id,revision,task_id,gate,severity,state,created_at,details)
         VALUES($1,'find-reg-1',2,'t-regression','review','blocking','resolved',statement_timestamp(),'{\"description\":\"Historical symlink bypass in file_scopes.rs\"}'::jsonb)",
    )
    .bind(PROJECT).execute(pool).await.unwrap();
}
