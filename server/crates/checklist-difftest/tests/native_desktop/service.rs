use crate::identity_fixture::{Fixture, Key, PROJECT, native_binding, pair, sign_command};
use axum::{
    Json,
    http::Extensions,
    response::{IntoResponse, Response},
};
use checklist_api::{
    communication,
    desktop_observations::{self as api, DesktopProvider, Target},
};
use checklist_domain::identity::{
    Audience, Digest, EnrollmentPurpose, KeyPurpose, MachineApproval, Permission, WorkspaceApproval,
};
use checklist_store::{
    admission::{Receipt, ReceiptBody, ReceiptOutcome, Terminal},
    identity::{CommunicationProjection, CommunicationRead, Credentials, Mutation},
};
use serde_json::{Value, json};
use uuid::Uuid;

#[cfg(all(target_os = "linux", debug_assertions))]
#[path = "broker.rs"]
mod broker;

const TASK: &str = "desktop-fixture-task";

struct Case {
    fixture: Fixture,
    server: tokio::task::JoinHandle<()>,
    endpoint: String,
    machine: Credentials,
    agent: Credentials,
    target: Target,
    #[cfg(all(target_os = "linux", debug_assertions))]
    binding: checklist_domain::identity::BrokerBinding,
}

impl Drop for Case {
    fn drop(&mut self) {
        self.server.abort();
    }
}

impl Case {
    async fn new(provider: DesktopProvider, desktop: bool) -> Self {
        Self::with_send(provider, desktop, true).await
    }

    async fn with_send(provider: DesktopProvider, desktop: bool, can_send: bool) -> Self {
        Self::with_binding(provider, desktop, can_send, Key::new(), |_| {}).await
    }

