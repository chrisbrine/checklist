use super::{Fixture, JSON, PROJECT, REVIEWER, WORKER, policy::write};
use checklist_domain::identity::Audience;
use serde_json::{Value, json};

const TOOL: &str = "session_update";

pub(super) async fn run() {
    let Some(fixture) = Fixture::start().await else {
        return;
    };
    let token = fixture
        .agent(WORKER, "worker", &[TOOL, "session_list"])
        .await;
    fixture.agent(REVIEWER, "reviewer", &[TOOL]).await;
    sqlx::raw_sql(include_str!("session_roles.sql"))
        .execute(&fixture.pool)
        .await
        .unwrap();
    check_catalog(&fixture, &token).await;
    let original_authority = authority(&fixture).await;
    let initial = set_roles(&fixture, &token).await;
    check_refusals(&fixture, &token, &initial).await;
    check_stale_orchestration(&fixture, &token, &initial).await;
    replace_and_clear(&fixture, &token).await;
    assert_eq!(authority(&fixture).await, original_authority);
    check_worker_privacy(&fixture, &token).await;
}

async fn check_worker_privacy(fixture: &Fixture, token: &str) {
    let worker_view = fixture
        .call(
            token,
            "session_list",
            json!({"project_id":PROJECT}),
            JSON,
            "",
        )
        .await;
    assert!(worker_view["sessions"].is_array(), "{worker_view}");
    assert!(!worker_view.to_string().contains("Private replacement"));
}

async fn check_catalog(fixture: &Fixture, token: &str) {
    let catalog = fixture
        .rpc(token, "tools/list", None, json!({}), (JSON, ""))
        .await;
    let tool = catalog["result"]["tools"]
        .as_array()
        .unwrap()
        .iter()
        .find(|tool| tool["name"] == TOOL)
        .unwrap();
    let roles = &tool["inputSchema"]["properties"]["roles"];
    assert_eq!(roles["type"], "array");
    assert_eq!(roles["items"]["properties"]["note"]["maxLength"], 120);
    assert!(
        roles["items"]["properties"]["role"]["enum"]
            .as_array()
            .unwrap()
            .contains(&Value::Null)
    );
}

async fn set_roles(fixture: &Fixture, token: &str) -> Value {
    let note = "🪶".repeat(120);
    let roles = json!([
        {"role":"planner","note":note},
        {"ticket_id":"role-ticket","role":"tester"},
        {"ticket_id":"delegated-ticket","role":"implementer"},
        {"triage_id":"role-triage","role":"orchestrator","note":null}
    ]);
    let (status, response) = write(
        fixture,
        token,
        TOOL,
        json!({"expected_revision":1,"observation":{"progress":"Ready"},"roles":roles}),
    )
    .await;
    assert_eq!(status, 200, "{response}");
    check_receipt(&response, 2);
    let state = stated_roles(fixture).await;
    let timestamp = state["session"]["stated_at"].as_str().unwrap();
    let timestamp_valid: bool = sqlx::query_scalar("SELECT pg_input_is_valid($1,'timestamptz')")
        .bind(timestamp)
        .fetch_one(&fixture.pool)
        .await
        .unwrap();
    assert!(timestamp_valid && timestamp.ends_with('Z'), "{timestamp}");
    assert_eq!(state["observation"], json!({"progress":"Ready"}));
    assert_eq!(state["session"]["note"], note);
    for (target, role) in [
        ("session", "planner"),
        ("ticket", "tester"),
        ("delegated", "implementer"),
        ("triage", "orchestrator"),
    ] {
        assert_eq!(state[target]["role"], role);
        assert_eq!(state[target]["stated_at"], timestamp);
        assert_eq!(state[target]["session_revision"], 2);
    }
    state
}

async fn check_refusals(fixture: &Fixture, token: &str, initial: &Value) {
    let refused = [
        (1, json!([{"role":"other"}]), 412, "REVISION_CONFLICT"),
        (
            2,
            json!([{"role":"other"},{"ticket_id":"foreign-ticket","role":"reviewer"}]),
            403,
            "FORBIDDEN",
        ),
        (
            2,
            json!([{"triage_id":"foreign-triage","role":null}]),
            403,
            "FORBIDDEN",
        ),
        (
            2,
            json!([{"ticket_id":"stale-epoch-ticket","role":"tester"}]),
            403,
            "FORBIDDEN",
        ),
        (
            2,
            json!([{"ticket_id":"stale-generation-ticket","role":null}]),
            403,
            "FORBIDDEN",
        ),
        (
            2,
            json!([{"ticket_id":"role-ticket","triage_id":"role-triage","role":"tester"}]),
            400,
            "INVALID_INPUT",
        ),
        (
            2,
            json!([{"role":"other","note":"🪶".repeat(121)}]),
            400,
            "INVALID_INPUT",
        ),
        (2, json!([{"note":"Missing role"}]), 400, "INVALID_INPUT"),
        (2, json!([{"role":"owner"}]), 400, "INVALID_INPUT"),
    ];
    for (revision, roles, status, code) in refused {
        let (actual, receipt) = write(
            fixture,
            token,
            TOOL,
            json!({"expected_revision":revision,"roles":roles}),
        )
        .await;
        assert_eq!(actual, status, "{receipt}");
        assert_eq!(receipt["error"]["code"], code, "{receipt}");
    }
    assert_eq!(&stated_roles(fixture).await, initial);
}

