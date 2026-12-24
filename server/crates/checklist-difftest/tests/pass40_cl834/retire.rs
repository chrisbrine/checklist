use super::fixture::{World, retire_and_commit};
use super::identity_fixture::PROJECT;
use checklist_store_core::Lane;
use checklist_store_events::{EventDraft, finish_transaction};
use checklist_store_runtime::production::HealthNotes;
use serde_json::json;
use uuid::Uuid;

pub(super) async fn run() {
    let w = World::new().await;
    seed_custom_statuses(&w).await;
    assert_eq!(
        w.f.store
            .observe_due_health(HealthNotes::Withheld)
            .await
            .unwrap(),
        []
    );
    assert!(!w.ticket_state(PROJECT, "queued-stay").await.1);
    assert!(!w.ticket_state(PROJECT, "queued-to-active").await.1);
    verify_retire_active_and_queued(&w).await;
    verify_status_remapped_queued_to_active(&w).await;
}

async fn seed_custom_statuses(w: &World) {
    sqlx::query(
        "INSERT INTO checklist.statuses(project_id,id,revision,name,category,sort_order)
         VALUES($1,'custom-active',1,'Old Active','active',10),
               ($1,'custom-queued',1,'Old Queued','queued',11)",
    )
    .bind(PROJECT)
    .execute(&w.f.pool)
    .await
    .unwrap();
    sqlx::query(
        "INSERT INTO checklist.tickets(project_id,id,key,revision,epic_id,status_id,title,
            readiness,created_at,health_due_at)
         VALUES($1,'active-remap','ID-AR',1,'epic','custom-active','AR','ready',
                clock_timestamp()-interval '2 hours',NULL),
               ($1,'queued-stay','ID-QS',1,'epic','custom-queued','QS','ready',
                clock_timestamp()-interval '2 hours',clock_timestamp()-interval '1 hour'),
               ($1,'queued-to-active','ID-QA',1,'epic','queued','QA','ready',
                clock_timestamp()-interval '2 hours',clock_timestamp()-interval '1 hour')",
    )
    .bind(PROJECT)
    .execute(&w.f.pool)
    .await
    .unwrap();
}

async fn verify_retire_active_and_queued(w: &World) {
    let primary = w.primary();
    retire_and_commit(
        &primary,
        &w.issuer,
        "custom-active",
        "active",
        "active-remap",
    )
    .await;
    assert!(w.ticket_state(PROJECT, "active-remap").await.2);
    assert_eq!(
        w.f.store
            .observe_due_health(HealthNotes::Withheld)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        w.ticket_state(PROJECT, "active-remap").await.3["withheld"],
        true
    );

    retire_and_commit(
        &primary,
        &w.issuer,
        "custom-queued",
        "queued",
        "queued-stay",
    )
    .await;
    assert!(!w.ticket_state(PROJECT, "queued-stay").await.1);
}

async fn verify_status_remapped_queued_to_active(w: &World) {
    let primary = w.primary();
    let (mut tx, _) = primary.begin(Lane::Write).await.unwrap();
    sqlx::query(
        "UPDATE checklist.tickets SET status_id='active',revision=revision+1
         WHERE project_id=$1 AND id='queued-to-active'",
    )
    .bind(PROJECT)
    .execute(&mut *tx)
    .await
    .unwrap();
    let event = EventDraft {
        id: Uuid::new_v4(),
        project_id: Some(PROJECT.into()),
        entity_id: Some("queued-to-active".into()),
        actor: w.issuer.clone(),
        kind: "status_remapped".into(),
        entity_kind: Some("task".into()),
        entity_revision: Some(2),
        visibility: "project".into(),
        visibility_key: None,
        owner_proof_id: None,
        payload: json!({"from_status_id":"queued","to_status_id":"active"}),
    };
    finish_transaction(tx, vec![event], false).await.unwrap();
    assert!(w.ticket_state(PROJECT, "queued-to-active").await.2);
    assert_eq!(
        w.f.store
            .observe_due_health(HealthNotes::Withheld)
            .await
            .unwrap(),
        []
    );
    assert_eq!(
        w.ticket_state(PROJECT, "queued-to-active").await.3["withheld"],
        true
    );
}