    async fn with_binding(
        provider: DesktopProvider,
        desktop: bool,
        can_send: bool,
        key: Key,
        customize: impl FnOnce(&mut checklist_domain::identity::BrokerBinding),
    ) -> Self {
        let fixture = Fixture::new().await;
        fixture.store.prepare_event_window().await.unwrap();
        sqlx::query("INSERT INTO checklist.project_work_fences (project_id) VALUES ($1)")
            .bind(PROJECT)
            .execute(&fixture.pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES ($1,'epic','D-E1',1,'Fixture')")
            .bind(PROJECT).execute(&fixture.pool).await.unwrap();
        sqlx::query(
            "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
            VALUES ($1,'queued',1,'Queued','queued',1),($1,'active',1,'Active','active',2)",
        )
        .bind(PROJECT)
        .execute(&fixture.pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness)
            VALUES ($1,$2,'D-1',1,'epic','active','Fixture ticket','ready')")
            .bind(PROJECT).bind(TASK).execute(&fixture.pool).await.unwrap();

        let name = match provider {
            DesktopProvider::Codex => "codex",
            DesktopProvider::Claude => "claude",
        };
        let mut binding = native_binding();
        binding.provider = name.to_owned();
        binding.binding_scope = if desktop {
            format!("{name}_desktop")
        } else {
            format!("{name}_cli")
        };
        binding.conversation = Uuid::new_v4().to_string();
        binding.capabilities = [
            "session_inbox",
            "message_send",
            "message_ack",
            "message_delivery_list",
        ]
        .into_iter()
        .map(str::to_owned)
        .collect();
        if !can_send {
            binding.capabilities.remove("message_send");
        }
        customize(&mut binding);
        let approval = MachineApproval {
            providers: [name.to_owned()].into(),
            workspaces: vec![WorkspaceApproval {
                id: binding.workspace_id.clone(),
                project_id: PROJECT.to_owned(),
                root_ref: binding.root_ref.clone(),
                root_fingerprint: binding.root_fingerprint,
                binding_scope: binding.binding_scope.clone(),
                permission: Permission::Write,
                capabilities: binding.capabilities.clone(),
            }],
        };
        let machine_target = key.target("synthetic-mac", KeyPurpose::MachineAttestation);
        let purpose = EnrollmentPurpose::MachineEnroll;
        let args = json!({"purpose":purpose,"target":machine_target,"machine":approval});
        let signed =
            sign_command(&fixture, "POST /v1/auth/machines/enrollments", None, &args).await;
        let (_, approved) = fixture
            .service
            .approve_enrollment(
                &fixture.owner.access_token,
                signed.mutation(),
                machine_target,
                Some(approval),
                purpose,
            )
            .await
            .unwrap();
        let machine = pair(
            &fixture.service,
            Audience::Machine,
            &approved.unwrap(),
            &key,
        )
        .await;
        let agent = fixture.agent(&key, &machine, &binding).await;
        let target = Target {
            project_id: PROJECT.into(),
            session_id: agent.issuer_id.clone(),
            recipient_generation: 1,
            installation: binding.native_installation.clone(),
            conversation: binding.conversation.parse().unwrap(),
            provider,
        };
        let listener = tokio::net::TcpListener::bind(("127.0.0.1", 0))
            .await
            .unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let router = api::router(fixture.service.clone(), projection);
        let server = tokio::spawn(async move {
            axum::serve(listener, router).await.unwrap();
        });
        Self {
            fixture,
            server,
            endpoint,
            machine,
            agent,
            target,
            #[cfg(all(target_os = "linux", debug_assertions))]
            binding,
        }
    }

    async fn post(&self, route: &str, token: &str, body: &Value) -> (u16, Value) {
        let reply = reqwest::Client::builder()
            .no_proxy()
            .build()
            .unwrap()
            .post(format!("{}/v1/host/{route}", self.endpoint))
            .bearer_auth(token)
            .body(body.to_string())
            .send()
            .await
            .unwrap();
        assert_eq!(reply.headers()["cache-control"], "no-store");
        let status = reply.status().as_u16();
        (
            status,
            serde_json::from_slice(&reply.bytes().await.unwrap()).unwrap(),
        )
    }

    async fn request(&self, route: &str, body: Value) -> (u16, Value) {
        self.post(route, &self.machine.access_token, &body).await
    }

    async fn lease(&self, data: Value) -> Value {
        let (status, response) = self
            .request(
                "deliveries/lease",
                json!({"target":self.target,"lease":data}),
            )
            .await;
        assert_eq!(status, 200, "{response}");
        response["data"].clone()
    }

    async fn observe(&self, data: Value) -> (u16, Value) {
        self.request(
            "observations",
            json!({"target":self.target,"observation":data}),
        )
        .await
    }

    async fn note(&self, expects_reply: bool) -> Value {
        let args = json!({"task_id":TASK,"body":"Synthetic ordinary note","kind":"note",
            "recipient":{"kind":"session","session_id":self.target.session_id},
            "expected_recipient_generation":"1","expects_reply":expects_reply});
        let args =
            communication::decode_command_args("message_send", &serde_json::to_vec(&args).unwrap())
                .unwrap();
        let signed = sign_command(
            &self.fixture,
            "message_send",
            Some(PROJECT),
            args.normalized(),
        )
        .await;
        receipt(
            communication::owner_write(
                &self.fixture.service,
                &self.fixture.owner.access_token,
                Some(PROJECT),
                &args,
                signed.mutation(),
            )
            .await
            .unwrap(),
        )
    }

    async fn command(&self, method: &str, arguments: Value) -> Value {
        match self.try_command(method, arguments).await.unwrap().outcome {
            ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
            other => panic!("expected inline success from {method}, got {other:?}"),
        }
    }

    async fn try_command(
        &self,
        method: &str,
        arguments: Value,
    ) -> Result<Receipt, checklist_store::identity::AuthError> {
        let args =
            communication::decode_command_args(method, &serde_json::to_vec(&arguments).unwrap())
                .unwrap();
        let token = &self.agent.access_token;
        let admission = self
            .fixture
            .service
            .mint(token, Audience::Agent)
            .await
            .unwrap();
        let mutation = Mutation {
            command_id: &admission.command_id.to_string(),
            admission: Some(admission.proof()),
            signature: None,
        };
        communication::worker_write(&self.fixture.service, token, PROJECT, &args, mutation).await
    }

    async fn inbox(&self) -> Value {
        let inbox = self
            .fixture
            .service
            .communication_read(
                &self.agent.access_token,
                CommunicationRead::Inbox(Some(PROJECT)),
            )
            .await
            .unwrap();
        let CommunicationProjection::Raw(value) = inbox else {
            panic!("expected inbox JSON")
        };
        serde_json::from_str(value.get()).unwrap()
    }

    async fn delivery_state(&self, delivery: &Value) -> (String, Option<String>, bool) {
        sqlx::query_as(
            "SELECT state,push_state,acknowledged_at IS NOT NULL FROM checklist.deliveries
             WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(delivery.as_str().unwrap())
        .fetch_one(&self.fixture.pool)
        .await
        .unwrap()
    }

    async fn record(&self, job: &Value, intent: &Value, result: Value) -> (u16, Value) {
        self.request(&format!("deliveries/{}/result", job["delivery_id"].as_str().unwrap()),
            json!({"target":self.target,"effect":{"lease":job["lease"],"intent":intent,"result":result}})).await
    }

    async fn admit(&self, job: &Value) -> Value {
        let admitted = self
            .lease(json!({"action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"]}))
            .await;
        admitted["intent"].clone()
    }
}

fn projection(_: &Extensions, value: &Value) -> Response {
    Json(value.clone()).into_response()
}

fn receipt(receipt: Receipt) -> Value {
    match receipt.outcome {
        ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(value))) => value,
        other => panic!("expected inline success, got {other:?}"),
    }
}

