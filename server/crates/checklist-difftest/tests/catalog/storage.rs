use super::*;
use checklist_object_operations::versions::Issuer;

#[tokio::test]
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
            assert_storage_selection(&server, &caller, tool, args).await;
        }
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and broker"
)]
async fn storage_object_authority_rechecks_each_grant_layer() {
    for role in ["worker", "reviewer", "combined"] {
        let (server, caller) = evidence_caller("authority", role).await;
        for &capability in EVIDENCE_TOOLS {
            assert_storage_grant_layers(&server, &caller, role, capability).await;
        }
    }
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
