//! CL-1032 AC1/AC4: deterministic overlap tests proving concurrent Desktop pairing,
//! project creation, all-projects machine enrollment, and owner key rotation serialize
//! cleanly on the cross-project grant lock with zero deadlocks and exact Web parity.

use super::fixtures::{
    Fixture, Key, OWNER_ID, machine_approval, pair_finish, pair_start, sign_command,
};
use super::parity::{
    approve_owner_device, desktop_and_web_active_ids, owner_create, seed_project,
};
use super::reader::{self, Reader};
use checklist_domain::identity::{Audience, EnrollmentPurpose, KeyPurpose, Permission};
use checklist_store_core::Error;
use checklist_store_runtime::identity::{Credentials, PairFinish};
use serde_json::json;
use std::time::Duration;
use uuid::Uuid;

const CROSS_PROJECT_GRANT_LOCK: i64 = 4_849_322_660_381_414_417;

async fn finish_for(
    f: &Fixture,
    audience: Audience,
    key: &Key,
    approved: &checklist_store_runtime::identity::ApprovedEnrollment,
) -> PairFinish {
    let mut envelope = f
        .service
        .pair_challenge(audience, pair_start(approved, key))
        .await
        .unwrap()
        .envelope;
    envelope.command_id = Uuid::new_v4();
    pair_finish(approved, key, &envelope)
}

async fn prepare_owner_pair(f: &Fixture, issuer_id: &str) -> PairFinish {
    let (key, approved) = approve_owner_device(f, issuer_id).await;
    finish_for(f, Audience::Owner, &key, &approved).await
}

async fn prepare_all_projects_machine_pair(f: &Fixture, issuer_id: &str) -> PairFinish {
    let key = Key::new();
    let mut approval = machine_approval(Permission::Read);
    approval.all_projects = true;
    let target = key.target(issuer_id, KeyPurpose::MachineAttestation);
    let purpose = EnrollmentPurpose::MachineEnroll;
    let args = json!({"purpose": purpose, "target": target, "machine": approval});
    let signed = sign_command(f, "POST /v1/auth/machines/enrollments", None, &args).await;
    let (_, approved) = f
        .service
        .approve_enrollment(
            &f.owner.access_token,
            signed.mutation(),
            target,
            Some(approval),
            purpose,
        )
        .await
        .unwrap();
    finish_for(f, Audience::Machine, &key, &approved.unwrap()).await
}

async fn prepare_owner_rotation_pair(f: &Fixture) -> PairFinish {
    let key = Key::new();
    let mut target = key.target(OWNER_ID, KeyPurpose::OwnerSigning);
    target.generation = Some("2".to_owned());
    let purpose = EnrollmentPurpose::OwnerKeyRotation;
    let args = json!({"purpose": purpose, "target": target, "machine": null});
    let signed = sign_command(f, "POST /v1/auth/issuers/{id}/key-approvals", None, &args).await;
    let (_, approved) = f
        .service
        .approve_enrollment(&f.owner.access_token, signed.mutation(), target, None, purpose)
        .await
        .unwrap();
    finish_for(f, Audience::Owner, &key, &approved.unwrap()).await
}

async fn lock_with_pid(tx: &mut sqlx::PgConnection) -> i32 {
    sqlx::query("SELECT checklist.lock_container_project_grants()")
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query_scalar("SELECT pg_backend_pid()")
        .fetch_one(tx)
        .await
        .unwrap()
}

