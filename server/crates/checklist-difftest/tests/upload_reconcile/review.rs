//! A review report publishes only with its review evidence (CL-784): the service never
//! publishes or copies one, and settles it only once it can no longer publish.

use crate::cases::{Stop, assert_untouched, left_at, settled_as};
use crate::fixture::Env;
use checklist_object_operations::versions::Kind;

const REPORT: &str = "review_evidence_add";
const EXPIRE: &str =
    "UPDATE checklist.uploads SET expires_at=clock_timestamp()-interval '1 minute' WHERE id=$1";

pub(crate) async fn review_reports_settle_without_publishing() {
    let env = Env::new().await;
    let copied = left_at(
        &env,
        (Kind::Attachment, b"review report copied"),
        Stop::Copied,
        REPORT,
    )
    .await;
    let staged = left_at(
        &env,
        (Kind::Attachment, b"review report staged"),
        Stop::Copying,
        REPORT,
    )
    .await;

    assert_eq!(
        env.reconcile().await,
        0,
        "a publishable report waits for its replay"
    );
    let states = env.states(&copied.upload).await;
    assert_eq!(states, ("copy_dispatched".into(), "verifying".into()));
    assert_untouched(&env, &staged).await;

    env.execute(EXPIRE, copied.upload.upload_id).await;
    env.execute(EXPIRE, staged.upload.upload_id).await;
    assert_eq!(env.reconcile().await, 2);
    settled_as(&env, &copied, ("OBJECT_UNAVAILABLE", "expired", "verified")).await;
    settled_as(&env, &staged, ("OBJECT_UNAVAILABLE", "expired", "not_read")).await;
}
