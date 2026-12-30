use crate::identity_fixture::PROJECT;
use checklist_api_identity::desktop_observations::DesktopProvider;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use uuid::Uuid;

#[path = "case.rs"]
mod case;
use case::Case;
#[cfg(all(target_os = "linux", debug_assertions))]
use case::{projection, receipt};

#[path = "uncertainty.rs"]
mod uncertainty;
use uncertainty::assert_claude_observation_uncertainty;

#[cfg(all(target_os = "linux", debug_assertions))]
#[path = "broker.rs"]
mod broker;

#[path = "hints_case.rs"]
mod hints_case;

const TASK: &str = "desktop-fixture-task";

fn delivery(note: &Value) -> &Value {
    &note["deliveries"][0]["id"]
}

#[checklist_test_pg::pg_test]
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

    assert_codex_pickup_reply_and_ack(&case, &note).await;
}

async fn assert_codex_pickup_reply_and_ack(case: &Case, note: &Value) {
    let inbox = case.inbox().await;
    assert!(
        inbox["deliveries"]
            .as_array()
            .unwrap()
            .iter()
            .any(|d| d["id"] == *delivery(note))
    );
    let reply = case
        .command(
            "message_send",
            json!({"task_id":TASK,"body":"Synthetic exact reply",
        "reply_to":note["id"]}),
        )
        .await;
    assert_eq!(reply["reply_to"], note["id"]);
    assert!(!case.delivery_state(delivery(note)).await.2);
    let ack = case
        .command("message_ack", json!({"delivery_id":delivery(note)}))
        .await;
    assert_eq!(ack["state"], "acknowledged");
    assert_eq!(
        case.delivery_state(delivery(note)).await,
        ("acknowledged".into(), Some("uncertain".into()), true)
    );
}

#[checklist_test_pg::pg_test]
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

    assert_uninvited_claude_reply_refused(&case).await;
}

async fn assert_uninvited_claude_reply_refused(case: &Case) {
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

#[checklist_test_pg::pg_test]
async fn claude_lost_status_records_delivery_uncertain() {
    assert_claude_observation_uncertainty(json!({
        "stage":"host_status_record_failed","failed_write":"delivery_host_status",
        "attempts":3,"route_generation":"1","host_status":"held"
    }))
    .await;
}

#[checklist_test_pg::pg_test]
async fn claude_lost_reply_records_delivery_uncertain() {
    assert_claude_observation_uncertainty(json!({
        "stage":"native_reply_record_failed","failed_write":"native_reply_record",
        "attempts":3,"route_generation":"1"
    }))
    .await;
}

#[checklist_test_pg::pg_test]
async fn claude_reply_requires_the_same_send_authority_at_claim_admit_and_reply() {
    for (can_send, revoke_before_admit) in [(false, false), (true, true), (true, false)] {
        assert_claude_send_authority_case(can_send, revoke_before_admit).await;
    }
}

async fn assert_claude_send_authority_case(can_send: bool, revoke_before_admit: bool) {
    let case = Case::with_send(DesktopProvider::Claude, true, can_send).await;
    let note = case.note(true).await;
    let job = case.lease(json!({"action":"claim"})).await;
    assert_eq!(job["reply_allowed"], can_send);
    if revoke_before_admit { revoke_message_send(&case).await; }
    let admitted = case.lease(json!({"action":"admit","delivery_id":job["delivery_id"],"lease":job["lease"]})).await;
    assert_eq!(admitted["reply_allowed"], can_send && !revoke_before_admit);
    let intent = &admitted["intent"];
    assert_eq!(case.record(&job, intent, json!({"kind":"transport_written"})).await.0, 200);
    if can_send && !revoke_before_admit { revoke_message_send(&case).await; }
    assert_unauthorized_claude_reply(&case, &job, intent, &note).await;
}

async fn revoke_message_send(case: &Case) {
    sqlx::query("UPDATE checklist.project_grants SET capabilities=capabilities-'message_send' WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(&case.target.session_id).execute(&case.fixture.pool).await.unwrap();
}

async fn assert_unauthorized_claude_reply(case: &Case, job: &Value, intent: &Value, note: &Value) {
    let args = json!({"task_id":TASK,"body":"Ordinary reply","reply_to":note["id"]});
    assert_eq!(case.try_command("message_send", args).await.unwrap_err().code(), "FORBIDDEN");
    let (code, response) = case.observe(json!({"kind":"claude_reply","delivery_id":job["delivery_id"],
        "intent":intent,"original_message_id":note["id"],"body":"Synthetic unauthorized reply"})).await;
    assert_eq!(code, 403, "{response}");
    let reply_used: bool = sqlx::query_scalar("SELECT (details->>'reply_used')::bool FROM checklist.messages WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(note["id"].as_str().unwrap()).fetch_one(&case.fixture.pool).await.unwrap();
    assert!(!reply_used && !case.delivery_state(delivery(note)).await.2);
}

#[checklist_test_pg::pg_test]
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

#[checklist_test_pg::pg_test]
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
        assert_codex_open_cooldown(&case, n).await;
    }
}

async fn assert_codex_open_cooldown(case: &Case, index: usize) {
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
    adjust_prior_codex_open(case, index).await;
    assert_codex_open_result(case, &note, (&job, &intent), open, index != 1).await;
}

async fn assert_codex_open_result(
    case: &Case,
    note: &Value,
    lease: (&Value, &Value),
    open: Value,
    allowed: bool,
) {
    let (job, intent) = lease;
    assert_eq!(
        case.observe(open.clone()).await.1["data"]["admitted"],
        allowed
    );
    assert_eq!(case.observe(open).await.1["data"]["admitted"], false);
    let outcome = json!({"kind":"codex_open_result","delivery_id":job["delivery_id"],
        "intent":intent,"item_id":"one-item","outcome":"exited_zero"});
    let expected = if allowed { 200 } else { 409 };
    assert_eq!(case.observe(outcome.clone()).await.0, expected);
    assert_eq!(case.observe(outcome).await.0, expected);
    assert!(!case.delivery_state(delivery(note)).await.2);
}

async fn adjust_prior_codex_open(case: &Case, index: usize) {
    if index == 1 {
        // Carry the first open to the prior enrollment for this same native
        // machine and thread. The cooldown applies to the physical queue.
        sqlx::query(
            "INSERT INTO checklist.sessions (id,revision,machine_id,provider,native_installation,
                       native_conversation_id,authorization_generation,state,ended_at,details)
                     SELECT 'prior-desktop',1,machine_id,provider,'prior-installation',
                       native_conversation_id,1,'ended',clock_timestamp(),
                       jsonb_build_object('codex_last_open_at',details->'codex_last_open_at')
                     FROM checklist.sessions WHERE id=$1",
        )
        .bind(&case.target.session_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
        sqlx::query(
            "UPDATE checklist.sessions SET details=details-'codex_last_open_at' WHERE id=$1",
        )
        .bind(&case.target.session_id)
        .execute(&case.fixture.pool)
        .await
        .unwrap();
    }
    if index == 2 {
        sqlx::query("UPDATE checklist.sessions SET details=details ||
                    jsonb_build_object('codex_last_open_at',clock_timestamp()-interval '300 seconds')
                    WHERE id='prior-desktop'")
            .execute(&case.fixture.pool).await.unwrap();
    }
}

#[checklist_test_pg::pg_test]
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

#[checklist_test_pg::pg_test]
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

#[checklist_test_pg::pg_test]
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

#[checklist_test_pg::pg_test]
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
