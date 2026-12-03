use super::{
    AUTHORITY, CAPS, claim_args, claim_authority, data, membership, queued_ticket, seed_project,
    start_triage, status, ticket_revision, triage, wait_for_work_waiters, wire, worker_intent,
};
use crate::{
    assembly::{Assembly, binding, send},
    identity_fixture::PROJECT,
};
use checklist_store::identity::Credentials;
use reqwest::StatusCode;
use serde_json::{Value, json};

pub(super) async fn stale_group_transition_cannot_apply_after_a_same_caller_move() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES ($1,'canceled',1,'Canceled','canceled',6)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let (key, machine) = server.machine(CAPS).await;
    let mut attestation = binding("worker", "same-caller-group-race", CAPS);
    attestation.roles.insert("orchestrator".into());
    let actor = server.enroll(&machine, &key, &attestation).await;

    let (source, destination, enrolled, moved, sibling) = prepare_move(&server, &actor).await;
    let moved_revision = ticket_revision(&server, &moved).await;
    let sibling_revision = ticket_revision(&server, &sibling).await;
    let move_args = json!({
        "triage_id":destination["id"],"expected_revision":destination["revision"],"changes":[
            {"task_id":moved,"expected_task_revision":moved_revision,"action":"add"},
        ]
    });
    let stale_args = json!({
        "triage_id":source["id"],"expected_revision":enrolled["revision"],
        "expected_member_revisions":{moved.clone():moved_revision,sibling.clone():sibling_revision},
        "action":"cancel",
    });
    race_move_and_transition(&server, &actor, &move_args, &stale_args).await;
    check_moved_membership(
        &server,
        [&moved, &sibling],
        [&destination, &source],
        [moved_revision, sibling_revision],
    )
    .await;
}

async fn prepare_move(
    server: &Assembly,
    actor: &Credentials,
) -> (Value, Value, Value, String, String) {
    let source = create_move_triage(server, "Synthetic source", "source Triage").await;
    let destination =
        create_move_triage(server, "Synthetic destination", "destination Triage").await;
    let moved = queued_ticket(server, "Moving membership").await;
    let sibling = queued_ticket(server, "Unaffected membership").await;
    let enrolled = data(
        worker_intent(
            server,
            actor,
            "group_membership",
            &json!({
                "triage_id":source["id"],"expected_revision":source["revision"],"changes":[
                    {"task_id":moved,"expected_task_revision":1,"action":"add"},
                    {"task_id":sibling,"expected_task_revision":1,"action":"add"},
                ]
            }),
        )
        .await,
        "add both source members",
    )
    .await;
    (source, destination, enrolled, moved, sibling)
}

async fn race_move_and_transition(
    server: &Assembly,
    actor: &Credentials,
    move_args: &Value,
    stale_args: &Value,
) {
    let move_id = server.mint(actor).await;
    let transition_id = server.mint(actor).await;
    let mut blocker = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut blocker, PROJECT)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    let call = |method, args, id| send(server.command(method, Some(PROJECT), args, actor, id));
    let move_call = call("group_membership", move_args, &move_id);
    let transition_call = async {
        second.notified().await;
        call("triage_transition", stale_args, &transition_id).await
    };
    let release = async {
        wait_for_work_waiters(server, 1).await;
        second.notify_one();
        wait_for_work_waiters(server, 2).await;
        blocker.commit().await.unwrap();
    };
    let (change, stale, ()) = tokio::join!(move_call, transition_call, release);
    data(change, "earlier move committed").await;
    let (status, stale) = wire(stale).await;
    assert!(!status.is_success());
    let paired: Value = crate::assembly::reference::fixture(
        "3B",
        include_str!("../../../fixtures/3B/scenarios.json"),
    );
    assert_eq!(stale["error"]["code"], paired["transition"]["raced"]);
}

