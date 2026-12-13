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
    assert_edit_revisions(&server, &project, data).await;
}

async fn assert_edit_revisions(server: &Server, project: &str, initial: &Value) {
    let renamed = edit_project(server, project, initial, json!({"name":"Renamed project"})).await;
    assert_eq!(renamed["name"], "Renamed project");
    let brief = edit_project(server, project, &renamed, json!({"brief":"Revised brief"})).await;
    assert_eq!(brief["name"], "Renamed project");
    assert_eq!(brief["brief"], "Revised brief");
    let owner = &server.fixture.owner.access_token;
    let (status, _, packet) = http_settings(server, owner, project, 4, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(packet["data"]["brief"], "Revised brief");
    let (status, _, packet) = http_settings(server, owner, project, 3, None).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(packet["error"]["details"]["settings_revision"], 4);
    assert_taxonomy_and_icon_revisions(server, project, &brief).await;
}

async fn edit_project(server: &Server, project: &str, before: &Value, mut patch: Value) -> Value {
    patch["project_id"] = json!(project);
    patch["expected_revision"] = before["revision"].clone();
    let edited = policy_write(server, "project_edit", &patch).await;
    let current = settings_after_write(server, project, before).await;
    assert_eq!(
        edited["data"]["settings_revision"],
        current["settings_revision"]
    );
    current
}

async fn settings_after_write(server: &Server, project: &str, before: &Value) -> Value {
    let prior = before["settings_revision"].as_i64().unwrap();
    let current = server
        .worker_call(
            "project_settings_get",
            &json!({"project_id":project,"revision":prior+1}),
        )
        .await;
    assert_eq!(current["data"]["settings_revision"], prior + 1, "{current}");
    let old = server
        .worker_call(
            "project_settings_get",
            &json!({"project_id":project,"revision":prior}),
        )
        .await;
    assert_eq!(old["error"]["code"], "NOT_FOUND", "{old}");
    assert_http_revision(server, project, prior, &current, &old).await;
    current["data"].clone()
}

async fn assert_http_revision(
    server: &Server,
    project: &str,
    prior: i64,
    current: &Value,
    old: &Value,
) {
    let access = &server.worker.get().unwrap().access_token;
    let (status, etag, http) = http_settings(server, access, project, prior + 1, None).await;
    assert_eq!(status, StatusCode::OK);
    assert_eq!(http["data"], current["data"]);
    let (status, _, http) =
        http_settings(server, access, project, prior, Some(&etag.unwrap())).await;
    assert_eq!(status, StatusCode::NOT_FOUND);
    assert_eq!(http["error"]["code"], old["error"]["code"]);
    assert_eq!(http["error"]["details"], old["error"]["details"]);
}

async fn http_settings(
    server: &Server,
    access: &str,
    project: &str,
    revision: i64,
    validator: Option<&str>,
) -> (StatusCode, Option<String>, Value) {
    let request = server
        .client
        .get(format!(
            "{}/v1/projects/{project}/settings?revision={revision}",
            server.base
        ))
        .bearer_auth(access);
    let request = match validator {
        Some(tag) => request.header("if-none-match", tag),
        None => request,
    };
    let response = request.send().await.unwrap();
    let status = response.status();
    let tag = response
        .headers()
        .get("etag")
        .map(|tag| tag.to_str().unwrap().to_owned());
    let body = response.text().await.unwrap();
    (
        status,
        tag,
        serde_json::from_str(&body).unwrap_or(Value::Null),
    )
}

async fn assert_taxonomy_and_icon_revisions(server: &Server, project: &str, initial: &Value) {
    policy_write(
        server,
        "status_create",
        &json!({
            "project_id":project,"name":"Custom parked","category":"parked"
        }),
    )
    .await;
    let taxonomy = settings_after_write(server, project, initial).await;
    assert_eq!(
        taxonomy["taxonomy_revision"],
        initial["taxonomy_revision"].as_i64().unwrap() + 1
    );
    policy_write(
        server,
        "project_icon_clear",
        &json!({
            "project_id":project,"expected_revision":taxonomy["revision"]
        }),
    )
    .await;
    let cleared = settings_after_write(server, project, &taxonomy).await;
    assert!(cleared.get("icon_asset").is_none());
}

pub(crate) async fn policy() {
    let (server, project) = registry_project().await;
    let before = server
        .worker_call("project_settings_get", &json!({"project_id":project}))
        .await;
    let proposed = json!({"required_gates":["review"]});
    let args = json!({"project_id":project,"policy":proposed});
    let reply = server.worker_call("policy_preview", &args).await;
    let preview = &reply["data"];
    assert!(preview["digest"].is_string(), "{reply}");
    assert!(reply.get("operation_id").is_none());
    assert_unknown_coordinator_refused(&server, &project, proposed).await;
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
    let settings = settings_after_write(&server, &project, &before["data"]).await;
    assert_eq!(
        settings["policy_revision"],
        applied["data"]["policy_revision"]
    );
    assert_historical_coordinator(&server, &project).await;
}

async fn assert_unknown_coordinator_refused(server: &Server, project: &str, mut policy: Value) {
    policy["coordinator_session_id"] = json!("invented-coordinator");
    let refusal = server
        .worker_call(
            "policy_preview",
            &json!({"project_id":project,"policy":policy}),
        )
        .await;
    assert_eq!(refusal["error"]["code"], "INVALID_INPUT", "{refusal}");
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
