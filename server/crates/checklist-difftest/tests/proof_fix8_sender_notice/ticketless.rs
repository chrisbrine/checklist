//! An agent note with no ticket wakes its target only when the sender named
//! that exact session as the recipient (a direct message).
use super::support::{Case, Endpoint, string};
use crate::suite_proof_fix8_sender_notice::fixtures::PROJECT;
use checklist_store_native_service::desktop_observations::DesktopProvider;
use serde_json::{Value, json};

fn direct(to: &Endpoint) -> Value {
    json!({"body":"Synthetic direct note","recipient":{"kind":"session","session_id":to.target.session_id}})
}

async fn head(case: &Case, endpoint: &Endpoint) -> i64 {
    let service = &case.fixture.service;
    let (_, page) = service
        .delivery_hint_page(&endpoint.machine.access_token, None)
        .await
        .unwrap();
    page.checkpoint
}

/// Every message hinted to the machine of `endpoint` after event `before`.
async fn hinted(case: &Case, endpoint: &Endpoint, before: i64) -> Vec<String> {
    let service = &case.fixture.service;
    let access = &endpoint.machine.access_token;
    let (scope, _) = service.delivery_hint_page(access, None).await.unwrap();
    let (mut after, mut messages) = (before, Vec::new());
    loop {
        let (_, page) = service
            .delivery_hint_page(access, Some((&scope, after)))
            .await
            .unwrap();
        messages.extend(page.hints.into_iter().map(|(_, hint)| hint.message_id));
        if !page.more {
            return messages;
        }
        after = page.checkpoint;
    }
}

async fn role(case: &Case, note: &Value) -> String {
    sqlx::query_scalar(
        "SELECT recipient_role FROM checklist.deliveries WHERE project_id=$1 AND message_id=$2",
    )
    .bind(PROJECT)
    .bind(string(&note["id"]))
    .fetch_one(&case.fixture.pool)
    .await
    .unwrap()
}

#[checklist_test_pg::pg_test]
async fn ticketless_direct_agent_note_wakes_the_recipient() {
    for provider in [DesktopProvider::Claude, DesktopProvider::Codex] {
        let case = Case::new(provider, DesktopProvider::Claude).await;
        let before = head(&case, &case.recipient).await;
        let note = case.send_as(&case.sender, &direct(&case.recipient)).await;
        assert!(note["task_id"].is_null());
        assert_eq!(role(&case, &note).await, "recipient");
        assert_eq!(
            hinted(&case, &case.recipient, before).await,
            [string(&note["id"])]
        );
        assert_eq!(case.claim(&case.recipient).await["message_id"], note["id"]);
    }
}

#[checklist_test_pg::pg_test]
async fn ticketless_triage_note_to_its_orchestrator_stays_on_pickup() {
    let case = Case::claude().await;
    case.orchestrate_triage(&case.recipient).await;
    let before = head(&case, &case.recipient).await;
    let body = json!({"triage_id":"notice-triage","body":"Synthetic Triage note"});
    let note = case.send_as(&case.sender, &body).await;
    assert_eq!(role(&case, &note).await, "triage_orchestrator");
    assert!(hinted(&case, &case.recipient, before).await.is_empty());
    assert!(case.claim(&case.recipient).await.is_null());
}

#[checklist_test_pg::pg_test]
async fn ticketless_reply_and_old_direct_note_do_not_wake() {
    let case = Case::claude().await;
    let mut ask = direct(&case.recipient);
    ask["expects_reply"] = json!(true);
    let original = case.send_as(&case.sender, &ask).await;
    let before = head(&case, &case.sender).await;
    let mut answer = direct(&case.sender);
    answer["reply_to"] = original["id"].clone();
    let reply = case.send_as(&case.recipient, &answer).await;
    assert_eq!(reply["reply_to"], original["id"]);
    assert_eq!(role(&case, &reply).await, "recipient");
    assert!(hinted(&case, &case.sender, before).await.is_empty());

    let before = head(&case, &case.recipient).await;
    let old = case.send_as(&case.sender, &direct(&case.recipient)).await;
    sqlx::query(
        "UPDATE checklist.messages SET created_at=created_at-interval '2 hours'
         WHERE project_id=$1 AND id::text=$2",
    )
    .bind(PROJECT)
    .bind(string(&old["id"]))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    assert!(hinted(&case, &case.recipient, before).await.is_empty());
}

async fn report_inactive(case: &Case, note: &Value) {
    case.fixture
        .service
        .inactive_delivery_hint(
            &case.recipient.machine.access_token,
            case.recipient.target.session_id.parse().unwrap(),
            string(&note["id"]).parse().unwrap(),
        )
        .await
        .unwrap();
}

#[checklist_test_pg::pg_test]
async fn inactive_ticketless_direct_note_notifies_its_sender() {
    let case = Case::claude().await;
    let note = case.send_as(&case.sender, &direct(&case.recipient)).await;
    report_inactive(&case, &note).await;
    case.exact_notice(&note["id"]).await;
}

#[checklist_test_pg::pg_test]
async fn inactive_triage_note_gives_no_sender_notice() {
    let case = Case::claude().await;
    case.orchestrate_triage(&case.recipient).await;
    let body = json!({"triage_id":"notice-triage","body":"Synthetic Triage note"});
    let note = case.send_as(&case.sender, &body).await;
    report_inactive(&case, &note).await;
    assert_eq!(case.notice_count().await, 0);
}

#[checklist_test_pg::pg_test]
async fn inactive_note_on_a_trashed_ticket_gives_no_sender_notice() {
    let case = Case::claude().await;
    let note = case.send(Some(&case.recipient)).await;
    let trashed = sqlx::query(
        "UPDATE checklist.tickets SET trashed=true
         WHERE project_id=$1 AND id=(SELECT task_id FROM checklist.messages WHERE project_id=$1 AND id::text=$2)",
    )
    .bind(PROJECT)
    .bind(string(&note["id"]))
    .execute(&case.fixture.pool)
    .await
    .unwrap();
    assert_eq!(trashed.rows_affected(), 1);
    report_inactive(&case, &note).await;
    assert_eq!(case.notice_count().await, 0);
}