pub(super) async fn helper_claim_keeps_orchestrator_triage_and_blocks_atomic_group_transition() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        VALUES ($1,'parked',1,'Parked','parked',6),($1,'canceled',1,'Canceled','canceled',7)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let baseline: Value = crate::assembly::reference::fixture(
        "3B",
        include_str!("../../../fixtures/3B/scenarios.json"),
    );
    let authority: Value = crate::assembly::reference::fixture("3C", AUTHORITY);
    let (key, machine) = server.machine(CAPS).await;
    let mut lead_binding = binding("worker", "triage-lead", CAPS);
    lead_binding.roles.insert("orchestrator".into());
    let lead = server.enroll(&machine, &key, &lead_binding).await;
    let helper = server
        .enroll(&machine, &key, &binding("worker", "triage-helper", CAPS))
        .await;
    let triage = start_triage(&server, &lead, "Actual helper claims", "start Triage").await;
    let triage_id = triage["id"].as_str().expect("orchestrated Triage");
    let (held, other, members, first) = place_helper_claim(&server, &lead, &helper, &triage).await;
    let before_held = check_blocked_transition(
        &server,
        &lead,
        triage_id,
        &members,
        [&held, &other],
        &baseline,
    )
    .await;
    check_takeover(
        &server,
        [&lead, &helper],
        triage_id,
        (&held, before_held),
        &first,
        &authority,
    )
    .await;
}

async fn place_helper_claim(
    server: &Assembly,
    lead: &Credentials,
    helper: &Credentials,
    triage: &Value,
) -> (String, String, Value, Value) {
    let triage_id = triage["id"].as_str().expect("orchestrated Triage");
    let held = queued_ticket(server, "Held by helper").await;
    let other = queued_ticket(server, "Unclaimed sibling").await;
    let members = data(
        worker_intent(
            server,
            lead,
            "group_membership",
            &json!({
                "triage_id":triage_id,"expected_revision":triage["revision"],
                "changes":[
                    {"task_id":held,"expected_task_revision":1,"action":"add"},
                    {"task_id":other,"expected_task_revision":1,"action":"add"}
                ],
            }),
        )
        .await,
        "add both current members",
    )
    .await;
    let held_revision = ticket_revision(server, &held).await;
    let first = data(
        worker_intent(
            server,
            helper,
            "work_claim",
            &claim_args(&held, held_revision),
        )
        .await,
        "helper claims allocated ticket",
    )
    .await;
    assert_eq!(membership(server, &held).await.as_deref(), Some(triage_id));
    (held, other, members, first)
}

async fn check_blocked_transition(
    server: &Assembly,
    lead: &Credentials,
    triage_id: &str,
    members: &Value,
    tickets: [&str; 2],
    baseline: &Value,
) -> i64 {
    let [held, other] = tickets;
    let before_held = ticket_revision(server, held).await;
    let before_other = ticket_revision(server, other).await;
    let transition = |action| {
        json!({
            "triage_id":triage_id,"expected_revision":members["revision"],
            "expected_member_revisions":{held:before_held,other:before_other},"action":action,
        })
    };
    let (_, refused) =
        wire(worker_intent(server, lead, "triage_transition", &transition("defer")).await).await;
    assert_eq!(refused["error"]["code"], baseline["transition"]["blocked"]);
    assert_eq!(ticket_revision(server, held).await, before_held);
    assert_eq!(ticket_revision(server, other).await, before_other);
    assert_eq!(status(server, other).await, "queued");
    let (_, refused) =
        wire(worker_intent(server, lead, "triage_transition", &transition("complete")).await).await;
    assert_eq!(
        refused["error"]["code"],
        baseline["transition"]["no_direction_cursor"]
    );
    before_held
}

async fn check_takeover(
    server: &Assembly,
    actors: [&Credentials; 2],
    triage_id: &str,
    held_revision: (&str, i64),
    first: &Value,
    authority: &Value,
) {
    let [lead, helper] = actors;
    let (held, before_held) = held_revision;
    let taken = data(worker_intent(server, lead, "work_takeover", &json!({
        "task_id":held,"expected_revision":before_held,"reason":"Synthetic eligible takeover",
    })).await, "eligible takeover").await;
    assert_ne!(taken["id"], first["id"]);
    let mut late = claim_authority(first);
    late["progress"] = json!("Late helper checkpoint");
    let (_, refused) = wire(worker_intent(server, helper, "work_checkpoint", &late).await).await;
    assert_eq!(refused["error"]["code"], authority["transfer"]["old_token"]);
    assert_eq!(membership(server, held).await.as_deref(), Some(triage_id));
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries d
        JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
        WHERE d.project_id=$1 AND m.task_id=$2 AND d.recipient_session_id=$3",
    )
    .bind(PROJECT)
    .bind(held)
    .bind(&helper.issuer_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        count, 1,
        "the old holder must get the single takeover notice"
    );
}

