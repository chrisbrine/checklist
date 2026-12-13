use super::*;

pub(crate) async fn settings() {
    let (server, project) = registry_project().await;
    sqlx::query(
        "UPDATE checklist.projects SET settings_revision=2,
        details=details || '{\"accent\":\"teal\",\"capture_defaults\":{\"default_kind\":\"bug\"},
          \"icon_path\":\"private-path\",\"icon_asset\":{\"id\":\"example-icon\",\"path\":\"private-path\"}}'
        WHERE id=$1",
    )
    .bind(&project).execute(&server.fixture.pool).await.unwrap();
    let read = server
        .worker_call(
            "project_settings_get",
            &json!({"project_id":project,"revision":2}),
        )
        .await;
    let data = &read["data"];
    assert_eq!(data["settings_revision"], 2, "{read}");
    assert_eq!(data["name"], "Schema contract");
    assert!(data["taxonomy_revision"].is_number());
    assert_eq!(data["accent"], "teal");
    assert_eq!(data["capture_defaults"]["default_kind"], "bug");
    assert_eq!(data["icon_asset"]["id"], "example-icon");
    assert!(data["icon_asset"].get("path").is_none());
    assert!(data.get("icon_path").is_none());
    let old = server
        .worker_call(
            "project_settings_get",
            &json!({"project_id":project,"revision":1}),
        )
        .await;
    assert_eq!(old["error"]["code"], "NOT_FOUND", "{old}");
}

pub(crate) async fn policy() {
    let (server, project) = registry_project().await;
    let proposed = json!({"required_gates":["review"]});
    let args = json!({"project_id":project,"policy":proposed});
    let reply = server.worker_call("policy_preview", &args).await;
    let preview = &reply["data"];
    assert!(preview["digest"].is_string(), "{reply}");
    assert!(reply.get("operation_id").is_none());
    let mut forbidden = proposed.clone();
    forbidden["coordinator_session_id"] = json!("invented-coordinator");
    let refusal = server
        .worker_call(
            "policy_preview",
            &json!({"project_id":project,"policy":forbidden}),
        )
        .await;
    assert_eq!(refusal["error"]["code"], "INVALID_INPUT", "{refusal}");
    let mut revisioned = args;
    revisioned["expected_revision"] = preview["project_revision"].clone();
    let proposal = policy_write(&server, "policy_propose", &revisioned).await;
    let data = &proposal["data"];
    assert!(data["id"].is_string(), "{proposal}");
    assert_eq!(data["digest"], preview["digest"]);
    let applied = policy_write(&server, "policy_apply", &json!({"project_id":project,"proposal_id":data["id"],
        "digest":data["digest"],"expected_revision":preview["project_revision"],"reason":"Contract check"})).await;
    assert_eq!(
        applied["data"]["policy"]["required_gates"],
        json!(["review"]),
        "{applied}"
    );
    assert_historical_coordinator(&server, &project).await;
}

async fn assert_historical_coordinator(server: &Server, project: &str) {
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details,
          '{policy,coordinator_session_id}', '\"old-coordinator\"'::jsonb) WHERE id=$1",
    )
    .bind(project)
    .execute(&server.fixture.pool)
    .await
    .unwrap();
    let preview = server
        .worker_call("policy_preview", &json!({"project_id":project,"policy":{}}))
        .await;
    assert_eq!(
        preview["data"]["policy"]["coordinator_session_id"], "old-coordinator",
        "{preview}"
    );
}

async fn policy_write(server: &Server, method: &str, args: &Value) -> Value {
    let result = server.worker_call(method, args).await;
    assert_eq!(result["command_outcome"], "succeeded", "{result}");
    assert!(result.get("operation_id").is_none());
    result
}

async fn registry_project() -> (Server, String) {
    let server = Server::start_routes(|fixture| {
        let origin = checklist_domain::identity::Origin::parse("https://identity.example").unwrap();
        fixture.registry(origin).routers().ordinary
    })
    .await;
    let created = server
        .invoke(
            "project_create",
            &json!({"name":"Schema contract","key_prefix":"PC"}),
        )
        .await;
    let project = created["data"]["id"]
        .as_str()
        .unwrap_or_else(|| panic!("{created}"))
        .to_owned();
    server.enroll_worker(&project).await;
    (server, project)
}
