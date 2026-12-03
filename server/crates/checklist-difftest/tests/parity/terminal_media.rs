use super::linked_round::{command_data, linked_draft, owner, round_state};
use super::tickets::{queued_ticket, seed_project};
use crate::{
    assembly::{Assembly, binding, send},
    identity_fixture::{Key, PROJECT},
};
use checklist_store::identity::Credentials;
use serde_json::{Value, json};
use std::time::Duration;

mod pages;

const ROUTING: &[&str] = &["triage_orchestrate", "group_membership", "session_inbox"];

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled transition"
)]
async fn cancellation_routes_the_warning_before_the_ticket_leaves_triage() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    canceled_statuses(&server).await;
    let ticket = queued_ticket(&server, "Cancel with current orchestrator").await;
    let other = queued_ticket(&server, "Linked ticket without an orchestrator").await;
    let (key, machine) = server.machine(ROUTING).await;
    let (lead, triage) =
        orchestrate(&server, &machine, &key, &ticket, "current-orchestrator").await;
    let round = linked_draft(&server, &ticket).await;
    link_pending_item(&server, &round, &other).await;

    let first = owner(
        &server,
        "task_transition",
        json!({"task_id":ticket,"expected_revision":task_revision(&server, &ticket).await,"action":"cancel","reason":"Synthetic cancellation"}),
    )
    .await;
    assert_eq!(first["status_category"], "canceled");
    let body = "is canceled; change its ticket links";
    let routed = warning(&server, &ticket, body, Some((&lead, &triage))).await;
    let pickup = warning(&server, &other, body, None).await;
    let live_memberships: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id=$2 AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(live_memberships, 0);
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[routed,pickup]}),
            swift["canceled"]
        );
    }

    owner(
        &server,
        "task_transition",
        json!({"task_id":ticket,"expected_revision":first["revision"],"action":"cancel","reason":"Repeat the synthetic cancellation"}),
    )
    .await;
    assert_eq!(warning_count(&server, &ticket).await, 1);
    assert_eq!(warning_count(&server, &other).await, 1);
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled duplicate command"
)]
async fn supersession_marks_the_media_round_without_closing_it() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    let ticket = queued_ticket(&server, "Superseded media ticket").await;
    let target = queued_ticket(&server, "Canonical media ticket").await;
    let round = linked_draft(&server, &ticket).await;
    let result = owner(
        &server,
        "task_link",
        json!({"task_id":ticket,"expected_revision":1,"target_task_id":target,"relation":"duplicate_of"}),
    )
    .await;
    assert_eq!(result["task"]["disposition"], "superseded");
    let pickup = warning(
        &server,
        &ticket,
        "is superseded; change its ticket links",
        None,
    )
    .await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[pickup]}),
            swift["superseded"]
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled status remap worker"
)]
async fn terminal_status_remap_recovers_an_unreported_cancellation() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    canceled_statuses(&server).await;
    let ticket = queued_ticket(&server, "Canceled before terminal hooks existed").await;
    let round = linked_draft(&server, &ticket).await;
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='old-cancel' WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(&ticket)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let remapped = owner(
        &server,
        "status_retire",
        json!({"status_id":"old-cancel","expected_revision":1,"remap_target_status_id":"canceled","expected_task_revisions":{ticket.clone():1}}),
    )
    .await;
    assert_eq!(remapped["retired"], true);
    let pickup = warning(
        &server,
        &ticket,
        "is canceled; change its ticket links",
        None,
    )
    .await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[pickup]}),
            swift["historical-canceled"]
        );
    }
}

