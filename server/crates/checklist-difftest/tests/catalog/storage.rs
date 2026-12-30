use super::*;
use checklist_object_operations::versions::Issuer;

#[checklist_test_pg::pg_test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "needs L2: scoped evidence")]
async fn storage_reviewer_and_combined_calls_reach_scoped_evidence() {
    for (role, representation) in [("reviewer", "original"), ("combined", "preview")] {
        let (server, caller) = evidence_caller("evidence-selection", role).await;
        let catalog = direct_catalog(&server, &caller.access_token).await;
        let (_, reply) = json_response(
            server.get_query(
                "/v1/queries/attachment_read",
                &caller,
                &[
                    ("project_id", PROJECT),
                    ("attachment_id", "absent-storage-fixture"),
                ],
            ),
            StatusCode::NOT_FOUND,
        )
        .await;
        assert_eq!(reply["error"]["code"], "NOT_FOUND");
        assert_storage_tools(&server, &caller, &catalog, role, representation).await;
    }
}

async fn assert_storage_tools(
    server: &Assembly,
    caller: &Credentials,
    catalog: &BTreeMap<String, Value>,
    role: &str,
    representation: &str,
) {
    for (tool, args) in [
        (
            "attachment_read",
            json!({"attachment_id":"absent-storage-fixture","representation":representation,"object_version":2}),
        ),
        (
            "attachment_read_release",
            json!({"read_hold_id":"absent-storage-hold"}),
        ),
    ] {
        assert!(catalog.contains_key(tool), "{role}/{tool}");
        assert_storage_selection(server, caller, tool, args).await;
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and broker"
)]
async fn storage_object_authority_rechecks_each_grant_layer() {
    for role in ["worker", "reviewer", "combined"] {
        assert_role_storage_grant_layers(role).await;
    }
}

async fn assert_role_storage_grant_layers(role: &str) {
    let (server, caller) = evidence_caller("authority", role).await;
    for &capability in EVIDENCE_TOOLS {
        assert_storage_grant_layers(&server, &caller, role, capability).await;
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and broker"
)]
async fn storage_worker_gains_reviewer_access_only_with_full_grants() {
    let (server, caller) = evidence_caller("full-authority", "worker").await;
    let mut tx = server.db.pool.begin().await.unwrap();
    let session = &caller.issuer_id;
    sqlx::query(
        r#"UPDATE checklist.project_grants SET capabilities='["full"]'
           WHERE project_id=$2 AND issuer_id=(SELECT machine_id FROM checklist.sessions WHERE id=$1)"#,
    )
    .bind(session)
    .bind(PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    for statement in [
        r#"UPDATE checklist.project_grants SET capabilities='["full"]' WHERE issuer_id=$1"#,
        r#"UPDATE checklist.identity_workspace_capabilities SET capabilities='["full"]'
           WHERE workspace_id=(SELECT workspace_id FROM checklist.identity_broker_sessions WHERE session_id=$1)"#,
        r#"UPDATE checklist.identity_broker_sessions SET attestation=jsonb_set(attestation,'{capabilities}','["full"]')
           WHERE session_id=$1"#,
    ] {
        assert!(!object_capability(&mut tx, session, "reviewer", "attachment_read").await);
        sqlx::query(statement)
            .bind(session)
            .execute(&mut *tx)
            .await
            .unwrap();
    }
    assert!(object_capability(&mut tx, session, "worker", "attachment_read").await);
    assert!(object_capability(&mut tx, session, "reviewer", "attachment_read").await);
    assert!(!object_capability(&mut tx, session, "worker", "full").await);
    tx.rollback().await.unwrap();
}

async fn object_capability(
    db: &mut sqlx::PgConnection,
    session: &str,
    role: &str,
    action: &str,
) -> bool {
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.object_authority($1,$2,false,$3,$4,false))",
    )
    .bind(session)
    .bind(PROJECT)
    .bind(role)
    .bind(action)
    .fetch_one(db)
    .await
    .unwrap()
}

async fn assert_storage_grant_layers(
    server: &Assembly,
    caller: &Credentials,
    role: &str,
    capability: &'static str,
) {
    let issuer = Issuer {
        id: &caller.issuer_id,
        owner: false,
        capability,
        write: capability.ends_with("release"),
    };
    let mut tx = server.db.pool.begin().await.unwrap();
    issuer.lock(&mut tx, PROJECT).await.unwrap();
    tx.rollback().await.unwrap();
    for statement in [
        "UPDATE checklist.project_grants SET capabilities='[]' WHERE issuer_id=$1",
        "UPDATE checklist.project_grants SET capabilities='[]' WHERE issuer_id IN (SELECT machine_id FROM checklist.sessions WHERE id=$1)",
        "UPDATE checklist.identity_workspace_capabilities SET capabilities='[]' WHERE workspace_id IN (SELECT workspace_id FROM checklist.identity_broker_sessions WHERE session_id=$1)",
        "UPDATE checklist.identity_broker_sessions SET attestation=jsonb_set(attestation,'{capabilities}','[]') WHERE session_id=$1",
        "UPDATE checklist.identity_broker_sessions SET attestation=jsonb_set(attestation,'{roles}','[]') WHERE session_id=$1",
    ] {
        let mut tx = server.db.pool.begin().await.unwrap();
        sqlx::query(statement)
            .bind(&caller.issuer_id)
            .execute(&mut *tx)
            .await
            .unwrap();
        assert!(
            matches!(
                issuer.lock(&mut tx, PROJECT).await,
                Err(checklist_object_operations::versions::Error::Forbidden)
            ),
            "{role}/{capability}/{statement}"
        );
        tx.rollback().await.unwrap();
    }
}

async fn assert_storage_selection(
    server: &Assembly,
    caller: &Credentials,
    tool: &str,
    mut args: Value,
) {
    let admitted = server.mint(caller).await;
    let (_, reply) = json_response(
        server.command(tool, Some(PROJECT), &args, caller, &admitted),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert_eq!(reply["error"]["code"], "NOT_FOUND", "{tool}/HTTP");
    let admitted = server.mint(caller).await;
    args["project_id"] = json!(PROJECT);
    let request = metadata_tool(
        server,
        &caller.access_token,
        tool,
        admitted.id,
        Some(&admitted.proof),
        args.clone(),
    );
    let (_, reply) = json_response(request, StatusCode::OK).await;
    assert_eq!(
        reply["result"]["structuredContent"]["error"]["code"], "NOT_FOUND",
        "{tool}/MCP"
    );
    args["project_id"] = json!(OTHER_PROJECT);
    super::support::assert_admitted_refusal(server, caller, tool, args, "FORBIDDEN").await;
}