fn delivery(note: &Value) -> &Value {
    &note["deliveries"][0]["id"]
}

#[tokio::test]
async fn codex_queue_observation_mcp_pickup_reply_and_explicit_ack() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    let before_activation = case.note(false).await;
    assert!(case.lease(json!({"action":"claim"})).await.is_null());

    let note = case.note(true).await;
    let job = case.lease(json!({"action":"claim"})).await;
    assert_eq!(job["delivery_id"], *delivery(&note));
    assert!(job["created_at"].as_str().unwrap().ends_with('Z'));
    assert_ne!(job["delivery_id"], *delivery(&before_activation));
    assert!(case.lease(json!({"action":"claim"})).await.is_null());
    let intent = case.admit(&job).await;
    let (status, _) = case
        .request(
            "deliveries/lease",
            json!({"target":case.target,"lease":{
        "action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"]}}),
        )
        .await;
    assert_eq!(status, 409);

    let effect = json!({"kind":"provider_accepted","item_id":"synthetic-item"});
    let (status, record) = case.record(&job, &intent, effect.clone()).await;
    assert_eq!(status, 200, "{record}");
    assert_eq!(case.record(&job, &intent, effect).await.0, 200);
    assert_eq!(
        case.record(&job, &intent, json!({"kind":"transport_written"}))
            .await
            .0,
        400
    );
    assert_eq!(
        case.record(&job, &json!(Uuid::new_v4()), json!({"kind":"uncertain"}))
            .await
            .0,
        409
    );

    let queue = |item: &str, state: &str| {
        json!({"kind":"codex_queue","delivery_id":job["delivery_id"],
        "intent":intent,"item_id":item,"queue":state})
    };
    assert_eq!(
        case.observe(queue("unrelated-item", "removed")).await.0,
        409
    );
    assert_eq!(
        case.observe(queue("synthetic-item", "removed_with_exec"))
            .await
            .0,
        200
    );
    let state = case.delivery_state(delivery(&note)).await;
    assert_eq!(state, ("queued".into(), Some("uncertain".into()), false));

    let inbox = case.inbox().await;
    assert!(
        inbox["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == *delivery(&note))
    );
    let reply = case
        .command(
            "message_send",
            json!({"task_id":TASK,"body":"Synthetic exact reply",
        "reply_to":note["id"]}),
        )
        .await;
    assert_eq!(reply["reply_to"], note["id"]);
    assert!(!case.delivery_state(delivery(&note)).await.2);
    let ack = case
        .command("message_ack", json!({"delivery_id":delivery(&note)}))
        .await;
    assert_eq!(ack["state"], "acknowledged");
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("acknowledged".into(), Some("uncertain".into()), true)
    );
}

