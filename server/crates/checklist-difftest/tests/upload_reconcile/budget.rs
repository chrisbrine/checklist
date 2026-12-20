//! CL-784 review: a dispatch the copy fence refuses moves no bytes, so it charges nothing to
//! the turn's 1 GiB budget (B2) and its settlement records that nothing was read (advice).

use crate::cases::{EXPIRE, Stop, aged, assert_published, assert_untouched, left, settled_as};
use crate::fixture::Env;
use crate::identity_fixture::{OWNER_ID, PROJECT};
use checklist_object_operations::versions::Kind;
use std::time::Duration;

/// The object claims 2 GiB; a refused copy fence never reads or copies any of it.
const CLAIM_2_GIB: &str = "UPDATE checklist.objects SET size=2147483648
    WHERE id=(SELECT object_id FROM checklist.uploads WHERE id=$1)";

async fn revoke_issuer(env: &Env) {
    let revoke = "DELETE FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2";
    let revoke = sqlx::query(revoke).bind(PROJECT).bind(OWNER_ID);
    revoke.execute(env.pool()).await.unwrap();
}

/// A lost issuer's budget-sized copying upload at the head of the queue does not starve the
/// dispatched upload behind it.
pub(crate) async fn a_refused_dispatch_charges_no_bytes() {
    let env = Env::new().await;
    let first = (Kind::Attachment, b"lost issuer, 2 GiB claimed".as_slice());
    let ahead = aged(&env, first, Stop::Copying, ("attachment_add", "12 minutes")).await;
    env.execute(CLAIM_2_GIB, ahead.upload.upload_id).await;
    let behind = left(
        &env,
        Kind::SourceCapture,
        b"settles behind it",
        Stop::Copied,
    )
    .await;
    revoke_issuer(&env).await;

    assert_eq!(env.reconcile().await, 1, "the upload behind is not starved");
    assert_published(&env, &behind).await;
    assert_untouched(&env, &ahead).await;
}

/// Wait until the dispatch's one-shot copy fence waits on the held upload row.
async fn fence_waiting(env: &Env) {
    let sql = "SELECT count(*) FROM pg_stat_activity WHERE datname=current_database()
               AND wait_event_type='Lock' AND query LIKE '%copy_dispatched%'";
    for _ in 0..200 {
        let waiting: i64 = sqlx::query_scalar(sql).fetch_one(env.pool()).await.unwrap();
        if waiting > 0 {
            return;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    panic!("the dispatch never reached its copy fence");
}

/// The upload expires while its copy fence waits, so the fence refuses before any storage
/// I/O: the settlement quarantines it as expired with `not_read`, and writes no key.
pub(crate) async fn an_expiry_during_dispatch_reads_nothing() {
    let env = Env::new().await;
    let racing = left(
        &env,
        Kind::Attachment,
        b"expires mid-dispatch",
        Stop::Copying,
    )
    .await;
    let mut hold = env.pool().begin().await.unwrap();
    let expire = sqlx::query(EXPIRE).bind(racing.upload.upload_id);
    expire.execute(&mut *hold).await.unwrap();
    let release = async {
        fence_waiting(&env).await;
        hold.commit().await.unwrap();
    };
    let ((settled, refused), ()) = tokio::join!(env.turn(env.primary()), release);
    assert!(refused.is_empty(), "refused {refused:?}");
    assert_eq!(settled, 1);
    let expired = ("OBJECT_UNAVAILABLE", "expired", "not_read");
    settled_as(&env, &racing, expired).await;
    assert!(!env.destination_present(&racing.upload).await);
}