pub(super) async fn compatible_broker_reenrollment_requires_resume_and_changed_roles_fence_authority()
 {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let expected: Value = crate::assembly::reference::fixture(
        "3B",
        include_str!("../../../fixtures/3B/scenarios.json"),
    );
    let (key, machine) = server.machine(CAPS).await;
    let mut attested = binding("worker", "reenrolled-orchestration", CAPS);
    attested.roles.insert("orchestrator".into());
    let prior = server.enroll(&machine, &key, &attested).await;
    let group = start_triage(
        &server,
        &prior,
        "Verified re-enrollment",
        "start the attached Triage",
    )
    .await;
    let id = group["id"].as_str().expect("current Triage ID");
    let original = group["orchestration"]["id"]
        .as_str()
        .expect("original bound orchestration");
    let new = server.enroll(&machine, &key, &attested).await;
    assert_eq!(prior.issuer_id, new.issuer_id);
    assert_ne!(prior.issuer_generation, new.issuer_generation);
    let endpoint = format!("/v1/projects/{PROJECT}/triages");
    let intent =
        check_compatible_resume(&server, [&prior, &new], &endpoint, id, original, &expected).await;
    attested.roles.remove("orchestrator");
    let restricted = server.enroll(&machine, &key, &attested).await;
    check_changed_role_fence(&server, [&prior, &new, &restricted], &endpoint, id, intent).await;
}

async fn check_compatible_resume(
    server: &Assembly,
    credentials: [&Credentials; 2],
    endpoint: &str,
    id: &str,
    original: &str,
    expected: &Value,
) -> Value {
    let [prior, new] = credentials;
    assert_eq!(
        send(server.get(endpoint, prior)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let view = triage(server, endpoint, id).await;
    assert_eq!(view["orchestration_connection"], "recovery_required");
    let mut intent = json!({"triage_id":id,"expected_revision":view["revision"],
        "action":"checkpoint","reason":"Before the bound resume"});
    let (_, refused) = wire(worker_intent(server, new, "triage_orchestrate", &intent).await).await;
    assert_eq!(
        refused["error"]["code"],
        expected["orchestration"]["checkpoint_before_resume"]
    );
    intent["action"] = json!("resume");
    let resumed = data(
        worker_intent(server, new, "triage_orchestrate", &intent).await,
        "resume the compatible Triage",
    )
    .await;
    assert_eq!(resumed["orchestration_connection"], "current");
    assert_eq!(
        resumed["orchestration"]["resumed_from_orchestration_id"],
        original
    );
    assert_ne!(resumed["orchestration"]["id"], original);
    intent
}

async fn check_moved_membership(
    server: &Assembly,
    members: [&str; 2],
    triages: [&Value; 2],
    revisions: [i64; 2],
) {
    for (task, triage) in members.into_iter().zip(triages) {
        assert_eq!(
            membership(server, task).await.as_deref(),
            triage["id"].as_str()
        );
    }
    for (task, revision) in members.into_iter().zip(revisions) {
        assert_eq!(ticket_revision(server, task).await, revision);
    }
}

async fn check_changed_role_fence(
    server: &Assembly,
    credentials: [&Credentials; 3],
    endpoint: &str,
    id: &str,
    mut intent: Value,
) {
    let [prior, new, restricted] = credentials;
    assert_eq!(restricted.issuer_id, prior.issuer_id);
    assert_ne!(restricted.issuer_generation, new.issuer_generation);
    let now = triage(server, endpoint, id).await;
    assert_eq!(now["orchestration"]["state"], "fenced");
    assert_eq!(now["archived"], true);
    intent["expected_revision"] = now["revision"].clone();
    let (_, refused) =
        wire(worker_intent(server, restricted, "triage_orchestrate", &intent).await).await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN");
}

async fn create_move_triage(server: &Assembly, name: &str, step: &str) -> Value {
    let args = json!({"name":name,"purpose":"Paired race","phase":"review"});
    data(
        server
            .owner_command("triage_create", Some(PROJECT), &args)
            .await,
        step,
    )
    .await
}
