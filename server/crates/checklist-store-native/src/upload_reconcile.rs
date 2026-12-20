//! Settle an upload whose commit drive stopped without an outcome (CL-784).
//!
//! A commit drive belongs to the request that admitted it. When that request stops, the
//! reclaim turn fails the operation as `OPERATION_INTERRUPTED`, and only a replay by the
//! original issuer could finish the upload. Once an interruption is older than
//! [`RECONCILE_GRACE_SECONDS`] and no replay has readmitted it, the service settles the
//! upload itself with the decisions a replay would make: a dispatched copy publishes only
//! after an exact read-back while its target still accepts it, and every other outcome
//! quarantines with a recorded cause. A consumed destination is never written again. A
//! `copying` upload is dispatched at most once, through the same one-shot fence and
//! copy-authority trigger as a request drive. The object crate is at its line cap, so this
//! service-side settlement lives here, beside source archive verification.

mod decide;
mod task;

use checklist_object_operations::{
    backend::{self, Locator, Maintenance, ObjectProof},
    uploads::{
        CommitOutcome, Pending, lock_commit_scope,
        publication::{attachment_media::SNIFF_BYTES, links::publish},
    },
    versions::{Error, lock_series},
};
use checklist_store_core::Error as StoreError;
use checklist_store_events::{EventDraft, finish_transaction};
use decide::{Decision, decide, published_event, quarantine};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub use task::spawn;

/// Leave the original issuer this long after the interruption to replay its own command.
const RECONCILE_GRACE_SECONDS: f64 = 600.0;
/// Candidates one turn considers. Each reads back or copies at most one object, and one
/// that has to wait costs only its row reads.
const TURN_UPLOADS: i64 = 32;
/// A turn stops after it read back or copied this many bytes, to spare the shared disks.
const TURN_BYTES: u64 = 1 << 30;

/// One interrupted upload, checked under the commit locks, and what storage showed for it.
struct Plan {
    upload: Uuid,
    project: String,
    command: Option<Uuid>,
    staging: Locator,
    destination: Locator,
    proof: ObjectProof,
    observed: Option<Observed>,
}

enum Observed {
    Verified(Vec<u8>),
    Unusable,
    Missing,
    Unknown,
}

struct Interrupted {
    upload: Uuid,
    row: Pending,
    owner: bool,
    operation: Uuid,
    method: String,
    description: Option<String>,
}

impl Interrupted {
    /// A review report publishes only with its review evidence, which only its own
    /// operation records, so the service settles one without publishing or copying it.
    fn may_publish(&self) -> bool {
        self.method != "review_evidence_add"
    }
}

enum Step {
    Settle,
    Dispatch,
    ReadBack,
}

impl Plan {
    fn matches(&self, row: &Pending) -> bool {
        row.command == self.command
            && row.staging == self.staging
            && row.final_key == self.destination
            && row.proof == self.proof
    }

    fn head(&self) -> Option<&[u8]> {
        match &self.observed {
            Some(Observed::Verified(head)) => Some(head),
            _ => None,
        }
    }
}

/// Settle the interrupted upload commits that no request drives any more, oldest first.
/// Returns how many this turn settled and the refusals to log; one refused upload does not
/// hold back the others.
pub async fn turn(maintenance: &Maintenance) -> (usize, Vec<StoreError>) {
    let candidates = sqlx::query_as(include_str!("upload_reconcile/candidates.sql"))
        .bind(RECONCILE_GRACE_SECONDS)
        .bind(TURN_UPLOADS)
        .fetch_all(maintenance.primary())
        .await;
    let candidates: Vec<(Uuid, String)> = match candidates {
        Ok(candidates) => candidates,
        Err(error) => return (0, vec![error.into()]),
    };
    let (mut settled, mut refused, mut read) = (0, Vec::new(), 0);
    for (upload, project) in candidates {
        match reconcile(maintenance, upload, &project).await {
            Ok((done, bytes)) => (settled, read) = (settled + usize::from(done), read + bytes),
            Err(error) => refused.push(error),
        }
        if read >= TURN_BYTES {
            break;
        }
    }
    (settled, refused)
}

/// The storage step runs between two short transactions; the settlement and its event
/// commit together. Returns whether the upload settled and the bytes storage moved.
async fn reconcile(
    maintenance: &Maintenance,
    upload: Uuid,
    project: &str,
) -> Result<(bool, u64), StoreError> {
    let prepared = prepare(maintenance, upload, project)
        .await
        .map_err(refusal)?;
    let Some(plan) = prepared else {
        return Ok((false, 0));
    };
    let bytes = if plan.observed.is_some() {
        plan.proof.bytes
    } else {
        0
    };
    let mut db = maintenance.primary().begin().await?;
    let Some(events) = settle(&mut db, plan).await.map_err(refusal)? else {
        return Ok((false, bytes));
    };
    finish_transaction(db, events, false).await?;
    Ok((true, bytes))
}

/// Choose the storage step under the commit locks, then run it with no transaction open.
/// `None` when the upload no longer qualifies or has to wait for its expiry.
async fn prepare(
    maintenance: &Maintenance,
    upload: Uuid,
    project: &str,
) -> Result<Option<Plan>, Error> {
    let mut db = maintenance.primary().begin().await?;
    let Some(found) = locked(&mut db, project, upload).await? else {
        return Ok(None);
    };
    let step = step(&mut db, project, &found).await?;
    db.commit().await?;
    let Some(step) = step else { return Ok(None) };
    let row = found.row;
    let mut plan = Plan {
        upload,
        project: project.to_owned(),
        command: row.command,
        staging: row.staging,
        destination: row.final_key,
        proof: row.proof,
        observed: None,
    };
    plan.observed = match step {
        Step::Settle => None,
        Step::Dispatch => Some(dispatch(maintenance, &plan).await),
        Step::ReadBack => Some(read_back(maintenance, &plan).await),
    };
    Ok(Some(plan))
}

