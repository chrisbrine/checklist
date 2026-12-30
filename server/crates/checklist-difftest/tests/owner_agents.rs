//! Owner Agents surface against real authority and disposable PostgreSQL.

#[path = "owner_agents/fixture.rs"]
mod fixture;
pub use checklist_difftest_support::identity as identity_fixture;

use fixture::{Fixture, OTHER_PROJECT, OWNER_ID, PROJECT, TASK};
use reqwest::StatusCode;
use serde_json::{Value, json};

#[checklist_test_pg::pg_test]
async fn invalid_retained_copies_cannot_create_a_roster_link() {
    let f = Fixture::new().await;
    seed_and_check_invalid_copies(&f).await;
    check_invalid_copies_absent_from_roster(&f).await;
}

async fn seed_and_check_invalid_copies(f: &Fixture) {
    for (recipient, invalid_message) in [("invalid-message", true), ("invalid-copy", false)] {
        sqlx::query(
            "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                     VALUES($1,1,'claude',1,'ended')",
        )
        .bind(recipient)
        .execute(&f.identity.pool)
        .await
        .unwrap();
        f.message(PROJECT, recipient, (None, "note"), "Synthetic retained row", json!({"canonical_record_invalid":invalid_message})).await;
        f.delivery(PROJECT, recipient, recipient, (recipient, 1), "queued").await;
        if !invalid_message {
            sqlx::query(
                "UPDATE checklist.deliveries SET details='{\"canonical_record_invalid\":true}'
                         WHERE project_id=$1 AND id=$2",
            )
            .bind(PROJECT)
            .bind(recipient)
            .execute(&f.identity.pool)
            .await
            .unwrap();
        }
        fixture::error(
            f.owner(
                &["v1", "agents", recipient, "received"],
                &[("project_id", PROJECT)],
            )
            .send()
            .await
            .unwrap(),
            StatusCode::NOT_FOUND,
            "NOT_FOUND",
        )
        .await;
    }
}

