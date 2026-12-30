use super::*;

const POLICY_CAPABILITIES: &[&str] = &[
    "policy_get",
    "policy_preview",
    "policy_propose",
    "policy_apply",
    "policy_acknowledge",
    "session_list",
    "session_update",
];

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let (token, reviewer) = agents(&fixture).await;
    let preview = check_preview(&fixture, &token, &reviewer).await;
    let applied = apply_policy(&fixture, &token, &preview).await;
    let acknowledgment = seed_attempt(&fixture, &applied).await;
    check_acknowledgment(&fixture, &token, acknowledgment).await;
}

async fn agents(fixture: &Fixture) -> (String, String) {
    let token = fixture.agent(WORKER, "worker", POLICY_CAPABILITIES).await;
    let reviewer = fixture
        .agent(REVIEWER, "reviewer", POLICY_CAPABILITIES)
        .await;
    (token, reviewer)
}

async fn check_preview(fixture: &Fixture, token: &str, reviewer: &str) -> Value {
    let args =
        json!({"project_id":PROJECT,"policy":{"required_gates":["review","human_approval"]}});
    let preview = fixture
        .call(token, "policy_preview", args.clone(), JSON, "")
        .await;
    assert!(preview["digest"].is_string(), "{preview}");
    let (status, reply) = fixture.request(
        &format!("POST /v1/commands/policy_preview HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json"),
        &args.to_string(),
    ).await;
    assert_eq!(status, 200, "{reply}");
    let denied = fixture
        .call(reviewer, "policy_preview", args.clone(), JSON, "")
        .await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN");
    let denied = fixture.call(reviewer, "policy_apply", args, JSON, "").await;
    assert_eq!(denied["error"]["code"], "FORBIDDEN");

    preview
}

pub(super) async fn write(
    fixture: &Fixture,
    token: &str,
    method: &str,
    mut args: Value,
) -> (u16, Value) {
    let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
    args["project_id"] = json!(PROJECT);
    args["command_id"] = json!(admission.command_id.to_string());
    let (status, reply) = fixture
        .request(
            &format!(
                "POST /v1/commands/{method} HTTP/1.1\r\nAuthorization: Bearer {token}\r\n\
                 Content-Type: application/json\r\nChecklist-Command-Admission: {}",
                admission.proof()
            ),
            &args.to_string(),
        )
        .await;
    (status, serde_json::from_str::<Value>(&reply).unwrap())
}

async fn apply_policy(fixture: &Fixture, token: &str, preview: &Value) -> Value {
    let (status, proposal) = write(
        fixture,
        token,
        "policy_propose",
        json!({"policy":preview["policy"]}),
    )
    .await;
    assert_eq!(status, 200, "{proposal}");
    let (status, applied) = write(fixture, token, "policy_apply", json!({"proposal_id":proposal["data"]["id"],
        "digest":proposal["data"]["digest"],"expected_revision":1,"reason":"Require human approval"})).await;
    assert_eq!(status, 200, "{applied}");
    assert_eq!(applied["data"]["policy_revision"], 2);
    let (status, ack) = write(
        fixture,
        token,
        "policy_acknowledge",
        json!({"attempt_id":"unowned-attempt",
        "claim_token":"1".repeat(64),"reason":"Cannot acknowledge another claim"}),
    )
    .await;
    assert_eq!(status, 409);
    assert_eq!(ack["error"]["code"], "STALE_CLAIM");

    applied
}