/// Apply the decision; `None` leaves the upload for a later turn, or for the replay that
/// readmitted its operation meanwhile.
async fn settle(db: &mut PgConnection, plan: Plan) -> Result<Option<Vec<EventDraft>>, Error> {
    let Some(found) = locked(db, &plan.project, plan.upload).await? else {
        return Ok(None);
    };
    if !plan.matches(&found.row) {
        return Ok(None);
    }
    let project = plan.project.as_str();
    match decide(db, project, &found.row, plan.observed.as_ref()).await? {
        Decision::Defer => Ok(None),
        Decision::Quarantine(reason, cause) => {
            let observed = plan.observed.as_ref();
            quarantine(db, project, &found, (reason, cause), observed).await?;
            Ok(Some(Vec::new()))
        }
        Decision::Publish if !found.may_publish() => Ok(None),
        Decision::Publish => publish_found(db, project, &found, plan.head())
            .await
            .map(Some),
    }
}

/// Publish exactly as the interrupted command would have, with its description.
async fn publish_found(
    db: &mut PgConnection,
    project: &str,
    found: &Interrupted,
    head: Option<&[u8]>,
) -> Result<Vec<EventDraft>, Error> {
    let published = publish(db, project, found.owner, &found.row, found.upload, head).await?;
    let CommitOutcome::Published(upload) = published else {
        return Err(Error::Conflict);
    };
    if found.method == "attachment_add" {
        sqlx::query(include_str!("upload_reconcile/description.sql"))
            .bind(project)
            .bind(upload.object_series_id.to_string())
            .bind(found.description.as_deref())
            .execute(&mut *db)
            .await?;
    }
    Ok(vec![published_event(project, &found.row, &upload)])
}

/// The same one-shot dispatch as a request drive: the fence commits `copy_dispatched`
/// before Garage copies, so a refused or failed dispatch never writes the destination.
async fn dispatch(maintenance: &Maintenance, plan: &Plan) -> Observed {
    let (staging, destination) = (&plan.staging, &plan.destination);
    let copied = maintenance.finalize_with_head(staging, destination, &plan.proof, SNIFF_BYTES);
    match copied.await {
        Ok(head) => Observed::Verified(head),
        Err(backend::Error::Unverified | backend::Error::Missing) => Observed::Unusable,
        // The fence refused, or the copy's outcome is unknown: read it back next turn.
        Err(_) => Observed::Unknown,
    }
}

async fn read_back(maintenance: &Maintenance, plan: &Plan) -> Observed {
    let read = maintenance.verify_with_head(&plan.destination, &plan.proof, SNIFF_BYTES);
    match read.await {
        Ok(head) => Observed::Verified(head),
        Err(backend::Error::Unverified) => Observed::Unusable,
        Err(backend::Error::Missing) => Observed::Missing,
        Err(_) => Observed::Unknown,
    }
}

async fn step(
    db: &mut PgConnection,
    project: &str,
    found: &Interrupted,
) -> Result<Option<Step>, Error> {
    let row = &found.row;
    if row.state == "copy_dispatched" {
        return Ok(Some(Step::ReadBack));
    }
    Ok(match decide(db, project, row, None).await? {
        Decision::Quarantine(..) => Some(Step::Settle),
        // The service never normalizes an icon or copies a review report; each waits for
        // its issuer's replay or its expiry.
        _ if row.kind == "project_icon" || !found.may_publish() => None,
        _ => Some(Step::Dispatch),
    })
}

/// Take the request drive's locks in its order, then read the row again under them.
async fn locked(
    db: &mut PgConnection,
    project: &str,
    upload: Uuid,
) -> Result<Option<Interrupted>, Error> {
    sqlx::query("SET LOCAL lock_timeout = '2s'")
        .execute(&mut *db)
        .await?;
    lock_commit_scope(db, project).await?;
    let Some(first) = load(db, project, upload).await? else {
        return Ok(None);
    };
    if let Some(ticket) = &first.row.ticket {
        sqlx::query("SELECT 1 FROM checklist.tickets WHERE project_id=$1 AND id=$2 FOR SHARE")
            .bind(project)
            .bind(ticket)
            .execute(&mut *db)
            .await?;
    }
    lock_series(db, first.row.series).await?;
    sqlx::query("SELECT 1 FROM checklist.objects WHERE id=$1 FOR UPDATE")
        .bind(first.row.object)
        .execute(&mut *db)
        .await?;
    load(db, project, upload).await
}

async fn load(
    db: &mut PgConnection,
    project: &str,
    upload: Uuid,
) -> Result<Option<Interrupted>, Error> {
    let found = sqlx::query(include_str!("upload_reconcile/load.sql"))
        .bind(upload)
        .bind(project)
        .bind(RECONCILE_GRACE_SECONDS)
        .fetch_optional(db)
        .await?;
    let Some(found) = found else { return Ok(None) };
    let (owner, operation) = (found.try_get("owner")?, found.try_get("operation_id")?);
    let (method, description) = (found.try_get("method")?, found.try_get("description")?);
    let row = Pending::from_row(found)?;
    Ok(Some(Interrupted {
        upload,
        row,
        owner,
        operation,
        method,
        description,
    }))
}

/// The worker logs these as store refusals: the commit scope fence, a store or storage
/// failure, or a row that changed under the turn.
fn refusal(error: Error) -> StoreError {
    match error {
        Error::Store(error) => error.into(),
        Error::Forbidden => StoreError::Fenced,
        Error::Missing => StoreError::NotFound,
        Error::Conflict => StoreError::Conflict,
        _ => StoreError::EffectRequiresReconciliation,
    }
}
