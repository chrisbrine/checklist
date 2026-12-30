#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled owner receipts"
)]
async fn revoked_owner_grant_keeps_exact_command_and_operation_recovery_ids() {
    let server = Assembly::start().await;
    let owner = &server.db.owner;
    let other = enroll_receipt_test_owner(&server).await;
    let edit = server.mint(owner).await;
    let args = json!({"expected_revision":1,"name":"Synthetic receipt recovery"});
    let proof = server
        .owner_headers("project_edit", Some(PROJECT), &args, &edit)
        .await;
    let submit = || {
        assembly::sign(
            server.command("project_edit", Some(PROJECT), &args, owner, &edit),
            owner,
            &proof,
            &server.db.owner_key,
        )
    };
    let (_, committed) = json_response(submit(), StatusCode::OK).await;
    assert_eq!(committed["command_id"], edit.id.to_string());
    let (_, operation) = assembly::response_json(
        server
            .owner_command(
                "task_purge_preview",
                Some(PROJECT),
                &json!({"task_id":"synthetic-task","expected_revision":1}),
            )
            .await,
        StatusCode::ACCEPTED,
    )
    .await;
    let op_id = operation["operation_id"].as_str().unwrap();
    let op_command = operation["command_id"].as_str().unwrap();
    revoke_receipt_test_grant(&server).await;
    assert_exact_receipt_ids(&server, submit(), edit.id, op_id, op_command).await;
    assert_nonmatching_receipt_ids_are_hidden(&server, &edit, &args, &other).await;
    assert_receipt_write_count(&server, edit.id).await;
}

async fn enroll_receipt_test_owner(server: &Assembly) -> Credentials {
    use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose};

    let owner = &server.db.owner;
    let key = Key::new();
    let target = key.target("other-owner-device", KeyPurpose::OwnerSigning);
    let purpose = EnrollmentPurpose::AdditionalOwner;
    let enrollment = identity_fixture::sign_command(
        &server.db,
        "POST /v1/auth/owner/enrollments",
        None,
        &json!({"purpose":purpose,"target":target,"machine":null}),
    )
    .await;
    let (_, approval) = server
        .db
        .service
        .approve_enrollment(
            &owner.access_token,
            enrollment.mutation(),
            target,
            None,
            purpose,
        )
        .await
        .unwrap();
    identity_fixture::pair(
        &server.db.service,
        Audience::Owner,
        &approval.unwrap(),
        &key,
    )
    .await
}

async fn revoke_receipt_test_grant(server: &Assembly) {
    sqlx::query(
        "UPDATE checklist.project_grants SET revoked_at=clock_timestamp()
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&server.db.owner.issuer_id)
    .execute(&server.db.pool)
    .await
    .unwrap();
}

async fn assert_exact_receipt_ids(
    server: &Assembly,
    submit: RequestBuilder,
    edit_id: uuid::Uuid,
    op_id: &str,
    op_command: &str,
) {
    let owner = &server.db.owner;
    for (request, expected) in [
        (submit, edit_id.to_string()),
        (
            server.get(&format!("/v1/commands/{}", edit_id), owner),
            edit_id.to_string(),
        ),
        (
            server.get(&format!("/v1/commands/{op_command}"), owner),
            op_command.to_owned(),
        ),
        (
            server.get(&format!("/v1/operations/{op_id}"), owner),
            op_command.to_owned(),
        ),
        (
            server.get_query(
                &format!("/v1/operations/{op_id}/wait"),
                owner,
                &[("wait_seconds", "1")],
            ),
            op_command.to_owned(),
        ),
    ] {
        let (_, reply) = json_response(request, StatusCode::CONFLICT).await;
        assert_eq!(reply["error"]["code"], "RECEIPT_UNAVAILABLE");
        assert_eq!(reply["command_id"], expected);
        assert!(reply.get("data").is_none());
    }
}

async fn assert_nonmatching_receipt_ids_are_hidden(
    server: &Assembly,
    edit: &assembly::Admission,
    args: &Value,
    other: &Credentials,
) {
    let owner = &server.db.owner;
    let (_, mismatch) = json_response(
        server.command(
            "project_edit",
            Some(PROJECT),
            &json!({"expected_revision":1,"name":"A different intent"}),
            owner,
            edit,
        ),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(mismatch.get("command_id").is_none());
    let (_, wrong_method) = json_response(
        server.command("project_archive", Some(PROJECT), args, owner, edit),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(wrong_method.get("command_id").is_none());
    let (_, wrong_scope) = json_response(
        server.command("project_edit", Some(OTHER_PROJECT), args, owner, edit),
        StatusCode::CONFLICT,
    )
    .await;
    assert_eq!(wrong_scope["error"]["code"], "IDEMPOTENCY_CONFLICT");
    assert!(wrong_scope.get("command_id").is_none());
    let (_, wrong_device) = json_response(
        server.get(&format!("/v1/commands/{}", edit.id), other),
        StatusCode::FORBIDDEN,
    )
    .await;
    assert!(wrong_device.get("command_id").is_none());
    let (_, unknown) = json_response(
        server.get(&format!("/v1/commands/{}", uuid::Uuid::new_v4()), owner),
        StatusCode::NOT_FOUND,
    )
    .await;
    assert!(unknown.get("command_id").is_none());
}

async fn assert_receipt_write_count(server: &Assembly, edit_id: uuid::Uuid) {
    let count: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.commands WHERE command_id=$1")
            .bind(edit_id.to_string())
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(count, 1);
    let project: (String, i64) =
        sqlx::query_as("SELECT name,revision FROM checklist.projects WHERE id=$1")
            .bind(PROJECT)
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
    assert_eq!(project, ("Synthetic receipt recovery".to_owned(), 2));
}