async fn check_invalid_copies_absent_from_roster(f: &Fixture) {
    let machines = fixture::data(
        f.owner(&["v1", "agents"], &[("project_id", PROJECT)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(
        machines["items"]
            .as_array()
            .unwrap()
            .iter()
            .all(|m| m["machine_id"] != "unknown")
    );
    let unknown = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[
                ("project_id", PROJECT),
                ("machine_id", "unknown"),
                ("include_ended", "true"),
            ],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(unknown["items"], json!([]));
}

#[checklist_test_pg::pg_test]
async fn received_shows_native_status_on_the_same_copy_until_exact_acknowledgment() {
    let f = Fixture::new().await;
    let (machine, agent, target) = f.claude_desktop().await;
    let note = send_claude_note(&f, &target.session_id).await;
    let copy = check_claude_statuses(&f, &target, &machine.access_token, &note).await;
    acknowledge_claude_note(&f, &agent.access_token, &copy).await;
    let row = claude_received_row(&f, &target.session_id, &copy).await;
    assert_eq!(row["receipt"]["state"], "acknowledged");
    assert_eq!(row["received"], true);
}

async fn send_claude_note(f: &Fixture, session: &str) -> Value {
    use checklist_api::communication::{decode_command_args, owner_write_composed};
    use checklist_store_admission::{ReceiptBody, ReceiptOutcome, Terminal};
    let service = &f.identity.service;
    let args = decode_command_args(
        "message_send",
        &serde_json::to_vec(&json!({
            "task_id":TASK,"body":"Synthetic note for Claude", "kind":"note", "expects_reply":true,
            "recipient":{"kind":"session","session_id":session},"expected_recipient_generation":"1"
        }))
        .unwrap(),
    )
    .unwrap();
    let signed = identity_fixture::sign_command(
        &f.identity,
        "message_send",
        Some(PROJECT),
        args.normalized(),
    )
    .await;
    let receipt = owner_write_composed(
        service,
        &f.identity.owner.access_token,
        Some(PROJECT),
        &args,
        signed.mutation(),
        None,
    )
    .await
    .unwrap();
    let ReceiptOutcome::Terminal(Terminal::Success(ReceiptBody::Inline(note))) = receipt.outcome
    else {
        panic!("expected the signed note to succeed");
    };
    note
}

async fn check_claude_statuses(
    f: &Fixture,
    target: &checklist_store_native_service::desktop_observations::Target,
    access: &str,
    note: &Value,
) -> Value {
    let service = &f.identity.service;
    let (copy, intent) = admit_claude_delivery(f, target, access, note).await;
    let received = || claude_received_row(f, &target.session_id, &copy);
    assert_eq!(received().await["receipt"]["state"], "relayed");
    for status in ["held", "refused", "expired"] {
        service
            .desktop_observation(
                access,
                target,
                serde_json::from_value(json!({
                    "kind":"claude_status","delivery_id":copy,"intent":intent,
                    "original_message_id":note["id"],"status":status
                }))
                .unwrap(),
            )
            .await
            .unwrap();
        let row = received().await;
        assert_eq!(row["receipt"]["state"], status);
        assert_eq!(row["receipt"]["transport_outcome"], "delivered");
        let stored_time: String = sqlx::query_scalar("SELECT to_jsonb(updated_at)#>>'{}' FROM checklist.deliveries WHERE project_id=$1 AND id=$2")
            .bind(PROJECT).bind(copy.as_str().unwrap()).fetch_one(&f.identity.pool).await.unwrap();
        assert_eq!(row["receipt"]["updated_at"], stored_time);
        assert_eq!(row["received"], false);
    }
    copy
}

async fn admit_claude_delivery(
    f: &Fixture,
    target: &checklist_store_native_service::desktop_observations::Target,
    access: &str,
    note: &Value,
) -> (Value, Value) {
    let service = &f.identity.service;
    let deserialize = |value: Value| serde_json::from_value(value).unwrap();
    let job = service
        .desktop_lease(access, target, deserialize(json!({"action":"claim"})))
        .await
        .unwrap();
    let copy = &job["delivery_id"];
    assert_eq!(*copy, note["deliveries"][0]["id"]);
    let admitted = service
        .desktop_lease(
            access,
            target,
            deserialize(json!({
                "action":"admit","delivery_id":copy,"lease":job["lease"]
            })),
        )
        .await
        .unwrap();
    let intent = &admitted["intent"];
    service
        .desktop_result(
            access,
            target,
            copy.as_str().unwrap().parse().unwrap(),
            &serde_json::from_value(json!({
                "lease":job["lease"],"intent":intent,"result":{"kind":"transport_written"}
            }))
            .unwrap(),
        )
        .await
        .unwrap();
    (copy.clone(), intent.clone())
}

async fn claude_received_row(f: &Fixture, session: &str, copy: &Value) -> Value {
    let page = fixture::data(
        f.owner(
            &["v1", "agents", session, "received"],
            &[("project_id", PROJECT)],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(page["items"].as_array().unwrap().len(), 1);
    assert_eq!(page["items"][0]["receipt"]["delivery_id"], *copy);
    page["items"][0].clone()
}

async fn acknowledge_claude_note(f: &Fixture, access: &str, copy: &Value) {
    use checklist_api::communication::{decode_command_args, worker_write_composed};
    use checklist_store_admission::{ReceiptOutcome, Terminal};
    use checklist_store_runtime::identity::Mutation;

    let service = &f.identity.service;
    let args = decode_command_args(
        "message_ack",
        &serde_json::to_vec(&json!({"delivery_id":copy})).unwrap(),
    )
    .unwrap();
    let admission = service
        .mint(access, checklist_domain::identity::Audience::Agent)
        .await
        .unwrap();
    let acknowledged = worker_write_composed(
        service,
        access,
        PROJECT,
        &args,
        Mutation {
            command_id: &admission.command_id.to_string(),
            admission: Some(admission.proof()),
            signature: None,
        },
        None,
    )
    .await
    .unwrap();
    assert!(
        matches!(
            acknowledged.outcome,
            ReceiptOutcome::Terminal(Terminal::Success(_))
        ),
        "exact acknowledgment receipt: {:?}",
        acknowledged.outcome
    );
}

#[checklist_test_pg::pg_test]
async fn roster_pages_only_covered_machine_and_session_links() {
    let f = Fixture::new().await;
    f.unlinked_machine().await;
    f.retained_session().await;
    sqlx::query(
        "INSERT INTO checklist.sessions(id,revision,provider,authorization_generation,state)
                 VALUES('routing-only',1,'claude',4,'fenced')",
    )
    .execute(&f.identity.pool)
    .await
    .unwrap();
    f.message(PROJECT, "route-only", (None, "handoff"), "Retained routing", serde_json::json!({
        "delivery_omissions":[{"recipient_session_id":"routing-only","state":"not_delivered_binding_stale"}]
    })).await;
    check_machine_pages(&f).await;
    check_retained_session_links(&f).await;
    check_current_session_scope(&f).await;
}

async fn check_machine_pages(f: &Fixture) {
    let first = f
        .owner(&["v1", "agents"], &[("limit", "1")])
        .send()
        .await
        .unwrap();
    assert!(first.headers().contains_key("etag"));
    let first = fixture::data(first).await;
    assert_eq!(first["items"][0]["machine_id"], "machine-fixture");
    assert_eq!(first["has_more"], true);
    let second = next_machine_page(f, &first).await;
    assert_eq!(second["items"][0]["machine_id"], "unknown");
    assert!(second["items"][0]["last_verified_contact_at"].is_null());
    let third = next_machine_page(f, &second).await;
    assert_eq!(third["items"][0]["machine_id"], "unlinked");
    assert!(third["items"][0]["last_verified_contact_at"].is_string());
    assert_eq!(third["has_more"], false);
    check_machine_page_scope(f, &first).await;
}

async fn next_machine_page(f: &Fixture, previous: &Value) -> Value {
    fixture::data(
        f.owner(
            &["v1", "agents"],
            &[("limit", "1"), ("cursor", cursor(previous))],
        )
        .send()
        .await
        .unwrap(),
    )
    .await
}

async fn check_machine_page_scope(f: &Fixture, first: &Value) {
    let other = fixture::data(
        f.owner(&["v1", "agents"], &[("project_id", OTHER_PROJECT)])
            .send()
            .await
            .unwrap(),
    )
    .await;
    assert!(other["items"].as_array().unwrap().is_empty());
    let rejected = f
        .owner(
            &["v1", "agents"],
            &[
                ("project_id", PROJECT),
                ("limit", "1"),
                ("cursor", cursor(first)),
            ],
        )
        .send()
        .await
        .unwrap();
    fixture::error(rejected, StatusCode::CONFLICT, "CURSOR_RESET").await;
}

async fn check_retained_session_links(f: &Fixture) {
    let unknown = [
        ("project_id", PROJECT),
        ("machine_id", "unknown"),
        ("include_ended", "true"),
    ];
    let retained = fixture::data(f.owner(&["v1", "agents"], &unknown).send().await.unwrap()).await;
    assert_eq!(retained["items"][0]["session_id"], "retained");
    assert!(retained["items"][0]["machine_id"].is_null());
    assert_eq!(retained["items"][0]["observation_state"], "unknown");
    assert_eq!(retained["items"][1]["session_id"], "routing-only");
    let receipts = fixture::data(
        f.owner(
            &["v1", "agents", "routing-only", "received"],
            &[("project_id", PROJECT)],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    assert_eq!(receipts["items"][0]["message_id"], "route-only");
    assert!(receipts["items"][0]["receipt"]["recipient_generation"].is_null());
    assert!(
        fixture::data(
            f.owner(&["v1", "agents"], &unknown[..2])
                .send()
                .await
                .unwrap()
        )
        .await["items"]
            .as_array()
            .unwrap()
            .is_empty()
    );
}

async fn check_current_session_scope(f: &Fixture) {
    sqlx::query("UPDATE checklist.sessions SET last_seen='2001-01-01T00:00:00Z' WHERE id=$1")
        .bind(f.session())
        .execute(&f.identity.pool)
        .await
        .unwrap();
    let sessions = fixture::data(
        f.owner(
            &["v1", "agents"],
            &[("machine_id", "machine-fixture"), ("project_id", PROJECT)],
        )
        .send()
        .await
        .unwrap(),
    )
    .await;
    let quiet = sessions["items"]
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["session_id"] == f.session())
        .unwrap();
    assert_eq!(quiet["state"], "current");
    assert_eq!(quiet["observation_state"], "observed");
    assert!(
        quiet["last_observed_at"]
            .as_str()
            .unwrap()
            .starts_with("2001-01-01")
    );

    for token in [&f.machine.access_token, &f.agents[0].access_token] {
        for path in [
            &["v1", "agents"][..],
            &["v1", "agents", f.session(), "received"],
        ] {
            let response = f.get(token, path, &[]).send().await.unwrap();
            fixture::error(response, StatusCode::FORBIDDEN, "FORBIDDEN").await;
        }
    }
    let wrong_limit = f
        .owner(&["v1", "agents"], &[("limit", "51")])
        .send()
        .await
        .unwrap();
    fixture::error(wrong_limit, StatusCode::BAD_REQUEST, "INVALID_INPUT").await;
}

#[path = "owner_agents/received.rs"]
mod received;

#[checklist_test_pg::pg_test]
async fn received_preserves_exact_copies_history_and_plain_text() {
    received::received_preserves_exact_copies_history_and_plain_text().await;
}

#[checklist_test_pg::pg_test]
async fn byte_budget_and_bytewise_ids_use_stable_continuations() {
    received::byte_budget_and_bytewise_ids_use_stable_continuations().await;
}

fn cursor(value: &Value) -> &str {
    value["next_cursor"].as_str().unwrap()
}

#[path = "owner_agents/delivery.rs"]
mod delivery;

#[checklist_test_pg::pg_test]
async fn signed_notes_recover_one_receipt_and_exact_ack_invalidates_on_live_and_replay() {
    delivery::signed_notes_recover_one_receipt_and_exact_ack_invalidates_on_live_and_replay().await;
}

#[checklist_test_pg::pg_test]
async fn one_row_continuations_seek_over_retained_history() {
    delivery::one_row_continuations_seek_over_retained_history().await;
}

#[path = "owner_agent_roster/mod.rs"]
mod suite_owner_agent_roster;
#[path = "provider_operability/mod.rs"]
mod suite_provider_operability;
