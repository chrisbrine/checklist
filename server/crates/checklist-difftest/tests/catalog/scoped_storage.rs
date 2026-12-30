use super::*;

#[checklist_test_pg::pg_test]
#[cfg_attr(not(feature = "assembled-3i"), ignore = "needs L2: scoped metadata")]
async fn attachment_metadata_default_does_not_admit_a_byte_read() {
    for role in ["worker", "reviewer", "combined"] {
        assert_metadata_default_for_role(role).await;
    }
}

async fn assert_metadata_default_for_role(role: &str) {
    let (server, caller) = evidence_caller("metadata-default", role).await;
    for mut args in [
        json!({"project_id":PROJECT,"attachment_id":"absent-attachment"}),
        json!({"project_id":PROJECT,"attachment_id":"absent-attachment","representation":"metadata"}),
    ] {
        let reply = catalog_tool(&server, &caller, "attachment_read", args.clone()).await;
        let data = &reply["result"]["structuredContent"];
        assert_eq!(data["error"]["code"], "NOT_FOUND");
        assert!(data.get("command_id").is_none());
        assert!(data.get("command_outcome").is_none());
        args["project_id"] = json!(OTHER_PROJECT);
        assert_assembled_refusal(
            &server,
            &caller.access_token,
            "attachment_read",
            args,
            "FORBIDDEN",
        )
        .await;
    }
}

#[checklist_test_pg::pg_test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "needs L2: PostgreSQL and HTTPS"
)]
async fn attachment_list_pages_return_only_current_scoped_metadata() {
    let server = Assembly::start().await;
    let caps = ["attachment_list"];
    let (key, machine) = server.machine(&caps).await;
    let caller = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "attachment-pages", &caps),
        )
        .await;
    let task = catalog_ticket(&server, "Attachment pages").await;
    let task_id = task.as_str().unwrap();
    for (id, unlinked) in [("page-a", false), ("page-b", false), ("page-hidden", true)] {
        sqlx::query("INSERT INTO checklist.attachments(project_id,id,task_id,revision,name,mode,availability,details,unlinked)
            VALUES($1,$2,$3,1,$2,'managed','original_missing',$4,$5)")
            .bind(PROJECT).bind(id).bind(task_id)
            .bind(json!({"description":"Metadata fixture","relative_path":"synthetic/private"}))
            .bind(unlinked).execute(&server.db.pool).await.unwrap();
    }
    let args = json!({"project_id":PROJECT,"task_id":task,"limit":1});
    let reply = catalog_tool(&server, &caller, "attachment_list", args.clone()).await;
    let first = &reply["result"]["structuredContent"];
    assert_eq!(first["total"], 2);
    assert_eq!(first["attachments"][0]["id"], "page-a");
    assert!(first["attachments"][0].get("relative_path").is_none());
    assert_eq!(first["has_more"], true);
    let mut next = args;
    next["cursor"] = first["next_cursor"].clone();
    let reply = catalog_tool(&server, &caller, "attachment_list", next.clone()).await;
    let last = &reply["result"]["structuredContent"];
    assert_eq!(last["attachments"][0]["id"], "page-b");
    assert_eq!(last["has_more"], false);
    next["project_id"] = json!(OTHER_PROJECT);
    assert_assembled_refusal(
        &server,
        &caller.access_token,
        "attachment_list",
        next,
        "FORBIDDEN",
    )
    .await;
}
