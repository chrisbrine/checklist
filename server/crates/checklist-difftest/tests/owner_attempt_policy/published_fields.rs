use super::*;
use checklist_domain::identity::Permission;
use checklist_store_identity::Credentials;
use identity_fixture::{Key, machine_approval, native_binding};
use uuid::Uuid;

struct FieldScenario {
    server: Scenario,
    worker: Credentials,
    other: Credentials,
}

impl FieldScenario {
    async fn start(extra: &[&str]) -> Self {
        let server = Scenario::new().await;
        let fixture = &server.fixture;
        let caps = [
            [
                "task_context",
                "work_claim",
                "work_checkpoint",
                "work_release",
            ]
            .as_slice(),
            extra,
        ]
        .concat();
        let key = Key::new();
        let mut approval = machine_approval(Permission::Write);
        approval.workspaces[0]
            .capabilities
            .extend(caps.iter().map(|name| (*name).to_owned()));
        let machine = fixture
            .enroll_approved_machine("published-fields", &key, approval)
            .await;
        let mut binding = native_binding();
        binding
            .capabilities
            .extend(caps.iter().map(|name| (*name).to_owned()));
        binding.conversation = "published-fields-worker".into();
        let worker = fixture.agent(&key, &machine, &binding).await;
        binding.conversation = "published-fields-other".into();
        let other = fixture.agent(&key, &machine, &binding).await;
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES($1,'blocked',1,'Blocked','blocked',3)",
        )
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
        Self {
            server,
            worker,
            other,
        }
    }

    async fn ticket(&self, title: &str) -> String {
        let id = Uuid::new_v4().to_string();
        sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind)
            VALUES($1,$2,$2,1,'epic','queued',$3,'ready','work')")
            .bind(PROJECT).bind(&id).bind(title).execute(&self.server.fixture.pool).await.unwrap();
        id
    }

    async fn claim(&self, ticket: &str) -> Value {
        self.ok(
            &self.worker,
            "work_claim",
            &json!({"task_id":ticket,"expected_revision":1}),
        )
        .await
    }

    async fn call(&self, caller: &Credentials, method: &str, args: &Value) -> (StatusCode, Value) {
        let client = &self.server.client;
        let origin = &self.server.origin;
        let minted = client
            .post(format!("{origin}/v1/command-admissions"))
            .bearer_auth(&caller.access_token)
            .send()
            .await
            .unwrap();
        let minted: Value = serde_json::from_slice(&minted.bytes().await.unwrap()).unwrap();
        let mut args = args.clone();
        args["project_id"] = json!(PROJECT);
        let request = client
            .post(format!("{origin}/v1/commands/{method}"))
            .bearer_auth(&caller.access_token)
            .header(
                "checklist-command-id",
                minted["command_id"].as_str().unwrap(),
            )
            .header(
                "checklist-command-admission",
                minted["command_admission"].as_str().unwrap(),
            );
        submit(request, &args).await
    }

    async fn ok(&self, caller: &Credentials, method: &str, args: &Value) -> Value {
        ok(self.call(caller, method, args).await)
    }

    async fn code(&self, caller: &Credentials, method: &str, args: &Value) -> Value {
        let (status, body) = self.call(caller, method, args).await;
        assert!(status.is_client_error(), "{method}: {status}");
        body["error"]["code"].clone()
    }

    async fn owner_direction(&self, ticket: &str) -> Value {
        ok(self
            .server
            .post(
                PROJECT,
                "message_send",
                json!({
                    "task_id":ticket,"body":"Use the current plan","requires_action":true,
                }),
            )
            .await)
    }

    async fn context(&self, caller: &Credentials, ticket: &str) -> Value {
        self.server
            .fixture
            .service
            .workflow_read(
                &caller.access_token,
                Some(PROJECT),
                "task_context",
                &json!({"task_id":ticket}),
            )
            .await
            .unwrap()
    }
}