#[tokio::test]
async fn claude_transport_held_pickup_and_one_exact_reply_then_ack() {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(true).await;
    let job = case.lease(json!({"action":"claim"})).await;
    assert_eq!(job["reply_allowed"], true);
    let intent = case.admit(&job).await;
    let (status, record) = case
        .record(&job, &intent, json!({"kind":"transport_written"}))
        .await;
    assert_eq!(status, 200, "{record}");
    let status = json!({"kind":"claude_status","delivery_id":job["delivery_id"],"intent":intent,
        "original_message_id":note["id"],"status":"held"});
    assert_eq!(case.observe(status.clone()).await.0, 200);
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("transport_written".into()), false)
    );
    let inbox = case.inbox().await;
    let held = inbox["deliveries"]
        .as_array()
        .unwrap()
        .iter()
        .find(|d| d["id"] == *delivery(&note))
        .unwrap();
    assert_eq!(held["host_status"], "held");
    let held_at = held["host_status_at"]
        .as_str()
        .expect("stable host status time");
    assert_eq!(case.observe(status).await.0, 200);

    let reply = |id: &Value| {
        json!({"kind":"claude_reply","delivery_id":job["delivery_id"],
        "intent":intent,"original_message_id":id,"body":"Synthetic reply through exact peer"})
    };
    assert_eq!(case.observe(reply(&json!(Uuid::new_v4()))).await.0, 409);
    let (code, response) = case.observe(reply(&note["id"])).await;
    assert_eq!(code, 200, "{response}");
    assert_eq!(response["data"]["reply_to"], note["id"]);
    assert_eq!(
        response["data"]["author_session_id"],
        case.target.session_id
    );
    assert_eq!(case.observe(reply(&note["id"])).await.0, 403);
    assert!(!case.delivery_state(delivery(&note)).await.2);
    assert_eq!(
        case.command("message_ack", json!({"delivery_id":delivery(&note)}))
            .await["state"],
        "acknowledged"
    );
    let saved_at: String = sqlx::query_scalar(
        "SELECT details->>'host_status_at' FROM checklist.deliveries WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(delivery(&note).as_str().unwrap())
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(saved_at, held_at);

    let no_reply = case.note(false).await;
    let job = case.lease(json!({"action":"claim"})).await;
    let intent = case.admit(&job).await;
    assert_eq!(
        case.record(&job, &intent, json!({"kind":"transport_written"}))
            .await
            .0,
        200
    );
    assert_eq!(
        case.observe(
            json!({"kind":"claude_reply","delivery_id":job["delivery_id"],"intent":intent,
        "original_message_id":no_reply["id"],"body":"Uninvited"})
        )
        .await
        .0,
        403
    );
}

