use super::fixture::World;
use super::identity_fixture::PROJECT;
use checklist_store_runtime::activity::health_get;
use checklist_store_runtime::production::{Health, HealthNotes};

const OVERDUE_WAIT_COUNT: i32 = 20;

pub(super) async fn run() {
    let w = World::new().await;
    w.add_active(PROJECT, "wait", OVERDUE_WAIT_COUNT, 36_000)
        .await;
    run_two_turns(&w, HealthNotes::Withheld).await;
    verify_withheld_mode(&w).await;
    verify_sent_mode(&w).await;
}

async fn run_two_turns(w: &World, notes: HealthNotes) {
    for _ in 0..2 {
        assert_eq!(w.f.store.observe_due_health(notes).await.unwrap(), []);
    }
}

async fn seed_overdue_waits(w: &World) {
    sqlx::query(
        "UPDATE checklist.tickets
         SET details=jsonb_set(jsonb_set(jsonb_set(details,'{work_health,withheld}','false'),
             '{work_health,wait_overdue}','false'),
             '{work_health,wait}',
             jsonb_build_object('reason','waiting','since',floor(extract(epoch FROM now()))::bigint-7200,'request_id','r')),
             health_due_at=clock_timestamp()-interval '2 hours'
         WHERE project_id=$1 AND id LIKE 'wait%'",
    )
    .bind(PROJECT)
    .execute(&w.f.pool)
    .await
    .unwrap();
}

async fn verify_withheld_mode(w: &World) {
    seed_overdue_waits(w).await;
    w.add_active(PROJECT, "latew", 1, 10).await;
    run_two_turns(w, HealthNotes::Withheld).await;
    for n in 1..=OVERDUE_WAIT_COUNT {
        let (rev, scheduled, _, state, notes) = w.ticket_state(PROJECT, &format!("wait{n}")).await;
        assert_eq!(
            (rev, scheduled, notes, state["wait_overdue"].as_bool()),
            (1, false, 0, Some(true))
        );
    }
    let view = health_get(&w.f.store, &w.reader, &Health, PROJECT, "wait1")
        .await
        .unwrap()
        .data;
    assert_eq!(view["reported_wait_overdue"], true);
    assert_eq!(view["attention"], true);
    assert!(view["next_check_at"].is_null());

    let (rev, scheduled, due, state, notes) = w.ticket_state(PROJECT, "latew1").await;
    assert_eq!(
        (rev, scheduled, due, notes, state["withheld"].as_bool()),
        (1, true, false, 0, Some(true))
    );
}

async fn verify_sent_mode(w: &World) {
    seed_overdue_waits(w).await;
    w.add_active(PROJECT, "lates", 1, 10).await;
    run_two_turns(w, HealthNotes::Sent).await;
    let (rev, scheduled, _, state, notes) = w.ticket_state(PROJECT, "lates1").await;
    assert_eq!(
        (rev, scheduled, notes, state["withheld"].as_bool()),
        (2, true, 1, Some(false))
    );
    assert!(state["open"]["id"].is_string());
    let wait_notes: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.messages WHERE project_id=$1 AND task_id LIKE 'wait%'",
    )
    .bind(PROJECT)
    .fetch_one(&w.f.pool)
    .await
    .unwrap();
    assert_eq!(wait_notes, 0);
}
