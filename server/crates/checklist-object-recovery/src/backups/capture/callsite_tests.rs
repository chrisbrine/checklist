use super::{
    Error,
    callsite_fixture::{CallsiteFixture, OkDump, SlowDump, database_exists},
};
use crate::cleanup::exclusive_effect;
use std::time::Duration;
use uuid::Uuid;

/// Regression for CL-789 A1 & A2: drive the real `Captures::materialize`,
/// `Captures::abort` and `Captures::retire` call sites across success, error,
/// and deadline exits and verify the advisory lock is released explicitly on
/// every path (reverting any release call fails this test immediately).
#[tokio::test(flavor = "current_thread")]
async fn real_call_sites_release_advisory_lock_on_every_exit_path() {
    let Some(mut fx) = CallsiteFixture::open().await else {
        return;
    };
    assert_materialize_paths(&mut fx).await;
    assert_abort_paths(&mut fx).await;
    assert_retire_paths(&mut fx).await;
    fx.cleanup().await;
}

/// Regression for CL-800 item 1: when lease renewal (`renew_during`) fails and
/// cancels an in-flight `Captures::retire` future, `ExplicitEffect::drop` still
/// runs `release_now()` explicitly before the connection returns to the pool.
#[tokio::test(flavor = "current_thread")]
async fn retire_cancelled_by_renewal_failure_releases_advisory_lock_explicitly() {
    let Some(mut fx) = CallsiteFixture::open().await else {
        return;
    };
    let gen_id = Uuid::new_v4();
    let intent_id = Uuid::new_v4();
    let manifest_id = Uuid::new_v4();
    let intent = fx.retire_intent(gen_id, intent_id, manifest_id);
    fx.seed_retiring(gen_id, manifest_id, &intent, None).await;

    let blocker_tx = block_receipt_insert(fx.pool_b(), intent_id, gen_id).await;
    let (cancel_tx, cancel_rx) = tokio::sync::oneshot::channel::<()>();
    let mut retire_fut = Box::pin(fx.captures().retire(gen_id, &intent));
    let mut cancel_rx = Box::pin(cancel_rx);
    let cancel_task =
        spawn_cancel_on_lock(fx.pool_b().clone(), fx.probe().clone(), gen_id, cancel_tx);

    let cancelled = tokio::select! {
        _ = &mut retire_fut => false,
        _ = &mut cancel_rx => true,
    };
    assert!(cancelled, "renewal failure must cancel in-flight retire");
    drop(retire_fut);
    cancel_task.await.unwrap();
    blocker_tx.rollback().await.unwrap();

    let unlocked_before_return = fx.probe().wait_returned().await;
    assert!(
        unlocked_before_return,
        "cancelled retire must call release_now() before returning connection to pool"
    );
    fx.assert_unlocked_now(gen_id, false, "retire cancelled by renewal")
        .await;
    fx.cleanup().await;
}

/// Regression for CL-800 item 3: `CallsiteFixture` drops its `identity_*`
/// database and temp directory even when a test panics before calling `cleanup`.
#[tokio::test(flavor = "current_thread")]
async fn callsite_fixture_cleans_up_db_and_dir_on_forced_failure() {
    let Some(fx) = CallsiteFixture::open().await else {
        return;
    };
    let (dsn, db_name, dir) = fx.cleanup_probe();
    assert!(
        db_name.starts_with("identity_capture_"),
        "fixture database {db_name} must match idle cleaner identity_* pattern"
    );
    assert!(dir.exists());

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
        let _guard = fx;
        panic!("forced failure to verify CallsiteFixture Drop cleanup");
    }));
    assert!(panicked.is_err());
    assert!(!dir.exists(), "temp dir must be removed on failure");
    assert!(
        !database_exists(&dsn, &db_name).await,
        "fixture database {db_name} must be dropped on failure"
    );
}