async fn assert_claude_observation_uncertainty(receipt: Value) {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(true).await;
    let job = case.lease(json!({"action":"claim"})).await;
    let intent = case.admit(&job).await;
    let transport = json!({"kind":"transport_written"});
    let result = json!({"kind":"uncertain","receipt":receipt});
    assert_eq!(case.record(&job, &intent, result.clone()).await.0, 409);
    let (code, response) = case.record(&job, &intent, transport.clone()).await;
    assert_eq!(code, 200, "{response}");

    let mut wrong_lease = job.clone();
    wrong_lease["lease"] = json!(Uuid::new_v4());
    assert_eq!(
        case.record(&wrong_lease, &intent, result.clone()).await.0,
        409
    );
    assert_eq!(
        case.record(&job, &json!(Uuid::new_v4()), result.clone())
            .await
            .0,
        409
    );
    let mut wrong_delivery = job.clone();
    wrong_delivery["delivery_id"] = json!(Uuid::new_v4());
    assert_eq!(
        case.record(&wrong_delivery, &intent, result.clone())
            .await
            .0,
        409
    );
    let mut invalid = result.clone();
    invalid["receipt"]["attempts"] = json!(2);
    assert_eq!(case.record(&job, &intent, invalid).await.0, 400);
    let mut stale = result.clone();
    stale["receipt"]["route_generation"] = json!("2");
    assert_eq!(case.record(&job, &intent, stale).await.0, 409);

    let (code, response) = case.record(&job, &intent, result.clone()).await;
    assert_eq!(
        code, 200,
        "the observation failure needs its own receipt: {response}"
    );
    assert_eq!(response["data"]["recorded"], true);
    let snapshot = || {
        sqlx::query_as::<_, (i64, Value, bool)>(
        "SELECT d.revision::bigint,d.details,COALESCE(m.details->'reply_used'='true'::jsonb,false)
         FROM checklist.deliveries d JOIN checklist.messages m
           ON (m.project_id,m.id)=(d.project_id,d.message_id)
         WHERE d.project_id=$1 AND d.id=$2",
    )
    .bind(PROJECT)
    .bind(delivery(&note).as_str().unwrap())
    .fetch_one(&case.fixture.pool)
    };
    let (revision, details, reply_used) = snapshot().await.unwrap();
    assert_eq!(details["desktop_relay_result"], transport);
    assert_eq!(details["transport_receipt"], receipt);
    assert!(details.get("host_status").is_none());
    assert!(!reply_used);
    assert_eq!(case.record(&job, &intent, result.clone()).await.0, 200);
    assert_eq!(case.record(&job, &intent, transport).await.0, 200);
    let mut conflicting = result.clone();
    if receipt.get("host_status").is_some() {
        conflicting["receipt"]["host_status"] = json!("expired");
        assert_eq!(case.record(&job, &intent, conflicting).await.0, 409);
    } else {
        conflicting["receipt"]["host_status"] = Value::Null;
        assert_eq!(case.record(&job, &intent, conflicting).await.0, 400);
    }
    assert_eq!(snapshot().await.unwrap(), (revision, details, reply_used));
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("transport_written".into()), false)
    );

    let received = checklist_store::agents::received(
        case.fixture.service.clone(),
        &case.fixture.owner.access_token,
        &case.target.session_id,
        &checklist_store::agents::ReceivedQuery {
            project_id: Some(PROJECT.into()),
            limit: None,
            cursor: None,
            message_id: None,
        },
        &[1; 32],
    )
    .await
    .unwrap();
    let row = received.data["items"]
        .as_array()
        .expect("Received items")
        .iter()
        .find(|row| row["message_id"] == note["id"])
        .expect("the original delivery appears in Received");
    assert_eq!(row["receipt"]["state"], "delivery_uncertain");
    assert_eq!(row["receipt"]["transport_outcome"], "delivered");
    assert_eq!(row["received"], false);

    if receipt.get("host_status").is_some() {
        let reply_failure = json!({
            "stage":"native_reply_record_failed","failed_write":"native_reply_record",
            "attempts":3,"route_generation":"1"
        });
        assert_eq!(
            case.record(
                &job,
                &intent,
                json!({"kind":"uncertain","receipt":reply_failure})
            )
            .await
            .0,
            200
        );
        assert_eq!(case.record(&job, &intent, result).await.0, 200);
        let (after, details, _) = snapshot().await.unwrap();
        assert_eq!(after, revision + 1);
        assert_eq!(details["transport_receipt"], reply_failure);
        assert_eq!(
            details["claude_observation_failures"]["delivery_host_status"],
            receipt
        );
        assert_eq!(
            details["claude_observation_failures"]["native_reply_record"],
            reply_failure
        );
    }
}

#[tokio::test]
async fn claude_lost_status_records_delivery_uncertain() {
    assert_claude_observation_uncertainty(json!({
        "stage":"host_status_record_failed","failed_write":"delivery_host_status",
        "attempts":3,"route_generation":"1","host_status":"held"
    }))
    .await;
}

#[tokio::test]
async fn claude_lost_reply_records_delivery_uncertain() {
    assert_claude_observation_uncertainty(json!({
        "stage":"native_reply_record_failed","failed_write":"native_reply_record",
        "attempts":3,"route_generation":"1"
    }))
    .await;
}

#[tokio::test]
async fn claude_reply_requires_the_same_send_authority_at_claim_admit_and_reply() {
    for (can_send, revoke_before_admit) in [(false, false), (true, true), (true, false)] {
        let case = Case::with_send(DesktopProvider::Claude, true, can_send).await;
        let note = case.note(true).await;
        let job = case.lease(json!({"action":"claim"})).await;
        assert_eq!(job["reply_allowed"], can_send);
        let revoke = || async {
            sqlx::query("UPDATE checklist.project_grants SET capabilities=capabilities-'message_send' WHERE project_id=$1 AND issuer_id=$2")
                .bind(PROJECT).bind(&case.target.session_id).execute(&case.fixture.pool).await.unwrap();
        };
        if revoke_before_admit {
            revoke().await;
        }
        let admitted = case
            .lease(json!({"action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"]}))
            .await;
        assert_eq!(admitted["reply_allowed"], can_send && !revoke_before_admit);
        let intent = &admitted["intent"];
        assert_eq!(
            case.record(&job, intent, json!({"kind":"transport_written"}))
                .await
                .0,
            200
        );
        if can_send && !revoke_before_admit {
            revoke().await;
        }

        let args = json!({"task_id":TASK,"body":"Ordinary reply","reply_to":note["id"]});
        let error = case.try_command("message_send", args).await.unwrap_err();
        assert_eq!(error.code(), "FORBIDDEN");
        let (code, response) = case.observe(json!({"kind":"claude_reply","delivery_id":job["delivery_id"],
            "intent":intent,"original_message_id":note["id"],"body":"Synthetic unauthorized reply"})).await;
        assert_eq!(code, 403, "{response}");
        let reply_used: bool = sqlx::query_scalar("SELECT (details->>'reply_used')::bool FROM checklist.messages WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(note["id"].as_str().unwrap()).fetch_one(&case.fixture.pool).await.unwrap();
        assert!(!reply_used);
        assert!(!case.delivery_state(delivery(&note)).await.2);
    }
}