impl FieldScenario {
    /// A foreign ticket's direction is refused; the claimed ticket's is recorded.
    async fn cite(&self, fields: &mut Value, foreign: &Value, direction: &Value) -> Value {
        fields["direction_ids"] = json!([foreign["id"]]);
        let code = self.code(&self.worker, "work_checkpoint", fields).await;
        assert_eq!(code, "INVALID_INPUT");
        fields["direction_ids"] = json!([direction["id"]]);
        self.ok(&self.worker, "work_checkpoint", fields).await
    }
}

fn credentials(claim: &Value) -> Value {
    json!({"attempt_id":claim["id"],"claim_token":claim["claim_token"]})
}

#[checklist_test_pg::pg_test]
async fn checkpoint_checks_direction_scope_and_returns_context() {
    let s = FieldScenario::start(&[]).await;
    let ticket = s.ticket("Current ticket").await;
    let foreign = s.ticket("Another ticket").await;
    let claim = s.claim(&ticket).await;
    let stale = s.context(&s.worker, &ticket).await;
    let direction = s.owner_direction(&ticket).await;
    let foreign = s.owner_direction(&foreign).await;
    let mut fields = credentials(&claim);
    fields["progress"] = json!("Followed the updated direction");
    // Current clients cite a direction without a cursor; its ticket is still checked.
    let uncursored = s.cite(&mut fields, &foreign, &direction).await;
    assert!(uncursored["checkpoint_id"].is_string());
    assert_eq!(uncursored["context"]["task"]["id"], ticket);
    fields["direction_cursor"] = stale["direction_cursor"].clone();
    assert_eq!(
        s.code(&s.worker, "work_checkpoint", &fields).await,
        "CURSOR_RESET"
    );
    fields["direction_cursor"] = s.context(&s.other, &ticket).await["direction_cursor"].clone();
    assert_eq!(
        s.code(&s.worker, "work_checkpoint", &fields).await,
        "CURSOR_RESET"
    );
    fields["direction_cursor"] = s.context(&s.worker, &ticket).await["direction_cursor"].clone();
    let checkpoint = s.cite(&mut fields, &foreign, &direction).await;
    assert!(checkpoint["checkpoint_id"].is_string());
    assert_eq!(checkpoint["context"]["task"]["id"], ticket);
    assert_eq!(checkpoint["context"]["open_review_requests"], json!([]));
    assert_eq!(
        checkpoint["context"]["direction_cursor"],
        checkpoint["direction_cursor"]
    );
    let (ids,): (Value,) = sqlx::query_as(
        "SELECT details->'direction_ids' FROM checklist.workflow_records WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT).bind(checkpoint["checkpoint_id"].as_str().unwrap())
    .fetch_one(&s.server.fixture.pool).await.unwrap();
    assert_eq!(ids, fields["direction_ids"]);
}

#[checklist_test_pg::pg_test]
async fn checkpoint_context_carries_the_codex_handoff_fallback() {
    let s = FieldScenario::start(&[]).await;
    let ticket = s.ticket("Failed native start").await;
    let claim = s.claim(&ticket).await;
    let attempt = format!("codex-handoff-attempt:{}", Uuid::new_v4());
    let current =
        checklist_domain::identity::Digest::canonical(&(PROJECT, ticket.as_str())).unwrap();
    for (id, family, parent, state, details) in [
        (
            attempt.clone(),
            "codex_handoff_attempt",
            None,
            "failed",
            json!({"attempt_id":claim["id"]}),
        ),
        (
            format!("codex-handoff-current:{current}"),
            "codex_handoff_current",
            Some(attempt.clone()),
            "current",
            json!({}),
        ),
    ] {
        sqlx::query("INSERT INTO checklist.workflow_records(id,project_id,task_id,family,revision,parent_id,state,created_at,details)
            VALUES($1,$2,$3,$4,1,$5,$6,clock_timestamp(),$7)")
            .bind(id).bind(PROJECT).bind(&ticket).bind(family).bind(parent).bind(state).bind(details)
            .execute(&s.server.fixture.pool).await.unwrap();
    }
    let expected = s.context(&s.worker, &ticket).await["task"]["codex_handoff"].clone();
    assert_eq!(expected["state"], "failed");
    let mut fields = credentials(&claim);
    fields["progress"] = json!("Continuing after the failed native start");
    let checkpoint = s.ok(&s.worker, "work_checkpoint", &fields).await;
    assert_eq!(checkpoint["context"]["task"]["codex_handoff"], expected);
}

#[checklist_test_pg::pg_test]
async fn release_honors_continuation_and_64000_byte_report() {
    let s = FieldScenario::start(&[]).await;
    let ticket = s.ticket("Blocked implementation").await;
    let claim = s.claim(&ticket).await;
    let mut fields = credentials(&claim);
    fields["reason"] = json!("Awaiting an upstream fix");
    fields["continuation"] = json!("review");
    assert_eq!(
        s.code(&s.worker, "work_release", &fields).await,
        "INVALID_TRANSITION"
    );
    fields["continuation"] = json!("blocked");
    let report = "é".repeat(32000);
    fields["final_report"] = json!(format!("{report}x"));
    assert_eq!(
        s.code(&s.worker, "work_release", &fields).await,
        "INVALID_INPUT"
    );
    fields["final_report"] = json!(report);
    let released = s.ok(&s.worker, "work_release", &fields).await;
    assert_eq!(released["status_category"], "blocked");
    assert_eq!(released["active_attempt_id"], Value::Null);
    let details: Value =
        sqlx::query_scalar("SELECT details FROM checklist.attempts WHERE project_id=$1 AND id=$2")
            .bind(PROJECT)
            .bind(claim["id"].as_str().unwrap())
            .fetch_one(&s.server.fixture.pool)
            .await
            .unwrap();
    assert_eq!(details["continuation"], "blocked");
    assert_eq!(details["final_report"], fields["final_report"]);
}

#[checklist_test_pg::pg_test]
async fn handoff_revisions_and_withdrawal_protect_the_claim() {
    let s =
        FieldScenario::start(&["work_handoff", "work_handoff_offer", "work_handoff_accept"]).await;
    let ticket = s.ticket("Implementation handoff").await;
    let claim = s.claim(&ticket).await;
    let mut fields = credentials(&claim);
    fields["target_session_id"] = json!(s.other.issuer_id);
    fields["summary"] = json!("Continue the implementation");
    let offered = s.ok(&s.worker, "work_handoff_offer", &fields).await;
    assert_eq!(offered["revision"], 1);
    let mut accept = json!({"offer_id":offered["id"],"expected_revision":2});
    assert_eq!(
        s.code(&s.other, "work_handoff_accept", &accept).await,
        "REVISION_CONFLICT"
    );
    let mut withdraw = json!({"action":"withdraw","offer_id":offered["id"],"expected_revision":2,"reason":"Plan changed"});
    assert_eq!(
        s.code(&s.worker, "work_handoff", &withdraw).await,
        "REVISION_CONFLICT"
    );
    withdraw["expected_revision"] = json!(1);
    assert_eq!(
        s.code(&s.other, "work_handoff", &withdraw).await,
        "FORBIDDEN"
    );
    let withdrawn = s.ok(&s.worker, "work_handoff", &withdraw).await;
    assert_eq!(withdrawn["revision"], 2);
    assert_eq!(withdrawn["state"], "withdrawn");
    assert_eq!(
        s.code(&s.other, "work_handoff_accept", &accept).await,
        "STALE_CLAIM"
    );
    let offered = s.ok(&s.worker, "work_handoff_offer", &fields).await;
    accept["offer_id"] = offered["id"].clone();
    accept["expected_revision"] = offered["revision"].clone();
    let accepted = s.ok(&s.other, "work_handoff_accept", &accept).await;
    assert_eq!(accepted["handoff_from_attempt_id"], claim["id"]);
}
