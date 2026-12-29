//! CL-1032 AC1: deterministic overlap tests proving concurrent Desktop pairing
//! and project creation serialize on the cross-project grant lock and converge
//! with Web without ever creating browser_reader project_grants rows.

use super::fixtures::{Fixture, pair_finish, pair_start};
use super::parity::{
    approve_owner_device, desktop_and_web_active_ids, owner_create, seed_project,
};
use super::reader::{self, Reader};
use checklist_domain::identity::Audience;
use checklist_store_runtime::identity::PairFinish;
use std::time::Duration;
use uuid::Uuid;

async fn prepare_owner_pair(f: &Fixture, issuer_id: &str) -> PairFinish {
    let (key, approved) = approve_owner_device(f, issuer_id).await;
    let mut envelope = f
        .service
        .pair_challenge(Audience::Owner, pair_start(&approved, &key))
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    pair_finish(&approved, &key, &envelope)
}

async fn wait_for_advisory_waiter(pool: &sqlx::PgPool) {
    for _ in 0..500 {
        let waiting: bool = sqlx::query_scalar(
            "SELECT EXISTS (SELECT 1 FROM pg_locks WHERE locktype = 'advisory' AND NOT granted)",
        )
        .fetch_one(pool)
        .await
        .unwrap();
        if waiting {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("concurrent operation did not wait on the cross-project advisory lock");
}

async fn assert_desktops_match_web(
    f: &Fixture,
    second_token: &str,
    reader: &Reader,
    must_include: &str,
) {
    let [first_ids, second_ids, web_ids] =
        desktop_and_web_active_ids(f, second_token, reader).await;
    assert!(first_ids.iter().any(|id| id == must_include), "{first_ids:?}");
    assert_eq!(first_ids, web_ids);
    assert_eq!(second_ids, web_ids);
    let reader_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id = $1",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reader_rows, 0, "browser_reader must hold zero project_grants rows");
}

#[tokio::test]
async fn concurrent_desktop_pairing_and_project_creation_converge_with_web() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll_all(&f).await;
    let finish = prepare_owner_pair(&f, "racing-second-desktop").await;

    // Overlap A: an uncommitted project creation holds the cross-project grant lock
    // and has inserted its project + existing-owner grant; concurrent Desktop
    // finish_pair must block until commit and then inherit the new project.
    let mut tx = f.pool.begin().await.unwrap();
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *tx)
        .await
        .unwrap();
    seed_project(&mut tx, "race-overlap-project").await;
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         VALUES ('race-overlap-project', $1, 1, '{}')",
    )
    .bind(&f.owner.issuer_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    let (second_res, ()) = tokio::join!(f.service.finish_pair(Audience::Owner, finish), async {
        wait_for_advisory_waiter(&f.pool).await;
        tx.commit().await.unwrap();
    });
    let second = second_res.unwrap();
    assert_desktops_match_web(&f, &second.access_token, &reader, "race-overlap-project").await;

    // Overlap B: a held cross-project lock serializes live HTTP project_create too,
    // and after commit both Desktop devices and Web match with zero reader rows.
    let mut tx2 = f.pool.begin().await.unwrap();
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *tx2)
        .await
        .unwrap();
    let (created, ()) = tokio::join!(owner_create(&f, "Overlap live create"), async {
        wait_for_advisory_waiter(&f.pool).await;
        tx2.commit().await.unwrap();
    });
    assert_desktops_match_web(&f, &second.access_token, &reader, &created).await;
}