async fn check_stale_orchestration(fixture: &Fixture, token: &str, initial: &Value) {
    let update = "UPDATE checklist.triage_orchestrations SET details=$1
                  WHERE project_id=$2 AND id='role-orchestration'";
    sqlx::query(update)
        .bind(json!({"binding_generation":0}))
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
    let (status, receipt) = write(
        fixture,
        token,
        TOOL,
        json!({
            "expected_revision":2,"roles":[{"triage_id":"role-triage","role":"other"}]
        }),
    )
    .await;
    assert_eq!(status, 403, "{receipt}");
    assert_eq!(receipt["error"]["code"], "FORBIDDEN", "{receipt}");
    assert_eq!(&stated_roles(fixture).await, initial);
    sqlx::query(update)
        .bind(json!({}))
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
}

async fn replace_and_clear(fixture: &Fixture, token: &str) {
    let roles = json!([
        {"role":null},
        {"ticket_id":"role-ticket","role":null},
        {"ticket_id":"delegated-ticket","role":null},
        {"triage_id":"role-triage","role":"planner","note":"Private replacement"}
    ]);
    let receipt = mcp_update(fixture, token, json!({"expected_revision":2,"roles":roles})).await;
    check_receipt(&receipt, 3);
    let state = stated_roles(fixture).await;
    assert_eq!(state["session"], Value::Null);
    assert_eq!(state["ticket"], Value::Null);
    assert_eq!(state["delegated"], Value::Null);
    assert_eq!(state["triage"]["role"], "planner");
    assert_eq!(state["triage"]["note"], "Private replacement");
    assert_eq!(state["triage"]["session_revision"], 3);

    let (status, next) = write(fixture, token, TOOL, json!({"expected_revision":3})).await;
    assert_eq!(status, 200, "{next}");
    check_receipt(&next, 4);
    assert_eq!(stated_roles(fixture).await["triage"], state["triage"]);
}

async fn mcp_update(fixture: &Fixture, token: &str, mut args: Value) -> Value {
    let admission = fixture.service.mint(token, Audience::Agent).await.unwrap();
    args["project_id"] = json!(PROJECT);
    args["command_id"] = json!(admission.command_id.to_string());
    let body = json!({"jsonrpc":"2.0","id":42,"method":"tools/call","params":{
        "name":TOOL,"arguments":args,"_meta":{
            "io.modelcontextprotocol/protocolVersion":"2026-07-28",
            "checklist/command-admission":admission.proof()
        }
    }});
    let (status, wire) = fixture.request(
        &format!("POST /mcp HTTP/1.1\r\nAuthorization: Bearer {token}\r\nContent-Type: application/json\r\n\
            Accept: {JSON}\r\nMcp-Protocol-Version: 2026-07-28\r\nMcp-Method: tools/call\r\nMcp-Name: {TOOL}"),
        &body.to_string(),
    ).await;
    assert_eq!(status, 200, "{wire}");
    let response: Value = serde_json::from_str(&wire).unwrap();
    response["result"]["structuredContent"].clone()
}

fn check_receipt(receipt: &Value, revision: u64) {
    assert_eq!(receipt["data"]["id"], WORKER, "{receipt}");
    assert_eq!(receipt["data"]["revision"], revision, "{receipt}");
    assert_eq!(receipt["data"]["state"], "active", "{receipt}");
    assert!(receipt["data"].get("stated_role").is_none(), "{receipt}");
    assert!(receipt["data"].get("roles").is_none(), "{receipt}");
    assert!(!receipt.to_string().contains("Private replacement"));
}

async fn stated_roles(fixture: &Fixture) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('session',sr.statement,'observation',s.details->'observation',
            'ticket',ar.statement,'delegated',child.statement,'triage',tr.statement)
         FROM checklist.sessions s
         LEFT JOIN checklist.roster_session_roles sr ON sr.session_id=s.id
         LEFT JOIN checklist.roster_attempt_roles ar ON (ar.project_id,ar.attempt_id)=($2,'role-claim')
         LEFT JOIN checklist.roster_attempt_roles child ON (child.project_id,child.attempt_id)=($2,'delegated-child')
         LEFT JOIN checklist.roster_orchestration_roles tr ON
            (tr.project_id,tr.orchestration_id)=($2,'role-orchestration')
         WHERE s.id=$1",
    ).bind(WORKER).bind(PROJECT).fetch_one(&fixture.pool).await.unwrap()
}

async fn authority(fixture: &Fixture) -> Value {
    sqlx::query_scalar(
        "SELECT jsonb_build_object('claims',(SELECT jsonb_agg(to_jsonb(a) ORDER BY a.id)
            FROM checklist.attempts a WHERE a.project_id=$1),
            'orchestrations',(SELECT jsonb_agg(to_jsonb(o) ORDER BY o.id)
            FROM checklist.triage_orchestrations o WHERE o.project_id=$1),
            'grants',(SELECT jsonb_agg(to_jsonb(g) ORDER BY g.issuer_id)
            FROM checklist.project_grants g WHERE g.project_id=$1))",
    )
    .bind(PROJECT)
    .fetch_one(&fixture.pool)
    .await
    .unwrap()
}
