//! Each state and outcome of an interrupted upload commit, settled without its issuer.

use crate::fixture::{Env, issuer};
use crate::identity_fixture::{OWNER_ID, PROJECT};
use checklist_object_operations::{
    uploads::{CommitOutcome, Rejection, Upload},
    versions::Kind,
};
use serde_json::Value;
use uuid::Uuid;

/// Older than the reconcile grace (10 minutes) after the reclaim turn settled the drive.
const SETTLED: &str = "11 minutes";
const BUMP_TICKET: &str =
    "UPDATE checklist.tickets SET revision=revision+1 WHERE id=(SELECT ticket_id
     FROM checklist.objects o JOIN checklist.uploads u ON u.object_id=o.id WHERE u.id=$1)";
pub(crate) const EXPIRE: &str =
    "UPDATE checklist.uploads SET expires_at=clock_timestamp()-interval '1 minute' WHERE id=$1";

/// Where the interrupted drive stopped.
#[derive(Clone, Copy)]
pub(crate) enum Stop {
    Copying,
    Copied,
    DispatchedOnly,
    WrongBytes,
}

/// One upload on its own ticket, with the command and operation its drive left behind.
pub(crate) struct Left {
    pub(crate) ticket: String,
    pub(crate) upload: Upload,
    pub(crate) command: Uuid,
    pub(crate) operation: Uuid,
}

pub(crate) async fn left(env: &Env, kind: Kind, bytes: &[u8], stop: Stop) -> Left {
    left_at(env, (kind, bytes), stop, method(kind)).await
}

pub(crate) async fn left_at(
    env: &Env,
    (kind, bytes): (Kind, &[u8]),
    stop: Stop,
    method: &str,
) -> Left {
    aged(env, (kind, bytes), stop, (method, SETTLED)).await
}

fn method(kind: Kind) -> &'static str {
    if kind == Kind::SourceCapture {
        "upload_commit"
    } else {
        "attachment_add"
    }
}

pub(crate) async fn aged(
    env: &Env,
    (kind, bytes): (Kind, &[u8]),
    stop: Stop,
    (method, age): (&str, &str),
) -> Left {
    let ticket = env.ticket().await;
    let upload = env.staged(&ticket, kind, bytes).await;
    let command = match stop {
        Stop::Copying => env.claim(&upload).await,
        Stop::Copied => env.dispatched(&upload).await,
        Stop::DispatchedOnly | Stop::WrongBytes => env.dispatched_without_copy(&upload).await,
    };
    if matches!(stop, Stop::WrongBytes) {
        env.write_destination(&upload, b"other landed bytes").await;
    }
    let operation = env.interrupted(&upload, method, age).await;
    Left {
        ticket,
        upload,
        command,
        operation,
    }
}

async fn attachments_with(env: &Env, upload: &Upload) -> i64 {
    let sql = "SELECT count(*) FROM checklist.attachments WHERE project_id=$1 AND id=$2
               AND availability='available' AND sha256=decode($3,'hex')";
    let series = upload.object_series_id.to_string();
    let query = sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(series)
        .bind(&upload.sha256);
    query.fetch_one(env.pool()).await.unwrap()
}

async fn published_events(env: &Env, upload: &Upload) -> i64 {
    let sql =
        "SELECT count(*) FROM checklist.events WHERE project_id=$1 AND kind='attachment_added'
               AND entity_id=$2 AND actor='system'";
    let query = sqlx::query_scalar(sql)
        .bind(PROJECT)
        .bind(upload.object_series_id.to_string());
    query.fetch_one(env.pool()).await.unwrap()
}

/// A later replay of the original command reads the recorded outcome.
async fn replay(env: &Env, upload: &Upload, command: Uuid) -> CommitOutcome {
    let (owner, id) = (issuer(), upload.upload_id);
    let mut db = env.pool().begin().await.unwrap();
    let plan = env
        .objects
        .prepare_commit(&mut db, PROJECT, &owner, id, command);
    let plan = plan.await.unwrap();
    db.commit().await.unwrap();
    let copied = env.objects.copy(&plan).await.unwrap();
    let mut db = env.pool().begin().await.unwrap();
    let outcome = env.objects.finish_commit(&mut db, PROJECT, &owner, copied);
    let outcome = outcome.await.unwrap();
    db.commit().await.unwrap();
    outcome
}

pub(crate) async fn assert_published(env: &Env, left: &Left) {
    let states = env.states(&left.upload).await;
    assert_eq!(states, ("published".into(), "available".into()));
    assert!(env.cleanup_receipt(&left.upload).await.is_none());
}

