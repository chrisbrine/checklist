use super::{
    Error,
    callsite_fixture::{CallsiteFixture, OkDump, SlowDump},
};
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

async fn assert_materialize_paths(fx: &mut CallsiteFixture) {
    let err_op = Uuid::new_v4();
    let err_paths = fx.files("mat-err");
    let err = fx
        .captures
        .materialize(err_op, fx.capture_files(&err_paths), &OkDump)
        .await;
    assert!(matches!(err, Err(Error::Missing)));
    fx.assert_unlocked_now(err_op, true, "materialize error")
        .await;

    let deadline_op = Uuid::new_v4();
    fx.seed_draining(deadline_op).await;
    let dl_paths = fx.files("mat-deadline");
    let dl = fx
        .captures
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
        .captures
        .materialize(ok_op, fx.capture_files(&ok_paths), &OkDump)
        .await;
    assert!(ok.is_ok(), "materialize success failed: {:?}", ok.err());
    fx.assert_unlocked_now(ok_op, true, "materialize success")
        .await;
}

async fn assert_abort_paths(fx: &mut CallsiteFixture) {
    let err_op = Uuid::new_v4();
    let err = fx.captures.abort(err_op).await;
    assert!(matches!(err, Err(Error::Changed)));
    fx.assert_unlocked_now(err_op, true, "abort error").await;

    let ok_op = Uuid::new_v4();
    fx.seed_draining(ok_op).await;
    fx.captures.abort(ok_op).await.unwrap();
    fx.assert_unlocked_now(ok_op, true, "abort success").await;
}

async fn assert_retire_paths(fx: &mut CallsiteFixture) {
    let err_gen = Uuid::new_v4();
    let err_intent = fx.retire_intent(err_gen, Uuid::new_v4(), Uuid::new_v4());
    let err = fx.captures.retire(err_gen, &err_intent).await;
    assert!(matches!(err, Err(Error::Changed)));
    fx.assert_unlocked_now(err_gen, false, "retire error").await;

    let ok_gen = Uuid::new_v4();
    let ok_intent_id = Uuid::new_v4();
    let ok_manifest = Uuid::new_v4();
    let ok_intent = fx.retire_intent(ok_gen, ok_intent_id, ok_manifest);
    fx.seed_retiring(ok_gen, ok_manifest, &ok_intent, Some(ok_intent_id))
        .await;
    assert!(fx.captures.retire(ok_gen, &ok_intent).await.is_ok());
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

    let mut blocker_tx = fx.pool_b.begin().await.unwrap();
    sqlx::query(
        "INSERT INTO checklist.internal_receipts(id,family,revision,subject_id,state,created_at,details)
         VALUES($1,'backup_trash',1,$2,'pending',clock_timestamp(),jsonb_build_object('next',0))",
    )
    .bind(format!("backup-trash:{dl_intent_id}"))
    .bind(dl_gen.to_string())
    .execute(&mut *blocker_tx)
    .await
    .unwrap();
    let release_blocker = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        blocker_tx.rollback().await.unwrap();
    });

    let timed = fx
        .captures
        .retire_within(dl_gen, &dl_intent, Duration::from_millis(35))
        .await;
    assert!(matches!(timed, Err(Error::Unproved)));
    fx.assert_unlocked_now(dl_gen, false, "retire deadline")
        .await;
    release_blocker.await.unwrap();
}