#[tokio::test]
#[cfg_attr(
    not(feature = "assembled-3i"),
    ignore = "requires the assembled status remap and delivery worker"
)]
async fn last_done_preserves_only_the_still_authorized_former_orchestrator() {
    let server = Assembly::start().await;
    seed_project(&server).await;
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ($1,'early-done',1,'Early Done','done',6),($1,'last-done',1,'Last Done','done',7)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
    let first = queued_ticket(&server, "Keeps its former orchestrator's grant").await;
    let stale = queued_ticket(&server, "Former orchestrator receives a newer grant").await;
    let last = queued_ticket(&server, "Last named ticket with no orchestrator").await;
    let round = linked_draft(&server, &first).await;
    link_pending_item(&server, &round, &stale).await;
    link_pending_item(&server, &round, &last).await;
    let (key, machine) = server.machine(ROUTING).await;
    let (first_lead, first_triage) =
        orchestrate(&server, &machine, &key, &first, "retained-exact").await;
    let (stale_lead, _) = orchestrate(&server, &machine, &key, &stale, "retained-stale").await;

    reconcile_former_orchestrators(&server, &first, &stale).await;
    retire_last_status(&server, &stale_lead.issuer_id, &last).await;
    let body = "has 2 undecided items; it stays open";
    let exact = warning(&server, &first, body, Some((&first_lead, &first_triage))).await;
    let stale = warning(&server, &stale, body, None).await;
    let last = warning(&server, &last, body, None).await;
    let state = round_state(&server, &round).await;
    assert_eq!(state, "draft");
    if let Some(swift) = crate::assembly::reference::paired("3Gc-terminal") {
        assert_eq!(
            json!({"round":state,"warnings":[exact,stale,last]}),
            swift["last-done"]
        );
    }
}

async fn reconcile_former_orchestrators(server: &Assembly, first: &str, stale: &str) {
    // Simulate already-Done tickets retained before the new hooks ran. A
    // signed same-category remap reconciles them through those real hooks.
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='early-done' WHERE project_id=$1 AND id IN ($2,$3)",
    )
    .bind(PROJECT)
    .bind(first)
    .bind(stale)
    .execute(&server.db.pool)
    .await
    .unwrap();
    owner(
        server,
        "status_retire",
        json!({"status_id":"early-done","expected_revision":1,"remap_target_status_id":"done",
             "expected_task_revisions":{first:task_revision(server,first).await,stale:task_revision(server,stale).await}}),
    )
    .await;
    assert_eq!(warning_count(server, first).await, 0);
    assert_eq!(warning_count(server, stale).await, 0);
    let current_routes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.triage_memberships
         WHERE project_id=$1 AND task_id IN ($2,$3) AND exited_at IS NULL",
    )
    .bind(PROJECT)
    .bind(first)
    .bind(stale)
    .fetch_one(&server.db.pool)
    .await
    .unwrap();
    assert_eq!(current_routes, 0);
}

async fn retire_last_status(server: &Assembly, stale_issuer: &str, last: &str) {
    sqlx::query("UPDATE checklist.project_grants SET generation=generation+1 WHERE project_id=$1 AND issuer_id=$2")
        .bind(PROJECT).bind(stale_issuer).execute(&server.db.pool).await.unwrap();
    sqlx::query("UPDATE checklist.tickets SET status_id='last-done' WHERE project_id=$1 AND id=$2")
        .bind(PROJECT)
        .bind(last)
        .execute(&server.db.pool)
        .await
        .unwrap();
    owner(
        server,
        "status_retire",
        json!({"status_id":"last-done","expected_revision":1,"remap_target_status_id":"done","expected_task_revisions":{last:1}}),
    )
    .await;
}

async fn link_pending_item(server: &Assembly, round: &Value, ticket: &str) {
    let item = owner(
        server,
        "media_item_create",
        json!({"round_id":round["id"],"title":"Pending item"}),
    )
    .await;
    owner(
        server,
        "media_item_link_task",
        json!({"round_id":round["id"],"item_id":item["id"],"expected_revision":item["revision"],"task_id":ticket}),
    )
    .await;
}

async fn canceled_statuses(server: &Assembly) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES ($1,'canceled',1,'Canceled','canceled',6),
                ($1,'old-cancel',1,'Former canceled status','canceled',7)",
    )
    .bind(PROJECT)
    .execute(&server.db.pool)
    .await
    .unwrap();
}