pub(crate) async fn settled_as(env: &Env, left: &Left, (code, cause, read): Settlement<'_>) {
    let states = env.states(&left.upload).await;
    assert_eq!(states, ("quarantined".into(), "quarantined".into()));
    let receipt: Value = env
        .cleanup_receipt(&left.upload)
        .await
        .expect("cleanup receipt");
    assert_eq!(receipt["reason"], code, "{receipt}");
    assert_eq!(receipt["reconciled"]["cause"], cause, "{receipt}");
    assert_eq!(receipt["reconciled"]["read_back"], read, "{receipt}");
    let operation = left.operation.to_string();
    assert_eq!(
        receipt["reconciled"]["operation_id"], operation,
        "{receipt}"
    );
    assert_eq!(attachments_with(env, &left.upload).await, 0);
}

pub(crate) async fn assert_untouched(env: &Env, left: &Left) {
    let states = env.states(&left.upload).await;
    assert_eq!(states, ("copying".into(), "verifying".into()));
    assert!(!env.destination_present(&left.upload).await);
}

/// (code, cause, read-back) recorded on the cleanup receipt.
pub(crate) type Settlement<'a> = (&'a str, &'a str, &'a str);
type Settled<'a> = [(&'a Left, Settlement<'a>)];

async fn tickets(env: &Env, settled: &Settled<'_>) -> Vec<(i64, String, i64)> {
    let mut states = Vec::new();
    for (left, ..) in settled {
        states.push(env.ticket_state(&left.ticket).await);
    }
    states
}

/// The five ways a drive can stop after its one-shot dispatch committed.
struct Dispatched {
    accepted: Left,
    archive: Left,
    moved: Left,
    lost: Left,
    changed: Left,
}

async fn dispatched(env: &Env) -> Dispatched {
    let accepted = left(
        env,
        Kind::Attachment,
        b"accepted ledger bytes",
        Stop::Copied,
    )
    .await;
    // HEIR-986 and HEIR-988: an expired source archive on a ticket that moved on.
    let archive = left(
        env,
        Kind::SourceCapture,
        b"expired source archive",
        Stop::Copied,
    )
    .await;
    env.execute(EXPIRE, archive.upload.upload_id).await;
    env.execute(BUMP_TICKET, archive.upload.upload_id).await;
    let moved = left(env, Kind::Attachment, b"target moved on", Stop::Copied).await;
    env.execute(BUMP_TICKET, moved.upload.upload_id).await;
    let lost = left(
        env,
        Kind::Attachment,
        b"copy never landed",
        Stop::DispatchedOnly,
    )
    .await;
    let changed = left(
        env,
        Kind::Attachment,
        b"exact staged bytes",
        Stop::WrongBytes,
    )
    .await;
    Dispatched {
        accepted,
        archive,
        moved,
        lost,
        changed,
    }
}

/// A reconciled attachment_add publishes exactly as its command would have.
async fn publishes_attachment(env: &Env, left: &Left) {
    assert_published(env, left).await;
    assert_eq!(attachments_with(env, &left.upload).await, 1);
    assert_eq!(published_events(env, &left.upload).await, 1);
    let description = env.description(&left.upload).await;
    assert_eq!(description.as_deref(), Some("Reconciled fixture"));
    let replayed = replay(env, &left.upload, left.command).await;
    assert!(matches!(replayed, CommitOutcome::Published(_)));
}

/// Each upload settled with its recorded outcome and left its ticket unchanged.
async fn all_settled(env: &Env, settled: &Settled<'_>, before: &[(i64, String, i64)]) {
    for &(left, settlement) in settled {
        settled_as(env, left, settlement).await;
    }
    let after = tickets(env, settled).await;
    assert_eq!(
        before,
        after.as_slice(),
        "settlement never changes a ticket"
    );
}

/// The consumed keys keep exactly what they held, and a replay reads the recorded outcome.
async fn keys_kept_and_replayed(env: &Env, found: &Dispatched) {
    // The consumed keys keep exactly what they held: the archive bytes, and nothing.
    assert!(env.destination_present(&found.archive.upload).await);
    assert!(!env.destination_present(&found.lost.upload).await);
    let replayed = replay(env, &found.archive.upload, found.archive.command).await;
    assert!(matches!(
        replayed,
        CommitOutcome::Rejected(Rejection::Expired)
    ));
    let again = env.reconcile().await;
    assert_eq!(again, 0, "settled uploads are no longer candidates");
}

/// copy_dispatched: an exact read-back publishes while the target accepts it; every other
/// read-back or target quarantines with its cause, and no destination is written again.
pub(crate) async fn dispatched_uploads_publish_only_after_exact_read_back() {
    let env = Env::new().await;
    let found = dispatched(&env).await;
    let settled = [
        (
            &found.archive,
            ("OBJECT_UNAVAILABLE", "expired", "verified"),
        ),
        (
            &found.moved,
            ("REVISION_CONFLICT", "target_changed", "verified"),
        ),
        (
            &found.lost,
            ("OBJECT_UNAVAILABLE", "destination_missing", "missing"),
        ),
        (
            &found.changed,
            ("SOURCE_CHANGED", "source_changed", "mismatch"),
        ),
    ];
    let before = tickets(&env, &settled).await;

    assert_eq!(env.reconcile().await, 5);

    publishes_attachment(&env, &found.accepted).await;
    all_settled(&env, &settled, &before).await;
    keys_kept_and_replayed(&env, &found).await;
}