async fn assert_materialize_paths(fx: &mut CallsiteFixture) {
    let err_op = Uuid::new_v4();
    let err_paths = fx.files("mat-err");
    let err = fx
        .captures()
        .materialize(err_op, fx.capture_files(&err_paths), &OkDump)
        .await;
    assert!(matches!(err, Err(Error::Missing)));
    fx.assert_unlocked_now(err_op, true, "materialize error")
        .await;

    let deadline_op = Uuid::new_v4();
    fx.seed_draining(deadline_op).await;
    let dl_paths = fx.files("mat-deadline");
    let dl = fx
        .captures()
        .materialize_within(
            deadline_op,
            fx.capture_files(&dl_paths),
            &SlowDump(Duration::from_secs(5)),
            Duration::from_millis(40),
        )
        .await;
    assert!(matches!(dl, Err(Error::CaptureDeadline)));
    fx.assert_unlocked_now(deadline_op, true, "materialize capture deadline")
        .await;

    let ok_op = Uuid::new_v4();
    fx.seed_draining(ok_op).await;
    let ok_paths = fx.files("mat-ok");
    let ok = fx
        .captures()
        .materialize(ok_op, fx.capture_files(&ok_paths), &OkDump)
        .await;
    assert!(ok.is_ok(), "materialize success failed: {:?}", ok.err());
    fx.assert_unlocked_now(ok_op, true, "materialize success")
        .await;
}

async fn assert_abort_paths(fx: &mut CallsiteFixture) {
    let err_op = Uuid::new_v4();
    let err = fx.captures().abort(err_op).await;
    assert!(matches!(err, Err(Error::Changed)));
    fx.assert_unlocked_now(err_op, true, "abort error").await;

    let ok_op = Uuid::new_v4();
    fx.seed_draining(ok_op).await;
    fx.captures().abort(ok_op).await.unwrap();
    fx.assert_unlocked_now(ok_op, true, "abort success").await;
}

async fn assert_retire_paths(fx: &mut CallsiteFixture) {
    let err_gen = Uuid::new_v4();
    let err_intent = fx.retire_intent(err_gen, Uuid::new_v4(), Uuid::new_v4());
    let err = fx.captures().retire(err_gen, &err_intent).await;
    assert!(matches!(err, Err(Error::Changed)));
    fx.assert_unlocked_now(err_gen, false, "retire error").await;

    let ok_gen = Uuid::new_v4();
    let ok_intent_id = Uuid::new_v4();
    let ok_manifest = Uuid::new_v4();
    let ok_intent = fx.retire_intent(ok_gen, ok_intent_id, ok_manifest);
    fx.seed_retiring(ok_gen, ok_manifest, &ok_intent, Some(ok_intent_id))
        .await;
    assert!(fx.captures().retire(ok_gen, &ok_intent).await.is_ok());
    fx.assert_unlocked_now(ok_gen, false, "retire success")
        .await;

    assert_retire_deadline_path(fx).await;
}

async fn assert_retire_deadline_path(fx: &mut CallsiteFixture) {
    let dl_gen = Uuid::new_v4();
    let dl_intent_id = Uuid::new_v4();
    let dl_manifest = Uuid::new_v4();
    let dl_intent = fx.retire_intent(dl_gen, dl_intent_id, dl_manifest);
    fx.seed_retiring(dl_gen, dl_manifest, &dl_intent, None)
        .await;

    let blocker_tx = block_receipt_insert(fx.pool_b(), dl_intent_id, dl_gen).await;
    let release_blocker = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        blocker_tx.rollback().await.unwrap();
    });

    let timed = fx
        .captures()
        .retire_within(dl_gen, &dl_intent, Duration::from_millis(35))
        .await;
    assert!(matches!(timed, Err(Error::Unproved)));
    fx.assert_unlocked_now(dl_gen, false, "retire deadline")
        .await;
    release_blocker.await.unwrap();
}

async fn block_receipt_insert(
    pool: &sqlx::PgPool,
    intent_id: Uuid,
    gen_id: Uuid,
) -> sqlx::Transaction<'static, sqlx::Postgres> {
    let mut tx = pool.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
         VALUES($1,'backup_trash',1,$2,'pending',clock_timestamp(),jsonb_build_object('next',0))",
    )
    .bind(format!("backup-trash:{intent_id}"))
    .bind(gen_id.to_string())
    .execute(&mut *tx)
    .await
    .unwrap();
    tx
}

fn spawn_cancel_on_lock(
    pool_b: sqlx::PgPool,
    probe: super::callsite_schema::ReleaseProbe,
    gen_id: Uuid,
    cancel_tx: tokio::sync::oneshot::Sender<()>,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        wait_until_locked(&pool_b, gen_id).await;
        probe.arm(gen_id);
        let _ = cancel_tx.send(());
    })
}

async fn wait_until_locked(pool: &sqlx::PgPool, id: Uuid) {
    for _ in 0..200 {
        if matches!(exclusive_effect(pool, id).await, Err(Error::Busy)) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(2)).await;
    }
    panic!("timed out waiting for retire to acquire advisory lock");
}
