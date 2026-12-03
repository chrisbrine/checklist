use crate::{
    assembly::{Admission, Assembly, binding, json_response, send},
    identity_fixture::PROJECT,
};
use checklist_store::identity::Credentials;
use reqwest::{Response, StatusCode};
use serde_json::{Value, json};
use std::time::Duration;
use uuid::Uuid;

const AUTHORITY: &str = include_str!("../../fixtures/3C/scenarios.json");
const REVIEW: &str = include_str!("../../fixtures/3D/scenarios.json");
const CAPS: &[&str] = &[
    "settings_read",
    "task_get",
    "task_context",
    "work_claim",
    "work_checkpoint",
    "work_release",
    "work_takeover",
    "work_submit",
    "review_record",
    "review_context",
    "review_evidence_add",
    "triage_create",
    "triage_transition",
    "triage_list",
    "triage_orchestrate",
    "group_membership",
    "message_send",
    "message_ack",
    "message_delivery_list",
    "session_inbox",
];

pub(super) async fn seed_project(server: &Assembly) {
    let mut tx = server.db.pool.begin().await.unwrap();
    sqlx::query("INSERT INTO checklist.project_work_fences(project_id) VALUES($1)")
        .bind(PROJECT)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query("INSERT INTO checklist.epics(project_id,id,key,revision,name) VALUES($1,'epic','ID-E1',1,'Synthetic')")
        .bind(PROJECT).execute(&mut *tx).await.unwrap();
    sqlx::query("INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
        SELECT $1,name,1,name,name,ordinal FROM unnest(ARRAY['queued','active','review','blocked','done'])
        WITH ORDINALITY AS s(name,ordinal)").bind(PROJECT).execute(&mut *tx).await.unwrap();
    tx.commit().await.unwrap();
    server.db.store.prepare_event_window().await.unwrap();
}

pub(super) async fn queued_ticket(server: &Assembly, title: &str) -> String {
    let id = Uuid::new_v4().to_string();
    sqlx::query("INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,readiness,kind,details)
        VALUES ($1,$2,$2,1,'epic','queued',$3,'ready','question','{\"acceptance_revision\":1,\"acceptance\":[]}')")
        .bind(PROJECT).bind(&id).bind(title).execute(&server.db.pool).await.unwrap();
    id
}

async fn worker_intent(
    server: &Assembly,
    caller: &Credentials,
    method: &str,
    args: &Value,
) -> Response {
    let admission = server.mint(caller).await;
    send(server.command(method, Some(PROJECT), args, caller, &admission)).await
}

async fn data(reply: Response, step: &str) -> Value {
    let (status, body) = wire(reply).await;
    assert_eq!(
        status,
        StatusCode::OK,
        "{step}: {}",
        body["error"]["code"].as_str().unwrap_or("no-code")
    );
    body["data"].clone()
}

async fn wire(reply: Response) -> (StatusCode, Value) {
    let status = reply.status();
    let body = serde_json::from_slice(&reply.bytes().await.expect("fixture response body"))
        .expect("JSON fixture response");
    (status, body)
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled claim route and shared project work fence"
)]
async fn claim_rechecks_the_status_category_after_the_remap_writer_commits() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(&machine, &key, &binding("worker", "claim-remap-race", CAPS))
        .await;
    let ticket = queued_ticket(&server, "Remapped while claiming").await;
    let admission = server.mint(&worker).await;
    let mut status_writer = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut status_writer, PROJECT)
        .await
        .unwrap();

    let args = claim_args(&ticket, 1);
    let claim = send(server.command("work_claim", Some(PROJECT), &args, &worker, &admission));
    tokio::pin!(claim);
    tokio::select! {
        () = wait_for_work_waiters(&server, 1) => (),
        _ = &mut claim => panic!("claim finished before the conflicting writer committed"),
    }
    sqlx::query(
        "UPDATE checklist.statuses SET category='parked',revision=revision+1
        WHERE project_id=$1 AND id='queued'",
    )
    .bind(PROJECT)
    .execute(&mut *status_writer)
    .await
    .unwrap();
    status_writer.commit().await.unwrap();

    let (status, refused) = wire(claim.await).await;
    assert!(!status.is_success());
    assert_eq!(refused["error"]["code"], "INVALID_TRANSITION");
    let attempts: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts
        WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(attempts, 0);
    assert_eq!(ticket_revision(&server, &ticket).await, 1);
}