/// Four copying uploads, and the original that published the duplicate's bytes again.
struct Copying {
    fresh: Left,
    duplicate: Left,
    original: Upload,
    ledger: Left,
    expired: Left,
}

async fn copying(env: &Env) -> Copying {
    let fresh = left(env, Kind::Attachment, b"never dispatched", Stop::Copying).await;
    let bytes: &[u8] = b"ledger already published";
    let duplicate = left(env, Kind::Attachment, bytes, Stop::Copying).await;
    // The same bytes were published on that ticket again under a new command.
    let original = env.staged(&duplicate.ticket, Kind::Attachment, bytes).await;
    let command = env.dispatched(&original).await;
    let published = replay(env, &original, command).await;
    assert!(matches!(published, CommitOutcome::Published(_)));
    // HEIR-999: a copying ledger on a ticket that has since been completed.
    let ledger = left(
        env,
        Kind::Attachment,
        b"orders-defense-action",
        Stop::Copying,
    )
    .await;
    env.execute(BUMP_TICKET, ledger.upload.upload_id).await;
    let expired = left(
        env,
        Kind::Attachment,
        b"expired before dispatch",
        Stop::Copying,
    )
    .await;
    env.execute(EXPIRE, expired.upload.upload_id).await;
    Copying {
        fresh,
        duplicate,
        original,
        ledger,
        expired,
    }
}

/// copying: a live, accepted, unexpired upload is dispatched once and published; content
/// this ticket already published, a moved target or an expiry settles with no write.
pub(crate) async fn copying_uploads_dispatch_once_or_settle_without_writing() {
    let env = Env::new().await;
    let found = copying(&env).await;
    let settled = [
        (
            &found.duplicate,
            ("REVISION_CONFLICT", "duplicate_content", "not_read"),
        ),
        (
            &found.ledger,
            ("REVISION_CONFLICT", "target_changed", "not_read"),
        ),
        (
            &found.expired,
            ("OBJECT_UNAVAILABLE", "expired", "not_read"),
        ),
    ];
    let before = tickets(&env, &settled).await;

    assert_eq!(env.reconcile().await, 4);

    publishes_attachment(&env, &found.fresh).await;
    assert!(env.destination_present(&found.fresh.upload).await);
    all_settled(&env, &settled, &before).await;
    for (left, _) in settled {
        let written = env.destination_present(&left.upload).await;
        assert!(!written, "a copying upload never wrote its key");
    }
    let original = attachments_with(&env, &found.original).await;
    assert_eq!(original, 1, "the original stays");
}

/// While the issuer is live, a recent interruption and a readmitted replay stay its own.
async fn left_to_issuer(env: &Env) -> (Left, Left) {
    let fresh = (Kind::Attachment, b"interrupted a minute ago".as_slice());
    let recent = aged(env, fresh, Stop::Copying, ("attachment_add", "1 minute")).await;
    let replayed = left(env, Kind::Attachment, b"readmitted", Stop::Copying).await;
    env.execute(include_str!("readmit.sql"), replayed.operation)
        .await;
    assert_eq!(env.reconcile().await, 0);
    (recent, replayed)
}

/// The lost issuer's copying upload settles once it expires; a recent one still waits.
async fn settles_at_expiry(env: &Env, waiting: &Left, recent: &Left) {
    env.execute(EXPIRE, waiting.upload.upload_id).await;
    assert_eq!(env.reconcile().await, 1);
    let expired = ("OBJECT_UNAVAILABLE", "expired", "not_read");
    settled_as(env, waiting, expired).await;
    assert_untouched(env, recent).await;
}

/// A lost issuer cannot pass the copy fence: its copying upload waits for expiry, while its
/// dispatched upload still publishes. A recent interruption or a readmitted replay is left
/// to its issuer.
pub(crate) async fn lost_issuer_and_live_replays() {
    let env = Env::new().await;
    let (recent, replayed) = left_to_issuer(&env).await;
    let waiting = left(
        &env,
        Kind::Attachment,
        b"lost issuer copying",
        Stop::Copying,
    )
    .await;
    let dispatched = left(
        &env,
        Kind::SourceCapture,
        b"lost issuer copied",
        Stop::Copied,
    )
    .await;
    let revoke = "DELETE FROM checklist.project_grants WHERE project_id=$1 AND issuer_id=$2";
    let revoke = sqlx::query(revoke).bind(PROJECT).bind(OWNER_ID);
    revoke.execute(env.pool()).await.unwrap();

    assert_eq!(env.reconcile().await, 1);
    assert_published(&env, &dispatched).await;
    for left in [&waiting, &recent, &replayed] {
        assert_untouched(&env, left).await;
    }

    settles_at_expiry(&env, &waiting, &recent).await;
}
