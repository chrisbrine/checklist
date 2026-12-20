//! CL-784 review advice: after the service settles an upload, the original issuer's full
//! operation replay, through the request drive's start_commit_operation and
//! finish_commit_operation, ends with what the service settled.

use crate::cases::{EXPIRE, Left, Stop, left};
use crate::fixture::{Env, issuer};
use crate::identity_fixture::{OWNER_ID, PROJECT};
use checklist_object_operations::{uploads::CommitOperation, versions::Kind};

/// A same-command replay readmits the interrupted operation.
async fn readmit(env: &Env, left: &Left) {
    env.execute(include_str!("readmit.sql"), left.operation)
        .await;
    let authority = sqlx::query(include_str!("replay_authority.sql"))
        .bind(left.operation)
        .bind(OWNER_ID);
    authority.execute(env.pool()).await.unwrap();
}

/// Drive the readmitted operation as its request would. True when it published.
async fn drive(env: &Env, left: &Left) -> bool {
    let operation = CommitOperation {
        id: left.operation,
        command: left.command,
        upload: left.upload.upload_id,
    };
    let (owner, proof) = (issuer(), "fixture-proof");
    let mut db = env.pool().begin().await.unwrap();
    let started = env
        .objects
        .start_commit_operation(&mut db, PROJECT, &owner, operation, proof);
    let plan = started.await.unwrap().expect("the replay resumes");
    db.commit().await.unwrap();
    let copied = env.objects.copy(&plan).await.unwrap();
    let mut db = env.pool().begin().await.unwrap();
    let finished = env
        .objects
        .finish_commit_operation(&mut db, PROJECT, &owner, operation, copied);
    let published = finished.await.unwrap();
    db.commit().await.unwrap();
    published.is_some()
}

/// (operation state, error code) the replay ended with.
async fn outcome(env: &Env, left: &Left) -> (String, Option<String>) {
    let sql = "SELECT o.state,e.outcome_code FROM checklist.operations o
               LEFT JOIN checklist.commands e ON e.principal=o.principal
                   AND e.command_id=o.error_command_id
               WHERE o.id=$1";
    let query = sqlx::query_as(sql).bind(left.operation);
    query.fetch_one(env.pool()).await.unwrap()
}

/// The replay ends as the service settled it: (published, operation state, error code).
async fn replays_as(env: &Env, left: &Left, expected: (bool, &str, Option<&str>)) {
    let (published, state, code) = expected;
    assert_eq!(drive(env, left).await, published, "the replay's upload");
    let (ended, error) = outcome(env, left).await;
    assert_eq!((ended.as_str(), error.as_deref()), (state, code));
}

/// A published upload's replay succeeds with it; a quarantined one's ends with the code
/// the service recorded, and neither copies again.
pub(crate) async fn a_full_replay_reads_the_settlement() {
    let env = Env::new().await;
    let published = left(&env, Kind::Attachment, b"published replay", Stop::Copied).await;
    let archive = left(&env, Kind::SourceCapture, b"expired replay", Stop::Copied).await;
    env.execute(EXPIRE, archive.upload.upload_id).await;
    assert_eq!(env.reconcile().await, 2);

    readmit(&env, &published).await;
    readmit(&env, &archive).await;
    replays_as(&env, &published, (true, "succeeded", None)).await;
    let expired = (false, "failed", Some("OBJECT_UNAVAILABLE"));
    replays_as(&env, &archive, expired).await;
    let again = env.reconcile().await;
    assert_eq!(again, 0, "replayed operations are no candidates");
}