async fn orchestrate(
    server: &Assembly,
    machine: &Credentials,
    key: &Key,
    ticket: &str,
    conversation: &str,
) -> (Credentials, String) {
    let mut lead = binding("worker", conversation, ROUTING);
    lead.roles.insert("orchestrator".into());
    let lead = server.enroll(machine, key, &lead).await;
    let triage = worker(
        server,
        &lead,
        "triage_orchestrate",
        json!({"action":"start","name":"Terminal media Triage"}),
    )
    .await;
    worker(
        server,
        &lead,
        "group_membership",
        json!({"triage_id":triage["id"],"expected_revision":triage["revision"],
            "changes":[{"task_id":ticket,"expected_task_revision":1,"action":"add"}]}),
    )
    .await;
    (lead, triage["id"].as_str().unwrap().to_owned())
}

async fn worker(server: &Assembly, caller: &Credentials, method: &str, args: Value) -> Value {
    let admission = server.mint(caller).await;
    let reply = send(server.command(method, Some(PROJECT), &args, caller, &admission)).await;
    command_data(server, caller, method, reply).await
}

async fn task_revision(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT revision::bigint FROM checklist.tickets WHERE project_id=$1 AND id=$2",
    )
    .bind(PROJECT)
    .bind(ticket)
    .fetch_one(&server.db.pool)
    .await
    .unwrap()
}

async fn warning(
    server: &Assembly,
    ticket: &str,
    body_fragment: &str,
    expected: Option<(&Credentials, &str)>,
) -> Value {
    let rows: Vec<(String, String, bool, bool, i64)> =
        tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                let rows: Vec<_> = sqlx::query_as(
                    "SELECT m.id,m.body,m.pickup_pending,
                m.author='system' AND m.origin='system' AND m.kind='note'
                    AND COALESCE(m.audience='orchestrator',false) AND NOT m.requires_action,
                (SELECT count(*) FROM checklist.events e WHERE e.project_id=m.project_id
                   AND e.entity_id=m.id AND e.kind='message_saved' AND e.actor='system')
         FROM checklist.messages m WHERE m.project_id=$1 AND m.task_id=$2",
                )
                .bind(PROJECT)
                .bind(ticket)
                .fetch_all(&server.db.pool)
                .await
                .unwrap();
                if !rows.is_empty() {
                    break rows;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
        })
        .await
        .expect("registered worker dispatches the durable terminal warning");
    let [(id, body, pickup, ordinary_warning, saved_events)] = rows.as_slice() else {
        panic!("expected exactly one saved terminal warning for {ticket}");
    };
    assert!(body.contains(body_fragment));
    assert!(*ordinary_warning);
    assert_eq!(*saved_events, 1);
    assert_eq!(*pickup, expected.is_none());
    let recipients: Vec<_> = expected
        .iter()
        .map(|(lead, _)| (*lead, "triage_orchestrator"))
        .collect();
    super::delivery::assert_deliveries(server, id, "queued", &recipients).await;
    let routed: Vec<(Option<String>, i64)> = sqlx::query_as(
        "SELECT d.details->>'triage_id',
                (SELECT count(*) FROM checklist.events e WHERE e.project_id=d.project_id
                 AND e.entity_id=d.id AND e.kind='message_delivery_queued')
         FROM checklist.deliveries d WHERE d.project_id=$1 AND d.message_id=$2",
    )
    .bind(PROJECT)
    .bind(id)
    .fetch_all(&server.db.pool)
    .await
    .unwrap();
    let expected_routes: Vec<_> = expected
        .iter()
        .map(|(_, triage)| (Some((*triage).to_owned()), 1))
        .collect();
    assert_eq!(routed, expected_routes);
    json!({"notice":true,"system":ordinary_warning,"pickup":pickup,
           "roles":recipients.iter().map(|(_, role)| role).collect::<Vec<_>>()})
}

async fn warning_count(server: &Assembly, ticket: &str) -> i64 {
    sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id=$2
         AND author_kind='system' AND audience='orchestrator'",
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
    ignore = "requires the assembled terminal transition and restarted worker"
)]
async fn terminal_media_resumes_manifest_and_recipient_pages_with_frozen_links() {
    pages::run().await;
}