async fn wait_for_grant_lock_waiters(pool: &sqlx::PgPool, holder_pid: i32, needed: i64) {
    for _ in 0..500 {
        let count: i64 = sqlx::query_scalar(
            "SELECT count(*)
             FROM pg_locks w
             JOIN pg_locks h
               ON h.locktype = 'advisory'
              AND h.database = w.database
              AND h.classid = w.classid
              AND h.objid = w.objid
              AND h.objsubid = w.objsubid
             WHERE w.locktype = 'advisory'
               AND NOT w.granted
               AND h.granted
               AND h.pid = $1
               AND w.database = (SELECT oid FROM pg_database WHERE datname = current_database())
               AND w.objsubid = 1
               AND ((w.classid::bigint << 32) | (w.objid::bigint & 4294967295)) = $2",
        )
        .bind(holder_pid)
        .bind(CROSS_PROJECT_GRANT_LOCK)
        .fetch_one(pool)
        .await
        .unwrap();
        if count >= needed {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("expected {needed} waiter(s) on grant lock held by pid {holder_pid}");
}

async fn assert_desktops_match_web(
    f: &Fixture,
    other_token: &str,
    reader: &Reader,
    must_include: &str,
) {
    let [first_ids, other_ids, web_ids] = desktop_and_web_active_ids(f, other_token, reader).await;
    assert!(first_ids.iter().any(|id| id == must_include), "{first_ids:?}");
    assert_eq!(first_ids, web_ids);
    assert_eq!(other_ids, web_ids);
    let reader_rows: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.project_grants WHERE issuer_id = $1",
    )
    .bind(&reader.credentials.issuer_id)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(reader_rows, 0, "browser_reader must hold zero project_grants rows");
}

async fn stage_uncommitted_desktop_activation(
    f: &Fixture,
    issuer_id: &str,
) -> (Credentials, sqlx::Transaction<'static, sqlx::Postgres>, i32) {
    let device = f
        .service
        .finish_pair(Audience::Owner, prepare_owner_pair(f, issuer_id).await)
        .await
        .unwrap();
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=clock_timestamp() WHERE id=$1")
        .bind(&device.issuer_id)
        .execute(&f.pool)
        .await
        .unwrap();
    sqlx::query("DELETE FROM checklist.project_grants WHERE issuer_id=$1")
        .bind(&device.issuer_id)
        .execute(&f.pool)
        .await
        .unwrap();
    let mut tx = f.pool.begin().await.unwrap();
    let pid = lock_with_pid(&mut tx).await;
    sqlx::query("UPDATE checklist.issuer_bindings SET revoked_at=NULL WHERE id=$1")
        .bind(&device.issuer_id)
        .execute(&mut *tx)
        .await
        .unwrap();
    sqlx::query(
        "INSERT INTO checklist.project_grants(project_id,issuer_id,generation,capabilities)
         SELECT project_id,$1,1,capabilities FROM checklist.project_grants
         WHERE issuer_id=$2 AND revoked_at IS NULL ON CONFLICT DO NOTHING",
    )
    .bind(&device.issuer_id)
    .bind(&f.owner.issuer_id)
    .execute(&mut *tx)
    .await
    .unwrap();
    (device, tx, pid)
}

#[checklist_test_pg::pg_test]
async fn concurrent_desktop_pairing_and_project_creation_converge_with_web() {
    let f = Fixture::new().await;
    f.store.prepare_event_window().await.unwrap();
    let reader = reader::enroll_all(&f).await;

    // Overlap A: uncommitted project creation holds the grant lock; concurrent
    // Desktop finish_pair blocks on this holder's lock in this database, then inherits.
    let finish_a = prepare_owner_pair(&f, "racing-second-desktop").await;
    let mut tx_a = f.pool.begin().await.unwrap();
    let pid_a = lock_with_pid(&mut tx_a).await;
    seed_project(&mut tx_a, "race-overlap-project").await;
    sqlx::query(
        "INSERT INTO checklist.project_grants (project_id, issuer_id, generation, capabilities)
         VALUES ('race-overlap-project', $1, 1, '{}')",
    )
    .bind(&f.owner.issuer_id)
    .execute(&mut *tx_a)
    .await
    .unwrap();
    let (second_res, ()) =
        tokio::join!(f.service.finish_pair(Audience::Owner, finish_a), async {
            wait_for_grant_lock_waiters(&f.pool, pid_a, 1).await;
            tx_a.commit().await.unwrap();
        });
    let second = second_res.unwrap();
    assert_desktops_match_web(&f, &second.access_token, &reader, "race-overlap-project").await;

    // Overlap B (reverse): newly live Desktop + inherited grants are uncommitted
    // under the grant lock (absent from live issuers before commit); live project_create
    // must wait on this holder's lock so grant_live_owner_devices sees the new Desktop.
    let (third, tx_b, pid_b) =
        stage_uncommitted_desktop_activation(&f, "racing-third-desktop").await;
    let (created, ()) = tokio::join!(owner_create(&f, "Overlap reverse create"), async {
        wait_for_grant_lock_waiters(&f.pool, pid_b, 1).await;
        tx_b.commit().await.unwrap();
    });
    assert_desktops_match_web(&f, &third.access_token, &reader, &created).await;
}

#[checklist_test_pg::pg_test]
async fn concurrent_all_projects_machine_pair_and_approving_owner_rotation_never_deadlock() {
    let f = Fixture::new().await;
    let m_finish = prepare_all_projects_machine_pair(&f, "racing-all-projects-machine").await;
    let rot_finish = prepare_owner_rotation_pair(&f).await;

    let mut hold = f.pool.begin().await.unwrap();
    let holder_pid = lock_with_pid(&mut hold).await;
    let (machine_res, rot_res, ()) = tokio::join!(
        f.service.finish_pair(Audience::Machine, m_finish),
        f.service.finish_pair(Audience::Owner, rot_finish),
        async {
            wait_for_grant_lock_waiters(&f.pool, holder_pid, 2).await;
            hold.commit().await.unwrap();
        }
    );
    assert!(rot_res.is_ok(), "owner rotation failed: {:?}", rot_res.err());
    match machine_res {
        Ok(_) | Err(Error::Unauthorized) => {}
        Err(other) => panic!("unexpected machine pairing error (deadlock check): {other:?}"),
    }
}