pub(super) async fn wait_for_work_waiters(server: &Assembly, count: i64) {
    tokio::time::timeout(Duration::from_secs(5), async {
        loop {
            let waiting: i64 = sqlx::query_scalar(
                "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
                 AND wait_event_type='Lock' AND query LIKE '%project_work_fences%FOR UPDATE%'",
            )
            .fetch_one(&server.db.pool)
            .await
            .unwrap();
            if waiting >= count {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("assembled requests reached the shared project work fence");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled Triage membership and atomic group transitions"
)]
async fn stale_group_transition_cannot_apply_after_a_same_caller_move() {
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

    let source = data(
        server
            .owner_command(
                "triage_create",
                Some(PROJECT),
                &json!({"name":"Synthetic source","purpose":"Paired race","phase":"review"}),
            )
            .await,
        "source Triage",
    )
    .await;
    let destination = data(
        server
            .owner_command(
                "triage_create",
                Some(PROJECT),
                &json!({"name":"Synthetic destination","purpose":"Paired race","phase":"review"}),
            )
            .await,
        "destination Triage",
    )
    .await;
    let moved = queued_ticket(&server, "Moving membership").await;
    let sibling = queued_ticket(&server, "Unaffected membership").await;
    let enrolled = data(
        worker_intent(
            &server,
            &actor,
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
    let move_id = server.mint(&actor).await;
    let transition_id = server.mint(&actor).await;
    let mut blocker = server.db.pool.begin().await.unwrap();
    checklist_store::projects::lock_project_work(&mut blocker, PROJECT)
        .await
        .unwrap();
    let second = tokio::sync::Notify::new();
    let move_call = send(server.command(
        "group_membership",
        Some(PROJECT),
        &move_args,
        &actor,
        &move_id,
    ));
    let transition_call = async {
        second.notified().await;
        send(server.command(
            "triage_transition",
            Some(PROJECT),
            &stale_args,
            &actor,
            &transition_id,
        ))
        .await
    };
    let release = async {
        wait_for_work_waiters(&server, 1).await;
        second.notify_one();
        wait_for_work_waiters(&server, 2).await;
        blocker.commit().await.unwrap();
    };
    let (change, stale, ()) = tokio::join!(move_call, transition_call, release);
    data(change, "earlier move committed").await;
    let (status, stale) = wire(stale).await;
    assert!(!status.is_success());
    let paired: Value =
        crate::assembly::reference::fixture("3B", include_str!("../../fixtures/3B/scenarios.json"));
    assert_eq!(stale["error"]["code"], paired["transition"]["raced"]);
    assert_eq!(
        membership(&server, &moved).await.as_deref(),
        destination["id"].as_str()
    );
    assert_eq!(
        membership(&server, &sibling).await.as_deref(),
        source["id"].as_str()
    );
    assert_eq!(ticket_revision(&server, &moved).await, moved_revision);
    assert_eq!(ticket_revision(&server, &sibling).await, sibling_revision);
}

fn claim_args(ticket: &str, revision: i64) -> Value {
    json!({"task_id":ticket,"expected_revision":revision})
}

fn claim_authority(claim: &Value) -> Value {
    let id = claim["id"].as_str().expect("claim attempt");
    let token = claim["claim_token"].as_str().expect("active claim token");
    json!({"attempt_id":id,"claim_token":token})
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled authority and project routes"
)]
async fn concurrent_claims_owner_assignment_and_live_token_rotation() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let fixture: Value = crate::assembly::reference::fixture("3C", AUTHORITY);
    let (key, machine) = server.machine(CAPS).await;
    let a = server
        .enroll(&machine, &key, &binding("worker", "claim-a", CAPS))
        .await;
    let b = server
        .enroll(&machine, &key, &binding("worker", "claim-b", CAPS))
        .await;

    let ticket = queued_ticket(&server, "Two independent workers").await;
    let args = claim_args(&ticket, 1);
    let a_admission = server.mint(&a).await;
    let b_admission = server.mint(&b).await;
    let call = |caller, intent| server.command("work_claim", Some(PROJECT), &args, caller, intent);
    let (a_reply, b_reply) =
        tokio::join!(send(call(&a, &a_admission)), send(call(&b, &b_admission)));
    let (winner, intent, reply, refused) = match (a_reply.status(), b_reply.status()) {
        (StatusCode::OK, error) if !error.is_success() => (&a, &a_admission, a_reply, b_reply),
        (error, StatusCode::OK) if !error.is_success() => (&b, &b_admission, b_reply, a_reply),
        _ => panic!("exactly one competing claim must commit"),
    };
    let first = data(reply, "implementation claim").await;
    let (_, refusal) = wire(refused).await;
    let code = refusal["error"]["code"]
        .as_str()
        .expect("claim refusal code");
    assert!(matches!(code, "CLAIM_CONFLICT" | "REVISION_CONFLICT"));
    assert_eq!(first["task"]["status_category"], fixture["claim"]["status"]);

    let receipt = format!("/v1/commands/{}", intent.id);
    let (_, observed) = json_response(server.get(&receipt, winner), StatusCode::OK).await;
    assert!(observed["data"].get("claim_token").is_none());
    let repeated = data(send(call(winner, intent)).await, "same claim admission").await;
    assert_eq!(first["id"], repeated["id"]);
    assert!(first["claim_token"].is_string() && repeated["claim_token"].is_string());
    assert!(
        first["claim_token"] != repeated["claim_token"],
        "claim replay did not rotate authority"
    );
    let active: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.attempts WHERE project_id=$1 AND task_id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(active, 1);

    let owned = queued_ticket(&server, "Reserved for the owner").await;
    sqlx::query("UPDATE checklist.tickets SET details=details || '{\"planned_assignee\":\"human\"}'::jsonb WHERE project_id=$1 AND id=$2")
        .bind(PROJECT).bind(&owned).execute(&server.db.pool).await.unwrap();
    let (_, denied) =
        wire(worker_intent(&server, winner, "work_claim", &claim_args(&owned, 1)).await).await;
    assert_eq!(denied["error"]["code"], fixture["claim"]["owner"]);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled authority, Triage, submission, review and delivery"
)]
async fn review_returns_keep_the_original_implementation_triage_and_exact_holder_notice() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let baseline: Value = crate::assembly::reference::fixture("3D", REVIEW);
    let (key, machine) = server.machine(CAPS).await;
    let mut implements = binding("worker", "implementation", CAPS);
    implements.roles.insert("reviewer".to_owned());
    let mut reviews = binding("reviewer", "independent-review", CAPS);
    reviews.roles.insert("orchestrator".to_owned());
    let worker = server.enroll(&machine, &key, &implements).await;
    let mut leads = binding("worker", "implementation-lead", CAPS);
    leads.roles.insert("orchestrator".to_owned());
    let lead = server.enroll(&machine, &key, &leads).await;
    let reviewer = server.enroll(&machine, &key, &reviews).await;
    let reviewing = data(
        worker_intent(
            &server,
            &reviewer,
            "triage_orchestrate",
            &json!({"action":"start","name":"Review Triage"}),
        )
        .await,
        "start independent Triage",
    )
    .await;
    let implementation = data(
        worker_intent(
            &server,
            &lead,
            "triage_orchestrate",
            &json!({"action":"start","name":"Implementation Triage"}),
        )
        .await,
        "start implementation Triage",
    )
    .await;

    for variant in [
        "reject",
        "evidence_missing",
        "not_run",
        "implementation_blocked",
        "reviewer_blocked",
        "unavailable_holder",
    ] {
        let task = queued_ticket(&server, variant).await;
        let implementation_revision: i64 = sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.triages WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(implementation["id"].as_str().unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        data(
            worker_intent(
                &server,
                &lead,
                "group_membership",
                &json!({
                    "triage_id":implementation["id"],"expected_revision":implementation_revision,
                    "changes":[{"task_id":task,"expected_task_revision":1,"action":"add"}]
                }),
            )
            .await,
            "implementation orchestrator allocates the ticket",
        )
        .await;
        let revision = ticket_revision(&server, &task).await;
        let claim = data(
            worker_intent(&server, &worker, "work_claim", &claim_args(&task, revision)).await,
            "claim",
        )
        .await;
        assert_eq!(
            membership(&server, &task).await.as_deref(),
            implementation["id"].as_str()
        );
        let mut args = claim_authority(&claim);
        args["acceptance_revision"] = json!(1);
        args["evidence_manifest"] =
            json!({"kind":"decision","decision":{"text":"Synthetic exact decision"}});
        let submission = data(
            worker_intent(&server, &worker, "work_submit", &args).await,
            "submit target",
        )
        .await;
        let manifest = submission["manifest_id"]
            .as_str()
            .expect("immutable submission ID");
        let request: String = sqlx::query_scalar("SELECT id::text FROM checklist.review_requests
            WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='review' AND state='queued'")
            .bind(PROJECT).bind(&task).bind(manifest).fetch_one(&server.db.pool).await.unwrap();
        let mut review_args = json!({"task_id":task,"expected_revision":submission["task"]["revision"],
            "phase":"review","review_request_id":request,"target_manifest_id":manifest,"gate":"review"});
        let original = review_args.clone();
        review_args["target_manifest_id"] = json!(Uuid::new_v4());
        let (_, denied) =
            wire(worker_intent(&server, &reviewer, "work_claim", &review_args).await).await;
        assert_eq!(
            denied["error"]["code"], "REVIEW_TARGET_MISMATCH",
            "{variant}"
        );
        let (_, denied) =
            wire(worker_intent(&server, &worker, "work_claim", &original).await).await;
        assert_eq!(
            denied["error"]["code"], baseline["independence"]["current_holder"],
            "{variant}"
        );
        let claim = data(
            worker_intent(&server, &reviewer, "work_claim", &original).await,
            "review claim",
        )
        .await;
        assert_eq!(
            membership(&server, &task).await.as_deref(),
            reviewing["id"].as_str()
        );

        let mut verdict = claim_authority(&claim);
        verdict["review_request_id"] = json!(request);
        verdict["target_manifest_id"] = json!(manifest);
        verdict["gate"] = json!("review");
        verdict["checks"] = json!([]);
        verdict["verdict"] = json!(match variant {
            "implementation_blocked" | "reviewer_blocked" => "blocked",
            "unavailable_holder" => "evidence_missing",
            other => other,
        });
        match variant {
            "implementation_blocked" => {
                verdict["blocked_on"] = json!("implementation");
                verdict["reason"] = json!("Implementation data required");
            }
            "not_run" => {
                verdict["check"] = json!("Synthetic observation");
                verdict["reason"] = json!("Missing fixture");
            }
            "evidence_missing" | "unavailable_holder" => {
                verdict["reason"] = json!("Supplemental fixture required");
            }
            _ => {}
        }
        if variant == "unavailable_holder" {
            let current = triage(
                &server,
                &format!("/v1/projects/{PROJECT}/triages"),
                implementation["id"].as_str().unwrap(),
            )
            .await;
            data(
                worker_intent(&server, &lead, "triage_orchestrate", &json!({
                    "action":"finish","triage_id":implementation["id"],"expected_revision":current["revision"]
                })).await,
                "finish original implementation Triage before pickup-only return",
            ).await;
            server.revoke(&worker, None).await;
        }
        let admission = server.mint(&reviewer).await;
        let submit = |intent: &Admission| {
            server.command("review_record", Some(PROJECT), &verdict, &reviewer, intent)
        };
        let first = data(send(submit(&admission)).await, "record review verdict").await;
        let replay = data(send(submit(&admission)).await, "same verdict admission").await;
        assert_eq!(first, replay, "{variant} review receipt changed on replay");
        let saved: Vec<(String, bool)> = sqlx::query_as(
            "SELECT id,pickup_pending FROM checklist.messages
             WHERE project_id=$1 AND task_id=$2 AND details->>'protected_notice'='verdict'",
        )
        .bind(PROJECT)
        .bind(&task)
        .fetch_all(&server.db.pool)
        .await
        .unwrap();
        let notice = first["return_notice_message_id"]
            .as_str()
            .or_else(|| first["implementation_return"]["message_id"].as_str());
        let current = status(&server, &task).await;
        if variant == "unavailable_holder" {
            let expected = &baseline["verdicts"][variant];
            assert_eq!(current, expected["status"]);
            assert_eq!(
                first["implementation_return"]["state"],
                expected["return_state"]
            );
            assert!(first["implementation_return"]["claim_token"].is_null());
            assert!(membership(&server, &task).await.is_none());
            let notice = notice.expect("saved pickup-only return");
            assert_eq!(saved, [(notice.to_owned(), true)]);
            super::assert_deliveries(&server, notice, "queued", &[]).await;
            let replacement = server
                .enroll(&machine, &key, &binding("worker", "new-implementer", CAPS))
                .await;
            let revision = ticket_revision(&server, &task).await;
            data(
                worker_intent(
                    &server,
                    &replacement,
                    "work_claim",
                    &claim_args(&task, revision),
                )
                .await,
                "another implementer can claim the returned ticket",
            )
            .await;
            continue;
        }
        let paired = &baseline["return_triage"][variant];
        assert_eq!(current, paired["status"], "{variant}");
        let expected_triage = match paired["membership"].as_str().unwrap() {
            "implementation" => implementation["id"].as_str(),
            "review" | "reviewing" => reviewing["id"].as_str(),
            "none" => None,
            _ => panic!("unexpected paired Triage value"),
        };
        assert_eq!(
            membership(&server, &task).await.as_deref(),
            expected_triage,
            "{variant}"
        );
        assert_eq!(json!(saved.len()), paired["notice"]["count"], "{variant}");
        let recipients: Vec<_> = paired["notice"]["recipients"]
            .as_array()
            .unwrap()
            .iter()
            .map(|role| match role.as_str().unwrap() {
                "holder" => (&worker, "handler"),
                "orchestrator" => (&lead, "triage_orchestrator"),
                _ => panic!("unexpected Swift recipient role {role}"),
            })
            .collect();
        match notice {
            Some(notice) => {
                assert_eq!(saved, [(notice.to_owned(), false)]);
                super::assert_deliveries(&server, notice, "queued", &recipients).await;
            }
            None => {
                assert!(saved.is_empty() && recipients.is_empty(), "{variant}");
            }
        }
        assert!(first["implementation_return"].get("claim_token").is_none());
    }
}

async fn status(server: &Assembly, ticket: &str) -> String {
    let (_, result) = json_response(
        server.get(
            &format!("/v1/projects/{PROJECT}/tickets/{ticket}"),
            &server.db.owner,
        ),
        StatusCode::OK,
    )
    .await;
    result["data"]["status_category"]
        .as_str()
        .unwrap()
        .to_owned()
}

async fn membership(server: &Assembly, ticket: &str) -> Option<String> {
    sqlx::query_scalar(
        "SELECT triage_id::text FROM checklist.triage_memberships
        WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_optional(&server.db.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled Triage, claim, completion and takeover hooks"
)]
async fn helper_claim_keeps_orchestrator_triage_and_blocks_atomic_group_transition() {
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
    let baseline: Value =
        crate::assembly::reference::fixture("3B", include_str!("../../fixtures/3B/scenarios.json"));
    let authority: Value = crate::assembly::reference::fixture("3C", AUTHORITY);
    let (key, machine) = server.machine(CAPS).await;
    let mut lead_binding = binding("worker", "triage-lead", CAPS);
    lead_binding.roles.insert("orchestrator".into());
    let lead = server.enroll(&machine, &key, &lead_binding).await;
    let helper = server
        .enroll(&machine, &key, &binding("worker", "triage-helper", CAPS))
        .await;
    let triage = data(
        worker_intent(
            &server,
            &lead,
            "triage_orchestrate",
            &json!({"action":"start","name":"Actual helper claims"}),
        )
        .await,
        "start Triage",
    )
    .await;
    let triage_id = triage["id"].as_str().expect("orchestrated Triage");
    let held = queued_ticket(&server, "Held by helper").await;
    let other = queued_ticket(&server, "Unclaimed sibling").await;
    let members = data(
        worker_intent(
            &server,
            &lead,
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
    let held_revision = ticket_revision(&server, &held).await;
    let first = data(
        worker_intent(
            &server,
            &helper,
            "work_claim",
            &claim_args(&held, held_revision),
        )
        .await,
        "helper claims allocated ticket",
    )
    .await;
    assert_eq!(membership(&server, &held).await.as_deref(), Some(triage_id));

    let before_held = ticket_revision(&server, &held).await;
    let before_other = ticket_revision(&server, &other).await;
    let transition = |action| {
        json!({
            "triage_id":triage_id,"expected_revision":members["revision"],
            "expected_member_revisions":{held.clone():before_held,other.clone():before_other},"action":action,
        })
    };
    let (_, refused) =
        wire(worker_intent(&server, &lead, "triage_transition", &transition("defer")).await).await;
    assert_eq!(refused["error"]["code"], baseline["transition"]["blocked"]);
    assert_eq!(ticket_revision(&server, &held).await, before_held);
    assert_eq!(ticket_revision(&server, &other).await, before_other);
    assert_eq!(status(&server, &other).await, "queued");
    let (_, refused) =
        wire(worker_intent(&server, &lead, "triage_transition", &transition("complete")).await)
            .await;
    assert_eq!(
        refused["error"]["code"],
        baseline["transition"]["no_direction_cursor"]
    );

    let taken = data(worker_intent(&server, &lead, "work_takeover", &json!({
        "task_id":held,"expected_revision":before_held,"reason":"Synthetic eligible takeover",
    })).await, "eligible takeover").await;
    assert_ne!(taken["id"], first["id"]);
    let mut late = claim_authority(&first);
    late["progress"] = json!("Late helper checkpoint");
    let (_, refused) = wire(worker_intent(&server, &helper, "work_checkpoint", &late).await).await;
    assert_eq!(refused["error"]["code"], authority["transfer"]["old_token"]);
    assert_eq!(membership(&server, &held).await.as_deref(), Some(triage_id));
    let count: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.deliveries d
        JOIN checklist.messages m ON m.project_id=d.project_id AND m.id=d.message_id
        WHERE d.project_id=$1 AND m.task_id=$2 AND d.recipient_session_id=$3",
    )
    .bind(PROJECT)
    .bind(&held)
    .bind(&helper.issuer_id)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(
        count, 1,
        "the old holder must get the single takeover notice"
    );
}

async fn ticket_revision(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires brokered parent and child claims with weighted lane reservations"
)]
async fn weighted_child_lane_fences_a_sibling_until_the_first_child_releases() {
    let baseline = crate::assembly::reference::fixture("3C", AUTHORITY);
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "UPDATE checklist.projects SET details=details || '{\"policy\":{\"lane_capacities\":{\"worker\":3}}}'::jsonb WHERE id=$1",
    ).bind(PROJECT).execute(&server.db.pool).await.unwrap();
    let caps = [
        "work_claim",
        "work_delegate",
        "work_child_accept",
        "work_release",
    ];
    let (key, machine) = server.machine(&caps).await;
    let parent_binding = binding("worker", "weighted-parent", &caps);
    let parent = server.enroll(&machine, &key, &parent_binding).await;
    let mut children = Vec::new();
    for name in ["weighted-first", "weighted-second"] {
        let mut child = parent_binding.clone();
        child.subagent = Some(name.into());
        child.parent_session = Some(parent.issuer_id.clone());
        children.push(server.enroll(&machine, &key, &child).await);
    }
    let task = queued_ticket(&server, "Weighted child reservations").await;
    let mut claim = claim_args(&task, 1);
    claim["lane_scopes"] = json!([{"lane_id":"worker","units":3}]);
    let claimed = data(
        worker_intent(&server, &parent, "work_claim", &claim).await,
        "claim weighted parent lane",
    )
    .await;
    let mut offers = Vec::new();
    for child in &children {
        let mut offer = claim_authority(&claimed);
        offer["child_session_id"] = json!(child.issuer_id);
        offer["lane_scopes"] = json!([{"lane_id":"worker","units":2}]);
        offers.push(
            data(
                worker_intent(&server, &parent, "work_delegate", &offer).await,
                "offer a two-unit child lane",
            )
            .await,
        );
    }
    let first = data(
        worker_intent(
            &server,
            &children[0],
            "work_child_accept",
            &json!({"delegation_id":offers[0]["id"]}),
        )
        .await,
        "first child uses two units",
    )
    .await;
    let second_offer = json!({"delegation_id":offers[1]["id"]});
    let original = server.mint(&children[1]).await;
    let attempt = || {
        server.command(
            "work_child_accept",
            Some(PROJECT),
            &second_offer,
            &children[1],
            &original,
        )
    };
    let (status, refusal) = wire(send(attempt()).await).await;
    assert_eq!(status, StatusCode::CONFLICT);
    assert_eq!(
        refusal["error"]["code"],
        baseline["children"]["sibling_full"]
    );
    assert_eq!(refusal["error"]["details"]["lane_id"], "worker");
    let mut release = claim_authority(&first);
    release["reason"] = json!("Release two units for the sibling");
    let released = data(
        worker_intent(&server, &children[0], "work_release", &release).await,
        "release the first child lane",
    )
    .await;
    assert_eq!(released["state"], baseline["children"]["child_release"]);
    let (_, replay) = wire(send(attempt()).await).await;
    assert_eq!(replay, refusal);
    let second = data(
        worker_intent(&server, &children[1], "work_child_accept", &second_offer).await,
        "sibling now fits the parent lane",
    )
    .await;
    assert_eq!(second["lane_scopes"][0]["units"], 2);
    assert_eq!(second["task"]["active_attempt_id"], claimed["id"]);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled work health, history and signed human requests"
)]
async fn accepted_child_progress_keeps_parent_authority_and_owner_answer_reconciles_known_wait() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [
        "work_claim",
        "work_delegate",
        "work_child_accept",
        "work_checkpoint",
        "work_health_get",
        "history_list",
        "human_request_create",
        "session_inbox",
    ];
    let (key, machine) = server.machine(&caps).await;
    let parent_binding = binding("worker", "health-parent", &caps);
    let parent = server.enroll(&machine, &key, &parent_binding).await;
    let mut child_binding = parent_binding;
    child_binding.subagent = Some("health-child".into());
    child_binding.parent_session = Some(parent.issuer_id.clone());
    let child = server.enroll(&machine, &key, &child_binding).await;
    let ticket = queued_ticket(&server, "Current parent and accepted child").await;
    let claimed = data(
        worker_intent(&server, &parent, "work_claim", &claim_args(&ticket, 1)).await,
        "parent claims ticket",
    )
    .await;
    let mut delegation = claim_authority(&claimed);
    delegation["child_session_id"] = json!(child.issuer_id);
    let offer = data(
        worker_intent(&server, &parent, "work_delegate", &delegation).await,
        "send real delegation",
    )
    .await;
    let accepted = data(
        worker_intent(
            &server,
            &child,
            "work_child_accept",
            &json!({
                "delegation_id":offer["id"],
            }),
        )
        .await,
        "brokered child accepts delegation",
    )
    .await;
    let mut progress = claim_authority(&accepted);
    progress["progress"] = json!("Synthetic child made a distinct checkpoint");
    data(
        worker_intent(&server, &child, "work_checkpoint", &progress).await,
        "child checkpoint",
    )
    .await;

    let request = data(
        worker_intent(
            &server,
            &parent,
            "human_request_create",
            &json!({
                "task_id":ticket,"title":"Owner response","blocking":true,"questions":[
                    {"id":"owner-choice","prompt":"What should happen?"},
                    {"id":"evidence","type":"check","prompt":"Was the demo checked?"}
                ],
            }),
        )
        .await,
        "worker creates blocking owner request",
    )
    .await;
    let request_id = request["id"].as_str().expect("exact owner request ID");
    let owner = &server.db.owner;
    let health = format!("/v1/projects/{PROJECT}/tickets/{ticket}/health");
    let (headers, before) = json_response(server.get(&health, owner), StatusCode::OK).await;
    let info = &before["data"];
    assert_eq!(info["current_target"]["id"], claimed["id"]);
    assert_eq!(info["current_target"]["session_id"], parent.issuer_id);
    assert_eq!(info["last_progress_clock"], "attempt");
    let child_progress: String = sqlx::query_scalar(
        "SELECT to_char(date_trunc('second',health_progress_at) AT TIME ZONE 'UTC','YYYY-MM-DD\"T\"HH24:MI:SS\"Z\"')
           FROM checklist.attempts WHERE project_id=$1 AND id=$2",
    ).bind(PROJECT).bind(accepted["id"].as_str().unwrap()).fetch_one(&server.db.pool).await.unwrap();
    let observed = time::OffsetDateTime::parse(
        info["last_progress_at"].as_str().unwrap(),
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    let child_time = time::OffsetDateTime::parse(
        &child_progress,
        &time::format_description::well_known::Rfc3339,
    )
    .unwrap();
    assert_eq!(observed, child_time);
    assert!(
        info["known_waits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|wait| wait["id"] == request_id)
    );
    assert_eq!(info["native_wake"], "unavailable");

    let answer = json!({
        "request_id":request_id,"expected_revision":request["revision"],"response":"answered",
        "explanation":"Inspection still pending","answers":[{"question_id":"owner-choice","text":"Continue"},
        {"question_id":"evidence","result":"not_checked"}],
    });
    let (_, forged) =
        wire(worker_intent(&server, &parent, "human_request_answer", &answer).await).await;
    assert!(matches!(
        forged["error"]["code"].as_str(),
        Some("FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED")
    ));
    let paired: Value =
        crate::assembly::reference::fixture("3E", include_str!("../../fixtures/3E/scenarios.json"));
    let partial = data(
        server
            .owner_command("human_request_answer", Some(PROJECT), &answer)
            .await,
        "signed partial owner response",
    )
    .await;
    assert_eq!(partial["state"], paired["request"]["state_after_partial"]);
    assert_eq!(
        partial["responses"][0]["origin"],
        paired["request"]["partial_origin"]
    );
    assert_eq!(
        partial["responses"][0]["complete"],
        paired["request"]["partial_complete"]
    );
    let mut final_answer = answer;
    final_answer["expected_revision"] = partial["revision"].clone();
    final_answer["answers"][1]["result"] = json!("passed");
    let final_response = data(
        server
            .owner_command("human_request_answer", Some(PROJECT), &final_answer)
            .await,
        "signed final owner response",
    )
    .await;
    assert_eq!(final_response["state"], paired["request"]["final_state"]);
    assert_eq!(
        final_response["responses"][1]["complete"],
        paired["request"]["final_complete"]
    );

    let (_, refreshed) = json_response(
        server.get(&health, owner).header(
            reqwest::header::IF_NONE_MATCH,
            headers[reqwest::header::ETAG].clone(),
        ),
        StatusCode::OK,
    )
    .await;
    assert_eq!(refreshed["data"]["current_target"]["id"], claimed["id"]);
    assert!(
        !refreshed["data"]["known_waits"]
            .as_array()
            .unwrap()
            .iter()
            .any(|wait| wait["id"] == request_id)
    );
    let (_, history) = json_response(
        server.get_query(
            &format!("/v1/projects/{PROJECT}/history"),
            owner,
            &[("task_id", ticket.as_str())],
        ),
        StatusCode::OK,
    )
    .await;
    let events = history["events"]
        .as_array()
        .or_else(|| history["data"]["events"].as_array())
        .expect("bounded history events");
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "work_checkpoint")
    );
    assert!(
        events
            .iter()
            .any(|event| event["kind"] == "human_request_answered")
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires assembled review, inspected-byte attachment and completion hooks"
)]
async fn passing_independent_review_is_bound_to_the_exact_inspected_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let (key, machine) = server.machine(CAPS).await;
    let worker = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "bytes-implementer", CAPS),
        )
        .await;
    let reviewer = server
        .enroll(&machine, &key, &binding("reviewer", "bytes-reviewer", CAPS))
        .await;
    let ticket = queued_ticket(&server, "Exact reviewed artifact").await;
    let round = super::terminal_media::linked_draft(&server, &ticket).await;
    let expected_candidate = b"Synthetic, exact review target.";
    let candidate = super::storage::upload(
        &server,
        Some(&ticket),
        "candidate.txt",
        "attachment",
        expected_candidate,
    )
    .await;
    let artifact = candidate["object_series_id"]
        .as_str()
        .expect("managed candidate");
    let attempt = data(
        worker_intent(&server, &worker, "work_claim", &claim_args(&ticket, 1)).await,
        "claim real source ticket",
    )
    .await;
    let mut proposal = claim_authority(&attempt);
    proposal["acceptance_revision"] = json!(1);
    proposal["evidence_manifest"] = json!({"kind":"artifact","artifact_refs":[{
        "artifact_id":artifact,"sha256":checklist_domain::identity::Digest::hash(expected_candidate),
    }]});
    let submitted = data(
        worker_intent(&server, &worker, "work_submit", &proposal).await,
        "submit the managed candidate",
    )
    .await;
    let verdict = record_independent_pass(&server, &reviewer, &ticket, &submitted).await;
    assert_eq!(verdict["completion"]["completed"], true);
    assert_eq!(status(&server, &ticket).await, "done");
    tokio::time::timeout(Duration::from_secs(15), async {
        while super::terminal_media::round_state(&server, &round).await != "archived" {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the terminal media worker archives the draft after the review completes the ticket");
}

async fn record_independent_pass(
    server: &Assembly,
    reviewer: &Credentials,
    ticket: &str,
    submitted: &Value,
) -> Value {
    let manifest = submitted["manifest_id"]
        .as_str()
        .expect("pinned submitted manifest");
    let review_request: String = sqlx::query_scalar(
        "SELECT id::text FROM checklist.review_requests
        WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='review' AND state='queued'",
    )
    .bind(PROJECT)
    .bind(ticket)
    .bind(manifest)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    let claim = data(
        worker_intent(
            server,
            reviewer,
            "work_claim",
            &json!({
                "task_id":ticket,"expected_revision":submitted["task"]["revision"],"phase":"review",
                "review_request_id":review_request,"target_manifest_id":manifest,"gate":"review",
            }),
        )
        .await,
        "independent review claim",
    )
    .await;
    let verdict =
        independent_pass_input(server, reviewer, ticket, &review_request, manifest, &claim).await;
    data(
        worker_intent(server, reviewer, "review_record", &verdict).await,
        "publish the exact independent verdict",
    )
    .await
}

async fn independent_pass_input(
    server: &Assembly,
    reviewer: &Credentials,
    ticket: &str,
    review_request: &str,
    manifest: &str,
    claim: &Value,
) -> Value {
    const BODY: &str = "Reviewed the exact staged bytes and the required project contract.";
    let mut report = claim_authority(claim);
    report["title"] = json!("Fixture inspection");
    report["body"] = json!(BODY);
    let report = data(
        worker_intent(server, reviewer, "review_evidence_add", &report).await,
        "server stores and binds exact report bytes",
    )
    .await;
    let report_id = report["id"].as_str().expect("verified report artifact");
    let report_sha = checklist_domain::identity::Digest::hash(BODY.as_bytes()).to_string();
    assert_eq!(report["sha256"], report_sha);
    let lease = data(
        server
            .owner_command(
                "attachment_read",
                Some(PROJECT),
                &json!({
                    "attachment_id":report_id,"representation":"original",
                }),
            )
            .await,
        "authorized report download lease",
    )
    .await;
    let served = send(server.transfer(reqwest::Method::GET, &lease["transfer"])).await;
    assert!(
        served.status().is_success(),
        "serve inspected bytes through the real edge"
    );
    assert_eq!(served.bytes().await.unwrap().as_ref(), BODY.as_bytes());

    let ctx = format!("/v1/projects/{PROJECT}/review-requests/{review_request}/context");
    let (_, context) = json_response(
        server.get_query(
            &ctx,
            reviewer,
            &[
                ("task_id", ticket),
                ("target_manifest_id", manifest),
                ("gate", "review"),
            ],
        ),
        StatusCode::OK,
    )
    .await;
    let contract = &context["data"]["review_contract"];
    let evidence = json!({"artifact_id":report_id,"sha256":report_sha});
    let satisfied = |family| {
        contract[family]
            .as_array()
            .expect("pinned review requirements")
            .iter()
            .map(|row| {
                json!({"requirement_id":row["id"],"result":"pass",
            "rationale":"The exact synthetic bytes were inspected.","evidence_refs":[evidence]})
            })
            .collect::<Vec<_>>()
    };
    let mut verdict = claim_authority(claim);
    verdict["review_request_id"] = json!(review_request);
    verdict["target_manifest_id"] = json!(manifest);
    verdict["gate"] = json!("review");
    verdict["verdict"] = json!("pass");
    verdict["checks"] = json!([]);
    verdict["review_assessment"] = json!({"contract_sha256":contract["sha256"],"target_manifest_id":manifest,
        "acceptance":satisfied("acceptance"),"project_requirements":satisfied("project_requirements"),
        "evidence_refs":[evidence],"instruction_coverage":contract["project_instruction_refs"],
        "all_applicable_project_requirements_assessed":true,"additional_requirements":[]});
    verdict
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled review batch and Triage commands"
)]
async fn frozen_review_batch_claims_only_the_original_members() {
    let baseline = crate::assembly::reference::fixture("3D", REVIEW);
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut caps = CAPS.to_vec();
    caps.extend(["batch_prepare", "batch_claim", "batch_review_record"]);
    let (key, machine) = server.machine(&caps).await;
    let mut binding_lead = binding("worker", "frozen-batch-lead", &caps);
    binding_lead.roles.insert("orchestrator".into());
    let lead = server.enroll(&machine, &key, &binding_lead).await;
    let reviewer = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "frozen-batch-reviewer", &caps),
        )
        .await;
    let triage = data(
        worker_intent(
            &server,
            &lead,
            "triage_orchestrate",
            &json!({
                "action":"start","name":"Frozen assembly batch",
            }),
        )
        .await,
        "start batch Triage",
    )
    .await;
    let triage_id = triage["id"].as_str().unwrap();

    let mut tickets = Vec::new();
    let mut selections = Vec::new();
    for title in [
        "First frozen member",
        "Second frozen member",
        "Later live member",
    ] {
        let ticket = queued_ticket(&server, title).await;
        let attempt = data(
            worker_intent(&server, &lead, "work_claim", &claim_args(&ticket, 1)).await,
            "claim a ticket for review",
        )
        .await;
        let mut submit = claim_authority(&attempt);
        submit["acceptance_revision"] = json!(1);
        submit["evidence_manifest"] = json!({"kind":"decision","decision":{"text":title}});
        data(
            worker_intent(&server, &lead, "work_submit", &submit).await,
            "submit a ticket for review",
        )
        .await;
        assert_eq!(
            membership(&server, &ticket).await.as_deref(),
            Some(triage_id)
        );
        tickets.push(ticket);
    }
    let [first, second, late] = &tickets[..] else {
        unreachable!()
    };
    let edit = async |members: &[(&str, &str)]| {
        let revision: i64 = sqlx::query_scalar(
            "SELECT revision::bigint FROM checklist.triages
            WHERE project_id=$1 AND id=$2",
        )
        .bind(PROJECT)
        .bind(triage_id)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        let mut changes = Vec::new();
        for (ticket, action) in members {
            changes.push(json!({"task_id":ticket,"action":action,
                "expected_task_revision":ticket_revision(&server, ticket).await}));
        }
        data(
            worker_intent(
                &server,
                &lead,
                "group_membership",
                &json!({
                    "triage_id":triage_id,"expected_revision":revision,"changes":changes,
                }),
            )
            .await,
            "update live membership",
        )
        .await
    };
    let members = edit(&[(late, "remove")]).await;
    for ticket in [first, second] {
        selections.push(sqlx::query_scalar::<_, Value>("SELECT jsonb_build_object(
            'task_id',t.id,'expected_revision',t.revision,'review_request_id',q.id,
            'target_manifest_id',q.manifest_id,'gate',q.gate) FROM checklist.tickets t
            JOIN checklist.review_requests q ON q.project_id=t.project_id AND q.task_id=t.id
              AND q.manifest_id=t.current_manifest_id WHERE t.project_id=$1 AND t.id=$2 AND q.gate='review'")
            .bind(PROJECT).bind(ticket).fetch_one(&server.db.pool).await.unwrap());
    }
    let batch = data(
        worker_intent(
            &server,
            &reviewer,
            "batch_prepare",
            &json!({
                "triage_id":triage_id,"expected_revision":members["revision"],"phase":"review",
                "tasks":selections,
            }),
        )
        .await,
        "freeze the original review member set",
    )
    .await;
    edit(&[(second, "remove"), (late, "add")]).await;
    let args = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],
        "policy_revision":batch["policy_revision"]});
    let denied = worker_intent(&server, &lead, "batch_claim", &args).await;
    assert_eq!(denied.status(), StatusCode::FORBIDDEN);
    let admission = server.mint(&reviewer).await;
    let claim = || send(server.command("batch_claim", Some(PROJECT), &args, &reviewer, &admission));
    let dispatched = data(claim().await, "claim the frozen review batch").await;
    let replayed = data(claim().await, "replay the original batch admission").await;
    for original in dispatched["claims"].as_array().unwrap() {
        let renewed = replayed["claims"]
            .as_array()
            .unwrap()
            .iter()
            .find(|attempt| attempt["id"] == original["id"])
            .unwrap();
        assert_eq!(renewed["task_id"], original["task_id"]);
        assert!(renewed["claim_token"].is_string());
        assert_ne!(renewed["claim_token"], original["claim_token"]);
    }
    let mut claimed: Vec<_> = dispatched["claims"]
        .as_array()
        .unwrap()
        .iter()
        .map(|claim| claim["task_id"].as_str().unwrap())
        .collect();
    claimed.sort_unstable();
    let mut expected = [first.as_str(), second.as_str()];
    expected.sort_unstable();
    assert_eq!(claimed, expected);
    let active_attempt: Option<String> = sqlx::query_scalar(
        "SELECT active_attempt_id::text FROM checklist.tickets
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(late)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert!(active_attempt.is_none());

    let member = |rows: &Value, ticket: &str| {
        rows.as_array()
            .unwrap()
            .iter()
            .find(|row| row["task_id"] == ticket)
            .unwrap()
            .clone()
    };
    let first_claim = member(&replayed["claims"], first);
    let second_claim = member(&replayed["claims"], second);
    let first_frozen = member(&batch["members"], first);
    let second_frozen = member(&batch["members"], second);
    let pass = independent_pass_input(
        &server,
        &reviewer,
        first,
        first_frozen["review_request_id"].as_str().unwrap(),
        first_frozen["target_manifest_id"].as_str().unwrap(),
        &first_claim,
    )
    .await;
    let mut reject = claim_authority(&second_claim);
    reject["review_request_id"] = second_frozen["review_request_id"].clone();
    reject["target_manifest_id"] = second_frozen["target_manifest_id"].clone();
    reject["gate"] = json!("review");
    reject["checks"] = json!([]);
    reject["verdict"] = json!("reject");
    let verdicts = json!({"batch_id":batch["id"],"expected_revision":batch["revision"],
        "members":[pass,reject]});
    let mut blocker = server.db.pool.begin().await.unwrap();
    sqlx::query("SELECT id FROM checklist.attempts WHERE project_id=$1 AND id=$2 FOR UPDATE")
        .bind(PROJECT)
        .bind(second_claim["id"].as_str().unwrap())
        .execute(&mut *blocker)
        .await
        .unwrap();
    let admission = server.mint(&reviewer).await;
    let publish = || {
        send(server.command(
            "batch_review_record",
            Some(PROJECT),
            &verdicts,
            &reviewer,
            &admission,
        ))
    };
    let (code, retry) = wire(publish().await).await;
    assert_eq!(code, StatusCode::CONFLICT);
    assert_eq!(retry["error"]["code"], "BATCH_REVIEW_RETRY");
    assert_eq!(retry["command_outcome"], "not_committed");
    assert!(retry["operation_id"].is_string());
    assert_eq!(status(&server, first).await, "review");
    assert_eq!(status(&server, second).await, "review");
    blocker.rollback().await.unwrap();
    let (code, published) = wire(publish().await).await;
    assert_eq!(code, StatusCode::OK, "{published}");
    assert_eq!(published["command_id"], retry["command_id"]);
    assert_eq!(published["operation_id"], retry["operation_id"]);
    assert_eq!(
        status(&server, first).await,
        baseline["batches"]["passing_status"]
    );
    assert_eq!(
        status(&server, second).await,
        baseline["batches"]["failed_status"]
    );
    assert_eq!(
        status(&server, late).await,
        baseline["batches"]["late_status"]
    );
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires broker re-enrollment and Triage authority hooks"
)]
async fn compatible_broker_reenrollment_requires_resume_and_changed_roles_fence_authority() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let expected: Value =
        crate::assembly::reference::fixture("3B", include_str!("../../fixtures/3B/scenarios.json"));
    let (key, machine) = server.machine(CAPS).await;
    let mut attested = binding("worker", "reenrolled-orchestration", CAPS);
    attested.roles.insert("orchestrator".into());
    let prior = server.enroll(&machine, &key, &attested).await;
    let group = data(
        worker_intent(
            &server,
            &prior,
            "triage_orchestrate",
            &json!({"action":"start","name":"Verified re-enrollment"}),
        )
        .await,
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
    assert_eq!(
        send(server.get(&endpoint, &prior)).await.status(),
        StatusCode::UNAUTHORIZED
    );
    let view = triage(&server, &endpoint, id).await;
    assert_eq!(view["orchestration_connection"], "recovery_required");
    let mut intent = json!({"triage_id":id,"expected_revision":view["revision"],
        "action":"checkpoint","reason":"Before the bound resume"});
    let (_, refused) =
        wire(worker_intent(&server, &new, "triage_orchestrate", &intent).await).await;
    assert_eq!(
        refused["error"]["code"],
        expected["orchestration"]["checkpoint_before_resume"]
    );
    intent["action"] = json!("resume");
    let resumed = data(
        worker_intent(&server, &new, "triage_orchestrate", &intent).await,
        "resume the compatible Triage",
    )
    .await;
    assert_eq!(resumed["orchestration_connection"], "current");
    assert_eq!(
        resumed["orchestration"]["resumed_from_orchestration_id"],
        original
    );
    assert_ne!(resumed["orchestration"]["id"], original);

    attested.roles.remove("orchestrator");
    let restricted = server.enroll(&machine, &key, &attested).await;
    assert_eq!(restricted.issuer_id, prior.issuer_id);
    assert_ne!(restricted.issuer_generation, new.issuer_generation);
    let now = triage(&server, &endpoint, id).await;
    assert_eq!(now["orchestration"]["state"], "fenced");
    assert_eq!(now["archived"], true);
    intent["expected_revision"] = now["revision"].clone();
    let (_, refused) =
        wire(worker_intent(&server, &restricted, "triage_orchestrate", &intent).await).await;
    assert_eq!(refused["error"]["code"], "FORBIDDEN");
}