#[tokio::test]
async fn refuses_wrong_audience_provider_machine_thread_and_generation() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    let body = json!({"target":case.target,"lease":{"action":"claim"}});
    assert_eq!(
        case.post("deliveries/lease", "invalid-fixture-token", &body)
            .await
            .0,
        401
    );
    for access in [&case.agent.access_token, &case.fixture.owner.access_token] {
        assert_eq!(case.post("deliveries/lease", access, &body).await.0, 403);
    }
    let variants = [
        ("provider", json!("claude")),
        ("project_id", json!(crate::identity_fixture::OTHER_PROJECT)),
        ("recipient_generation", json!(2)),
        ("conversation", json!(Uuid::new_v4())),
        ("installation", json!("different-installation")),
        ("session_id", json!(Uuid::new_v4())),
    ];
    for (field, value) in variants {
        let mut changed = body.clone();
        changed["target"][field] = value;
        assert_eq!(
            case.request("deliveries/lease", changed).await.0,
            403,
            "{field}"
        );
    }
    let wrong_host = Case::new(DesktopProvider::Codex, false).await;
    let (_, value) = wrong_host
        .request(
            "deliveries/lease",
            json!({
                "target":wrong_host.target,"lease":{"action":"claim"},
            }),
        )
        .await;
    assert_eq!(value["error"]["code"], "FORBIDDEN");
}

