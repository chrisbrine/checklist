//! Acceptance [2]: strict read-only zero-mutation proof, stale revision recheck, authorization &
//! grant revocation, cross-project redaction, deleted/unavailable exclusion, and host-path redaction.

use super::env::{Cl726Env, Mcp, OTHER_PROJECT, PROJECT, json};

pub(super) async fn run(env: &Cl726Env, mcp_a: &mut Mcp, _mcp_b: &mut Mcp) {
    seed_security_fixtures(env).await;
    check_zero_mutations_and_stale_recheck(env, mcp_a).await;
    check_redaction_and_deleted_exclusion(env, mcp_a).await;
    check_authorization_and_revocation(env).await;
}

async fn seed_security_fixtures(env: &Cl726Env) {
    let shared_rel = "server/crates/checklist-store-native/src/secure_file.rs";
    seed_live_and_hidden_attachments(env, shared_rel).await;
    seed_deleted_and_foreign_tickets(env, shared_rel).await;
}

async fn seed_live_and_hidden_attachments(env: &Cl726Env, shared_rel: &str) {
    let host_path = format!("/srv/ai/workspaces/checklist/{shared_rel}");
    let private_host = format!("/Users/chris/private-checkout/{shared_rel}");
    env.seed_ticket(
        PROJECT,
        ("sec-live", "CL-701", "active", "work"),
        (
            "Secure live ticket",
            "Modifies secure_file.rs.",
            json!(["Keep secure_file safe"]),
        ),
        (5, 1, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        PROJECT,
        (
            "att-sec-live",
            "sec-live",
            &env.worker_b.issuer_id,
            "active",
        ),
        Some((&host_path, &private_host, "write")),
    )
    .await;
    let digest = vec![0x33u8; 32];
    sqlx::query(
        "INSERT INTO checklist.attachments(project_id,id,revision,task_id,artifact_id,name,mode,availability,sha256,size,unlinked,created_at)
         VALUES($1,'att-unlinked',1,'sec-live','att-unlinked','secure_file-unlinked.txt','managed','available',$2,64,true,statement_timestamp()),
               ($1,'att-missing',1,'sec-live','att-missing','secure_file-missing.txt','managed','missing',$2,64,false,statement_timestamp())",
    )
    .bind(PROJECT).bind(&digest).execute(&env.fixture.pool).await.unwrap();
}

async fn seed_deleted_and_foreign_tickets(env: &Cl726Env, shared_rel: &str) {
    let shared_canon = format!("/{shared_rel}");
    env.seed_ticket(
        PROJECT,
        ("sec-trashed", "CL-702", "queued", "work"),
        (
            "Trashed secure_file secret",
            "Trashed body mentioning secure_file.rs",
            json!(["Trashed item"]),
        ),
        (1, 1, (false, true, false)),
    )
    .await;
    env.seed_ticket(
        PROJECT,
        ("sec-purged", "CL-703", "done", "work"),
        (
            "Purged secure_file secret",
            "Purged body mentioning secure_file.rs",
            json!(["Purged item"]),
        ),
        (1, 1, (false, false, true)),
    )
    .await;
    env.seed_ticket(
        PROJECT,
        ("sec-archived", "CL-704", "done", "work"),
        (
            "Archived secure_file secret",
            "Archived body mentioning secure_file.rs",
            json!(["Archived item"]),
        ),
        (1, 1, (true, false, false)),
    )
    .await;
    env.seed_ticket(
        OTHER_PROJECT,
        ("beta-secret-task", "BETA-77", "active", "work"),
        (
            "Foreign confidential work",
            "Secret foreign project task.",
            json!(["Confidential"]),
        ),
        (2, 1, (false, false, false)),
    )
    .await;
    env.seed_attempt_with_scope(
        OTHER_PROJECT,
        (
            "att-beta-secret",
            "beta-secret-task",
            &env.worker_b.issuer_id,
            "active",
        ),
        Some((&shared_canon, &shared_canon, "write")),
    )
    .await;
}

async fn check_zero_mutations_and_stale_recheck(env: &Cl726Env, mcp_a: &mut Mcp) {
    let before = env.table_counts().await;
    let out = env
        .call_ok(
            mcp_a,
            json!({
                "project_id": PROJECT,
                "paths": ["server/crates/checklist-store-native/src/secure_file.rs"],
                "expected_task_revisions": {"CL-701": 2}
            }),
        )
        .await;
    let after = env.table_counts().await;
    assert_eq!(
        before, after,
        "work_impact_preview must perform ZERO database writes"
    );
    assert_zero_side_effects(&out);
    assert_stale_recheck(&out);
}

fn assert_zero_side_effects(out: &serde_json::Value) {
    assert_eq!(out["read_only"], true);
    assert_eq!(out["grants_authority"], false);
    for key in [
        "claims_created",
        "reservations_created",
        "evidence_invalidated",
        "builds_started",
        "reviews_started",
        "dispatches_created",
    ] {
        assert_eq!(out["side_effects"][key], 0, "side_effects.{key}: {out}");
    }
}

fn assert_stale_recheck(out: &serde_json::Value) {
    assert_eq!(out["stale_inputs"], true, "{out}");
    assert_eq!(out["recheck_before_action"], true, "{out}");
    let details = out["stale_input_details"].as_array().unwrap();
    assert_eq!(details.len(), 1, "{details:?}");
    assert_eq!(details[0]["key"], "CL-701");
    assert_eq!(details[0]["expected_revision"], 2);
    assert_eq!(details[0]["actual_revision"], 5);
    assert_eq!(details[0]["reason"], "revision_mismatch");
}

async fn check_redaction_and_deleted_exclusion(env: &Cl726Env, mcp_a: &mut Mcp) {
    let out = env
        .call_ok(
            mcp_a,
            json!({
                "project_id": PROJECT,
                "paths": ["server/crates/checklist-store-native/src/secure_file.rs"],
                "keywords": ["secure_file"]
            }),
        )
        .await;

    // Cross-project write conflict is reported ONLY as a redacted protected_resource_conflict.
    let conflicts = out["active_scope_conflicts"].as_array().unwrap();
    assert!(
        conflicts
            .iter()
            .any(|c| c["kind"] == "protected_resource_conflict" && c["holder"]["redacted"] == true),
        "expected redacted cross-project conflict: {conflicts:?}"
    );
    assert!(
        conflicts.iter().any(|c| c["key"] == "CL-701"
            && c["reserved_path"] == "server/crates/checklist-store-native/src/secure_file.rs"),
        "expected sanitized same-project overlap: {conflicts:?}"
    );

    let raw = out.to_string();
    for forbidden in [
        OTHER_PROJECT,
        "BETA-77",
        "beta-secret-task",
        "att-beta-secret",
        "Foreign confidential",
        "CL-702",
        "CL-703",
        "CL-704",
        "Trashed secure_file",
        "Purged secure_file",
        "Archived secure_file",
        "att-unlinked",
        "att-missing",
        "/srv/ai/workspaces",
        "/Users/chris",
        "private-checkout",
    ] {
        assert!(
            !raw.contains(forbidden),
            "forbidden string {forbidden:?} leaked in {raw}"
        );
    }
}

async fn check_authorization_and_revocation(env: &Cl726Env) {
    let mut alpha = env.client(&env.alpha_only);
    let foreign = env
        .call_err(
            &mut alpha,
            json!({"project_id": OTHER_PROJECT, "paths": ["server/crates/checklist-store-native/src/secure_file.rs"]}),
        )
        .await;
    assert_eq!(foreign["error"]["code"], "FORBIDDEN", "{foreign}");

    // Passing a foreign, trashed, or purged ticket key in expected_task_revisions, or an archived
    // ticket as task_id, must uniformly return NOT_FOUND without leaking internal UUIDs.
    for payload in [
        json!({
            "project_id": PROJECT,
            "paths": ["server/crates/checklist-store-native/src/secure_file.rs"],
            "expected_task_revisions": {"BETA-77": 2}
        }),
        json!({
            "project_id": PROJECT,
            "paths": ["server/crates/checklist-store-native/src/secure_file.rs"],
            "expected_task_revisions": {"CL-702": 1}
        }),
        json!({
            "project_id": PROJECT,
            "paths": ["server/crates/checklist-store-native/src/secure_file.rs"],
            "expected_task_revisions": {"CL-703": 1}
        }),
        json!({
            "project_id": PROJECT,
            "task_id": "CL-704",
            "paths": ["server/crates/checklist-store-native/src/secure_file.rs"]
        }),
    ] {
        let resp = env.call_err(&mut alpha, payload).await;
        assert_eq!(resp["error"]["code"], "NOT_FOUND", "{resp}");
        let raw = resp.to_string();
        assert!(
            !raw.contains("sec-trashed")
                && !raw.contains("sec-purged")
                && !raw.contains("sec-archived"),
            "internal ID leaked: {raw}"
        );
    }

    // Revoking project grant denies subsequent preview calls with NOT_AUTHORIZED.
    sqlx::query("UPDATE checklist.project_grants SET revoked_at = statement_timestamp() WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&env.alpha_only.issuer_id).execute(&env.fixture.pool).await.unwrap();
    let revoked = env
        .call_err(
            &mut alpha,
            json!({"project_id": PROJECT, "paths": ["server/crates/checklist-store-native/src/secure_file.rs"]}),
        )
        .await;
    assert_eq!(revoked["error"]["code"], "NOT_AUTHORIZED", "{revoked}");
}