async fn triage(server: &Assembly, endpoint: &str, id: &str) -> Value {
    let (_, response) = json_response(
        server.get_query(
            endpoint,
            &server.db.owner,
            &[("triage_id", id), ("include_archived", "true")],
        ),
        StatusCode::OK,
    )
    .await;
    let data = &response["data"];
    data["groups"]
        .as_array()
        .and_then(|items| items.iter().find(|item| item["id"] == id))
        .unwrap_or(data)
        .clone()
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires current broker generation and assembled recovery routes"
)]
async fn fenced_claim_cannot_checkpoint_or_recover_without_current_evidence() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let caps = [CAPS, &["work_recover"]].concat();
    let (key, machine) = server.machine(&caps).await;
    let identity = binding("worker", "recover-exact-generation", &caps);
    let actor = server.enroll(&machine, &key, &identity).await;
    let ticket = queued_ticket(&server, "Generation-fenced claim").await;
    let attempt = data(
        worker_intent(&server, &actor, "work_claim", &claim_args(&ticket, 1)).await,
        "active work before re-enrollment",
    )
    .await;
    let renewed = server.enroll(&machine, &key, &identity).await;
    let baseline: Value = crate::assembly::reference::fixture("3C", AUTHORITY);
    assert_eq!(renewed.issuer_id, actor.issuer_id);
    assert_ne!(renewed.issuer_generation, actor.issuer_generation);
    let mut checkpoint = claim_authority(&attempt);
    checkpoint["progress"] = json!("Stale generation must not checkpoint");
    let (_, refused) =
        wire(worker_intent(&server, &renewed, "work_checkpoint", &checkpoint).await).await;
    assert_eq!(
        refused["error"]["code"],
        baseline["recovery"]["stale_generation"]
    );

    let revision = ticket_revision(&server, &ticket).await;
    let response = server.owner_command("work_recover", Some(PROJECT), &json!({
        "task_id":ticket,"attempt_id":attempt["id"],"expected_revision":revision,
        "reason":"Recovery needs exact protected evidence","action":"confirm_stopped_revoke",
    })).await;
    let (_, refused) = wire(response).await;
    assert_eq!(refused["error"]["code"], baseline["recovery"]["no_stop"]);
    assert_eq!(ticket_revision(&server, &ticket).await, revision);
    let state: String = sqlx::query_scalar(
        "SELECT state FROM checklist.attempts
        WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(attempt["id"].as_str().unwrap())
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(state, "active");
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the signed owner review hook with an inspected attachment"
)]
async fn signed_owner_approval_and_decline_bind_exact_managed_target_bytes() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let mut caps = CAPS.to_vec();
    caps.push("human_request_create");
    let (key, machine) = server.machine(&caps).await;
    let author = server
        .enroll(
            &machine,
            &key,
            &binding("worker", "owner-gate-author", &caps),
        )
        .await;
    let reviewer = server
        .enroll(
            &machine,
            &key,
            &binding("reviewer", "owner-gate-reviewer", CAPS),
        )
        .await;
    sqlx::query(
        "UPDATE checklist.projects SET details=jsonb_set(details, '{policy}', $2)
        WHERE id=$1",
    )
    .bind(PROJECT)
    .bind(json!({"required_gates":["review","human_approval"]}))
    .execute(&server.db.pool)
    .await
    .unwrap();

    for decision in ["approved", "declined"] {
        let ticket = queued_ticket(&server, "Owner verifies exact attachment").await;
        let bytes = format!("Exact candidate content for {decision}");
        let upload = super::storage::upload(
            &server,
            Some(&ticket),
            "candidate.txt",
            "attachment",
            bytes.as_bytes(),
        )
        .await;
        let artifact = upload["object_series_id"]
            .as_str()
            .expect("candidate attachment");
        let digest = checklist_domain::identity::Digest::hash(bytes.as_bytes()).to_string();
        let owner = &server.db.owner;
        let lease = data(
            server
                .owner_command(
                    "attachment_read",
                    Some(PROJECT),
                    &json!({
                        "attachment_id":artifact,"representation":"original",
                    }),
                )
                .await,
            "inspect exact candidate bytes",
        )
        .await;
        let read = send(server.transfer(reqwest::Method::GET, &lease["transfer"])).await;
        assert!(read.status().is_success());
        assert_eq!(read.bytes().await.unwrap().as_ref(), bytes.as_bytes());

        let attempt = data(
            worker_intent(&server, &author, "work_claim", &claim_args(&ticket, 1)).await,
            "claim approval ticket",
        )
        .await;
        let mut submit = claim_authority(&attempt);
        submit["acceptance_revision"] = json!(1);
        submit["evidence_manifest"] = json!({"kind":"artifact","artifact_refs":[{
            "artifact_id":artifact,"sha256":digest,
        }]});
        let submission = data(
            worker_intent(&server, &author, "work_submit", &submit).await,
            "submit exact owner target",
        )
        .await;
        let first_gate = record_independent_pass(&server, &reviewer, &ticket, &submission).await;
        assert_eq!(first_gate["completion"]["completed"], false);
        assert_eq!(
            first_gate["completion"]["waiting_for"],
            "DEPENDENCY_UNSATISFIED"
        );
        assert_eq!(status(&server, &ticket).await, "review");
        let manifest = submission["manifest_id"].as_str().expect("pinned manifest");
        let human_gate: String = sqlx::query_scalar(
            "SELECT id::text FROM checklist.review_requests
            WHERE project_id=$1 AND task_id=$2 AND manifest_id=$3 AND gate='human_approval'",
        )
        .bind(PROJECT)
        .bind(&ticket)
        .bind(manifest)
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        let request = data(worker_intent(&server, &author, "human_request_create", &json!({
            "task_id":ticket,"title":format!("Inspect candidate {artifact}"),"blocking":true,
            "target_attachment_id":artifact,"target_manifest_id":manifest,"review_request_id":human_gate,
            "questions":[{"id":"approve","type":"approval","prompt":format!("Approve the exact original of {artifact}?")}],
        })).await, "request signed approval for the exact artifact").await;
        let review = || {
            server.get_query(
                "/v1/queries/review_context",
                &server.db.owner,
                &[
                    ("project_id", PROJECT),
                    ("review_request_id", human_gate.as_str()),
                ],
            )
        };
        let (_, observed) = json_response(review(), StatusCode::OK).await;
        let (_, unchanged) = json_response(review(), StatusCode::OK).await;
        assert_eq!(observed["data"]["target_manifest"]["id"], manifest);
        assert!(observed["data"]["direction_cursor"].is_string());
        assert_eq!(
            observed["data"]["direction_cursor"],
            unchanged["data"]["direction_cursor"]
        );
        let answer = json!({"request_id":request["id"],"expected_revision":request["revision"],
            "response":"answered","target_sha256":digest,
            "answers":[{"question_id":"approve","result":decision}]});
        let mut wrong = answer.clone();
        wrong["target_sha256"] = json!("0".repeat(64));
        let (denial, refusal) = wire(
            server
                .owner_command("human_request_answer", Some(PROJECT), &wrong)
                .await,
        )
        .await;
        assert_eq!(denial, StatusCode::CONFLICT);
        assert_eq!(refusal["error"]["code"], "TARGET_CHANGED");
        assert_eq!(status(&server, &ticket).await, "review");

        let outcome = data(
            server
                .owner_command("human_request_answer", Some(PROJECT), &answer)
                .await,
            "publish signed exact owner verdict and notice",
        )
        .await;
        let proof = &outcome["responses"][0];
        assert_eq!(proof["origin"], "human_ui");
        assert_eq!(proof["target_sha256"], digest);
        assert_eq!(proof["answers"][0]["result"], decision);
        let receipts: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM checklist.request_responses
            WHERE project_id=$1 AND request_id=$2 AND proof_id IS NOT NULL",
        )
        .bind(PROJECT)
        .bind(request["id"].as_str().unwrap())
        .fetch_one(&server.db.pool)
        .await
        .unwrap();
        assert_eq!(receipts, 1);
        let status = status(&server, &ticket).await;
        if decision == "approved" {
            assert_eq!(status, "done");
        } else {
            assert_ne!(status, "done");
        }
        let owner_read = format!(
            "/v1/projects/{PROJECT}/requests/{}",
            request["id"].as_str().unwrap()
        );
        json_response(server.get(&owner_read, owner), StatusCode::OK).await;
    }
}
