use super::fixture::{World, seed_project};
use super::identity_fixture::PROJECT;
use checklist_store_activity::health::HealthObservation;
use checklist_store_activity_service::activity::try_observe_activity_health;
use checklist_store_core::lock_project_work;
use checklist_store_runtime::production::{Health, HealthNotes};
use std::time::{Duration, Instant};
use time::OffsetDateTime;

const PROJECT_B: &str = "project-cl834-second";

pub(super) async fn run() {
    let w = World::new().await;
    seed_second_project(&w).await;
    w.add_active(PROJECT, "p1", 16, 86_400).await;
    w.add_active(PROJECT_B, "p2", 2, 43_200).await;
    verify_locked_project(&w).await;
    verify_locked_ticket_row(&w).await;
}

async fn seed_second_project(w: &World) {
    seed_project(&w.f.pool, PROJECT_B, "SB", true).await;
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         VALUES($1,$2,1,'{}') ON CONFLICT DO NOTHING",
    )
    .bind(PROJECT_B)
    .bind(&w.issuer)
    .execute(&w.f.pool)
    .await
    .unwrap();
}

async fn assert_fast_turn(w: &World) {
    let started = Instant::now();
    assert_eq!(
        w.f.store
            .observe_due_health(HealthNotes::Withheld)
            .await
            .unwrap(),
        []
    );
    assert!(
        started.elapsed() < Duration::from_secs(1),
        "elapsed {:?}",
        started.elapsed()
    );
}

async fn verify_locked_project(w: &World) {
    let mut held = w.f.pool.begin().await.unwrap();
    lock_project_work(&mut held, PROJECT).await.unwrap();
    assert_fast_turn(w).await;
    let (_, _, due_p1, state_p1, _) = w.ticket_state(PROJECT, "p11").await;
    assert!(due_p1 && state_p1.is_null());

    sqlx::query(
        "UPDATE checklist.tickets SET health_due_at=NULL
         WHERE project_id=$1 AND id IN ('p19','p110','p111','p112','p113','p114','p115','p116')",
    )
    .bind(PROJECT)
    .execute(&w.f.pool)
    .await
    .unwrap();
    assert_fast_turn(w).await;
    assert_eq!(w.ticket_state(PROJECT_B, "p21").await.3["withheld"], true);
    assert_eq!(w.ticket_state(PROJECT_B, "p22").await.3["withheld"], true);
    held.rollback().await.unwrap();
}

async fn verify_locked_ticket_row(w: &World) {
    let mut held_row = w.f.pool.begin().await.unwrap();
    sqlx::query("SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id='p11' FOR UPDATE")
        .bind(PROJECT)
        .execute(&mut *held_row)
        .await
        .unwrap();
    assert_fast_turn(w).await;
    assert_eq!(w.ticket_state(PROJECT, "p12").await.3["withheld"], true);
    assert!(w.ticket_state(PROJECT, "p11").await.2);

    let primary = w.primary();
    let race = Instant::now();
    let outcome = try_observe_activity_health(
        &primary,
        &Health,
        PROJECT,
        "p11",
        OffsetDateTime::now_utc(),
        HealthNotes::Withheld,
    )
    .await
    .unwrap();
    assert_eq!(outcome, HealthObservation::TicketLocked);
    assert!(race.elapsed() < Duration::from_millis(500));
    held_row.rollback().await.unwrap();

    assert_fast_turn(w).await;
    assert_eq!(w.ticket_state(PROJECT, "p11").await.3["withheld"], true);
}
