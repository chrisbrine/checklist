use super::*;
use identity_fixture::Key;

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled signed command path"
)]
async fn invalid_owner_proof_is_forbidden_without_a_command_receipt() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let wrong_signer = Key::new();
    for (method, args) in [
        (
            "project_edit",
            json!({"expected_revision":1,"name":"Synthetic project edit"}),
        ),
        (
            "task_purge_preview",
            json!({"task_id":"synthetic-task","expected_revision":1}),
        ),
    ] {
        let issued = server.mint(owner).await;
        let envelope = server
            .owner_headers(method, Some(PROJECT), &args, &issued)
            .await;
        let request = assembly::sign(
            server.command(method, Some(PROJECT), &args, owner, &issued),
            owner,
            &envelope,
            &wrong_signer,
        );
        let (_, error) = json_response(request, StatusCode::FORBIDDEN).await;
        assert_eq!(error["error"]["code"], "OWNER_PROOF_REFUSED", "{method}");
        assert!(error.get("command_id").is_none());
        assert!(error.get("command_outcome").is_none());
        let present: bool =
            sqlx::query_scalar("SELECT EXISTS(SELECT FROM checklist.commands WHERE command_id=$1)")
                .bind(issued.id.to_string())
                .fetch_one(&server.db.pool)
                .await
                .unwrap();
        assert!(!present, "{method}");
    }
}