async fn seed_attempt(fixture: &Fixture, applied: &Value) -> Value {
    let claim_token = "1".repeat(64);
    let verifier = hmac(claim_token.as_bytes(), b"checklist.work.claim.v1");
    let mut db = fixture.pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES($1,'fixture-active',1,'Active','active',0)",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.epics(project_id,id,key,revision,name)
        VALUES($1,'fixture-epic','CORE-E1',1,'Fixture epic')",
    )
    .bind(PROJECT)
    .execute(&mut *db)
    .await
    .unwrap();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,kind,readiness)
        VALUES($1,'fixture-ticket','CORE-1',1,'fixture-epic','fixture-active','Fixture ticket','work','ready')")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,phase,state,
            authorization_generation,token_verifier,token_epoch,policy_revision,authority_incarnation,authority_epoch,details)
         VALUES($1,'fixture-attempt',4,'fixture-ticket',$2,$2,'implementation','active',1,$3,1,1,$4,1,$5)",
    ).bind(PROJECT).bind(WORKER).bind(verifier.as_bytes()).bind(fixture.identity.incarnation)
      .bind(json!({
        "workspace_id":"core-a-worker-workspace","workspace_revision":1,
        "installation":"synthetic-installation","execution_domain":"core-a-worker-workspace",
        "pending_policy_revision":2,"pending_policy_snapshot":applied["data"]["policy"],
        "pending_policy_checkpoint_revision":3,"pending_policy_checkpoint":"earlier-checkpoint",
        "last_checkpoint":"fresh-checkpoint"
      })).execute(&mut *db).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='fixture-attempt' WHERE project_id=$1 AND id='fixture-ticket'")
        .bind(PROJECT).execute(&mut *db).await.unwrap();
    db.commit().await.unwrap();
    let acknowledgment = json!({
        "attempt_id":"fixture-attempt","claim_token":claim_token,"reason":"New checkpoint saved",
    });
    acknowledgment
}

async fn check_acknowledgment(fixture: &Fixture, token: &str, acknowledgment: Value) {
    let (status, premature) =
        write(fixture, token, "policy_acknowledge", acknowledgment.clone()).await;
    assert_eq!(status, 409, "{premature}");
    assert_eq!(premature["error"]["code"], "CHECKPOINT_REQUIRED");
    sqlx::query(
        "INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,actor,created_at,details)
         VALUES('fixture-checkpoint',$1,'fixture-ticket','checkpoint',1,'fixture-attempt',$2,now(),'{}')",
    ).bind(PROJECT).bind(WORKER).execute(&fixture.pool).await.unwrap();
    let (status, acknowledged) = write(fixture, token, "policy_acknowledge", acknowledgment).await;
    assert_eq!(status, 200, "{acknowledged}");
    assert_eq!(acknowledged["data"]["attempt"]["policy_revision"], 2);
    check_sessions(fixture, token).await;
}

async fn check_sessions(fixture: &Fixture, token: &str) {
    let sessions = fixture
        .call(
            token,
            "session_list",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert_eq!(sessions["sessions"].as_array().unwrap().len(), 2);
    check_session_list_query(fixture, token).await;
    check_policy_get_query(fixture, token).await;
    let (status, updated) = write(
        fixture,
        token,
        "session_update",
        json!({"expected_revision":1,"observation":{"progress":"ready"}}),
    )
    .await;
    assert_eq!(status, 200, "{updated}");
    assert_eq!(updated["data"]["id"], WORKER);
    assert_eq!(updated["data"]["revision"], 2);
    let (status, refused) = write(
        fixture,
        token,
        "session_update",
        json!({"expected_revision":2,"state":"ended"}),
    )
    .await;
    assert_eq!(status, 403, "{refused}");
}

async fn check_session_list_query(fixture: &Fixture, token: &str) {
    let (status, query_reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/session_list?project_id={PROJECT} HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 200, "{query_reply}");
    let query_json: Value = serde_json::from_str(&query_reply).unwrap();
    assert_eq!(query_json["data"]["sessions"].as_array().unwrap().len(), 2);
    let (status, invalid_reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/session_list?project_id={PROJECT}&extra=1 HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 400, "{invalid_reply}");
    let (status, preview_reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/policy_preview?project_id={PROJECT} HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 404, "{preview_reply}");
}

async fn check_policy_get_query(fixture: &Fixture, token: &str) {
    let (status, reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/policy_get?project_id={PROJECT} HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 200, "{reply}");
    let body: Value = serde_json::from_str(&reply).unwrap();
    assert_eq!(body["data"]["revision"], 2);
    let (status, task_reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/policy_get?project_id={PROJECT}&task_id=fixture-ticket HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 200, "{task_reply}");
    let task_body: Value = serde_json::from_str(&task_reply).unwrap();
    assert_eq!(task_body["data"]["revision"], 2);
    assert!(task_body["data"]["policy"].is_object());
    let (status, invalid_reply) = fixture
        .request(
            &format!(
                "GET /v1/queries/policy_get?project_id={PROJECT}&extra=1 HTTP/1.1\r\nAuthorization: Bearer {token}"
            ),
            "",
        )
        .await;
    assert_eq!(status, 400, "{invalid_reply}");
}