#[tokio::test]
async fn codex_storage_freshness_health_and_durable_open_cooldown() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    assert!(case.lease(json!({"action":"claim"})).await.is_null());
    sqlx::query("UPDATE checklist.installation SET codex_desktop_activated_at=clock_timestamp()-interval '2 hours'")
        .execute(&case.fixture.pool).await.unwrap();
    let old = case.note(false).await;
    let ahead = case.note(false).await;
    let health = case.note(false).await;
    sqlx::query(
        "UPDATE checklist.messages SET created_at=clock_timestamp()-interval '3601 seconds'
                   WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(old["id"].as_str().unwrap())
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query(
        "UPDATE checklist.messages SET created_at=clock_timestamp()+interval '5 minutes'
                   WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ahead["id"].as_str().unwrap())
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    sqlx::query("UPDATE checklist.messages SET author='system', author_kind='system',origin='system',
                    owner_proof_id=NULL,details='{\"protected_notice\":\"work_health\"}' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(health["id"].as_str().unwrap()).execute(&case.fixture.pool).await.unwrap();
    assert!(case.lease(json!({"action":"claim"})).await.is_null());

    for n in 0..3 {
        let note = case.note(false).await;
        let job = case.lease(json!({"action":"claim"})).await;
        assert_eq!(job["delivery_id"], *delivery(&note));
        let intent = case.admit(&job).await;
        let (status, response) = case
            .record(
                &job,
                &intent,
                json!({"kind":"provider_accepted","item_id":"one-item"}),
            )
            .await;
        assert_eq!(status, 200, "{response}");
        let open = json!({"kind":"codex_reserve_open","delivery_id":job["delivery_id"],
            "intent":intent,"item_id":"one-item"});
        let pending = json!({"kind":"codex_queue","delivery_id":job["delivery_id"],
            "intent":intent,"item_id":"one-item","queue":"pending"});
        assert_eq!(case.observe(pending).await.0, 200);
        assert_eq!(
            case.observe(open.clone()).await.1["data"]["admitted"],
            false
        );
        sqlx::query("UPDATE checklist.deliveries SET details=details ||
                        jsonb_build_object('desktop_relay_recorded_at',clock_timestamp()-interval '21 seconds')
                     WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(job["delivery_id"].as_str().unwrap()).execute(&case.fixture.pool).await.unwrap();
        if n == 1 {
            // Carry the first open to the prior enrollment for this same native
            // machine and thread. The cooldown applies to the physical queue.
            sqlx::query("INSERT INTO checklist.sessions (id,revision,machine_id,provider,native_installation,
                           native_conversation_id,authorization_generation,state,ended_at,details)
                         SELECT 'prior-desktop',1,machine_id,provider,'prior-installation',
                           native_conversation_id,1,'ended',clock_timestamp(),
                           jsonb_build_object('codex_last_open_at',details->'codex_last_open_at')
                         FROM checklist.sessions WHERE id=$1")
                .bind(&case.target.session_id).execute(&case.fixture.pool).await.unwrap();
            sqlx::query(
                "UPDATE checklist.sessions SET details=details-'codex_last_open_at' WHERE id=$1",
            )
            .bind(&case.target.session_id)
            .execute(&case.fixture.pool)
            .await
            .unwrap();
        }
        if n == 2 {
            sqlx::query("UPDATE checklist.sessions SET details=details ||
                        jsonb_build_object('codex_last_open_at',clock_timestamp()-interval '300 seconds')
                        WHERE id='prior-desktop'")
                .execute(&case.fixture.pool).await.unwrap();
        }
        assert_eq!(
            case.observe(open.clone()).await.1["data"]["admitted"],
            n != 1
        );
        assert_eq!(case.observe(open).await.1["data"]["admitted"], false);
        let outcome = json!({"kind":"codex_open_result","delivery_id":job["delivery_id"],
            "intent":intent,"item_id":"one-item","outcome":"exited_zero"});
        let expected = if n != 1 { 200 } else { 409 };
        assert_eq!(case.observe(outcome.clone()).await.0, expected);
        assert_eq!(case.observe(outcome).await.0, expected);
        assert!(!case.delivery_state(delivery(&note)).await.2);
    }
}

#[tokio::test]
async fn unknown_effect_stays_pickup_only_and_is_never_dispatched_again() {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(false).await;
    let job = case.lease(json!({"action":"claim"})).await;
    let intent = case.admit(&job).await;
    sqlx::query("UPDATE checklist.worker_jobs SET lease_until=clock_timestamp()-interval '1 second' WHERE target_id=$1")
        .bind(job["delivery_id"].as_str().unwrap()).execute(&case.fixture.pool).await.unwrap();
    assert!(case.lease(json!({"action":"claim"})).await.is_null());
    assert_eq!(
        case.record(&job, &intent, json!({"kind":"uncertain"}))
            .await
            .0,
        200
    );
    assert!(case.lease(json!({"action":"claim"})).await.is_null());
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("uncertain".into()), false)
    );
    assert!(
        case.inbox().await["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == *delivery(&note))
    );
}

async fn active_claim(case: &Case, domain: &str) {
    sqlx::query("INSERT INTO checklist.attempts(project_id,id,revision,task_id,session_id,principal,
                    phase,state,authorization_generation,authority_incarnation,authority_epoch,details)
                    SELECT $1,'fixture-attempt',1,$2,$3,$3,'implementation','active',1,
                      incarnation,authority_epoch,jsonb_build_object('installation',$4::text,'execution_domain',$5::text)
                    FROM checklist.installation")
        .bind(PROJECT).bind(TASK).bind(&case.target.session_id).bind(&case.target.installation)
        .bind(domain)
        .execute(&case.fixture.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET active_attempt_id='fixture-attempt' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(TASK).execute(&case.fixture.pool).await.unwrap();
}

async fn assert_claim_still_active(case: &Case) {
    let row: (String, Option<String>, String, i64) = sqlx::query_as(
        "SELECT a.state,t.active_attempt_id,s.state,s.authorization_generation::bigint FROM checklist.attempts a
         JOIN checklist.sessions s ON s.id=a.session_id JOIN checklist.tickets t ON t.project_id=a.project_id AND t.id=a.task_id
         WHERE a.project_id=$1 AND a.id='fixture-attempt'",
    ).bind(PROJECT).fetch_one(&case.fixture.pool).await.unwrap();
    assert_eq!(row.0, "active");
    assert_eq!(row.1.as_deref(), Some("fixture-attempt"));
    assert!(matches!(row.2.as_str(), "active" | "connected"));
    assert_eq!(row.3, 1);
}

#[tokio::test]
async fn closure_needs_independent_evidence_and_returns_the_exact_claim_for_pickup() {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(false).await;
    active_claim(&case, "claude_desktop").await;
    let process = json!({"state":"gone","digest":Digest::hash(b"fake process proof")});
    let registry = json!({"state":"absent","digest":Digest::hash(b"fake registry proof")});
    let same = json!({"state":"absent","digest":process["digest"]});
    let closure = |process: &Value, registry: &Value| {
        json!({
            "kind":"closure","process":process,"registry":registry,
        })
    };
    for (p, r) in [
        (&process, &json!({"state":"unavailable"})),
        (&json!({"state":"unavailable"}), &registry),
        (&json!({"state":"shared"}), &registry),
        (&json!({"state":"present"}), &registry),
        (&process, &json!({"state":"present"})),
        (&process, &same),
    ] {
        let (status, response) = case.observe(closure(p, r)).await;
        assert_eq!(status, 200, "{response}");
        assert_eq!(response["data"]["state"], "unknown");
    }
    assert_claim_still_active(&case).await;
    let (status, response) = case.observe(closure(&process, &registry)).await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["data"]["state"], "ended");
    assert_eq!(
        response["data"]["released_attempt_ids"],
        json!(["fixture-attempt"])
    );
    let (state, generation): (String, i64) = sqlx::query_as(
        "SELECT state,authorization_generation::bigint FROM checklist.sessions WHERE id=$1",
    )
    .bind(&case.target.session_id)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!((state.as_str(), generation), ("ended", 2));
    let (ticket, attempt): (String, String) = sqlx::query_as(
        "SELECT t.status_id::text,a.state FROM checklist.tickets t JOIN checklist.attempts a
           ON a.project_id=t.project_id AND a.task_id=t.id WHERE t.project_id=$1 AND t.id=$2",
    )
    .bind(PROJECT)
    .bind(TASK)
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!((ticket.as_str(), attempt.as_str()), ("queued", "released"));
    assert!(!case.delivery_state(delivery(&note)).await.2);
    let (status, replay) = case.observe(closure(&process, &registry)).await;
    assert_eq!(status, 200, "{replay}");
    assert_eq!(
        response["data"]["observation_ref"],
        replay["data"]["observation_ref"]
    );
}

#[tokio::test]
async fn shared_codex_host_cannot_release_a_claim_even_with_positive_witness_fields() {
    let case = Case::new(DesktopProvider::Codex, true).await;
    active_claim(&case, "codex_desktop").await;
    let (status, response) = case
        .observe(json!({"kind":"closure",
            "process":{"state":"gone","digest":Digest::hash(b"fixture process")},
            "registry":{"state":"absent","digest":Digest::hash(b"fixture registry")},
        }))
        .await;
    assert_eq!(status, 200, "{response}");
    assert_eq!(response["data"]["state"], "unknown");
    assert_claim_still_active(&case).await;
}

#[tokio::test]
async fn stale_grant_at_admit_keeps_pickup_and_creates_no_effect() {
    let case = Case::new(DesktopProvider::Claude, true).await;
    let note = case.note(false).await;
    let job = case.lease(json!({"action":"claim"})).await;
    sqlx::query(
        "UPDATE checklist.project_grants SET generation=generation+1
                 WHERE project_id=$1 AND issuer_id=$2",
    )
    .bind(PROJECT)
    .bind(&case.target.session_id)
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    let (status, _) = case
        .request(
            "deliveries/lease",
            json!({"target":case.target,"lease":{
                "action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"],
            }}),
        )
        .await;
    assert_eq!(status, 409);
    let effects: i64 =
        sqlx::query_scalar("SELECT count(*) FROM checklist.delivery_effect_attempts")
            .fetch_one(&case.fixture.pool)
            .await
            .unwrap();
    assert_eq!(effects, 0);
    assert_eq!(
        case.delivery_state(delivery(&note)).await,
        ("queued".into(), Some("unavailable".into()), false)
    );
}
