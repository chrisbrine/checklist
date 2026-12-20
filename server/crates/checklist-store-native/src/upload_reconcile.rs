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

mod admission;
mod decide;
mod task;

use admission::{Refused, admit};
use checklist_object_operations::{
    backend::{self, Locator, Maintenance, ObjectProof},
    uploads::{
        CommitOutcome, Pending, lock_commit_scope,
        publication::{attachment_media::SNIFF_BYTES, links::publish},
    },
    versions::{Error, lock_series},
};
use checklist_store_core::{Error as StoreError, Primary};
use checklist_store_events::{EventDraft, finish_transaction};
use decide::{Decision, decide, published_event, quarantine};
use sqlx::{PgConnection, Row};
use uuid::Uuid;

pub use admission::turn;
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

    /// What the storage step read or copied: nothing unless it touched the destination.
    fn moved(&self) -> u64 {
        if self.observed.is_some() {
            self.proof.bytes
        } else {
            0
        }
    }
}

/// The storage step runs between two short admitted transactions; the settlement and its
/// event commit together. Returns whether the upload settled and the bytes storage moved.
async fn reconcile(
    maintenance: &Maintenance,
    primary: &Primary,
    upload: Uuid,
    project: &str,
) -> Result<(bool, u64), Refused> {
    let Some(plan) = prepare(maintenance, primary, upload, project).await? else {
        return Ok((false, 0));
    };
    let mut db = admit(primary).await?;
    let (events, bytes) = settle(&mut db, plan).await.map_err(refusal)?;
    let Some(events) = events else {
        return Ok((false, bytes));
    };
    let finished = finish_transaction(db, events, false).await;
    finished.map_err(Refused::Upload)?;
    Ok((true, bytes))
}

/// Choose the storage step under the commit locks, then run it with no transaction open.
/// `None` when the upload no longer qualifies or has to wait for its expiry.
async fn prepare(
    maintenance: &Maintenance,
    primary: &Primary,
    upload: Uuid,
    project: &str,
) -> Result<Option<Plan>, Refused> {
    let mut db = admit(primary).await?;
    let chosen = choose(&mut db, project, upload).await.map_err(refusal)?;
    db.commit().await.map_err(|error| refusal(error.into()))?;
    let Some((found, step)) = chosen else {
        return Ok(None);
    };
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

/// The settlement's events and the bytes its storage step moved. No events leave the
/// upload for a later turn, or for the replay that readmitted its operation meanwhile.
type Settled = (Option<Vec<EventDraft>>, u64);

async fn settle(db: &mut PgConnection, mut plan: Plan) -> Result<Settled, Error> {
    let Some(found) = locked(db, &plan.project, plan.upload).await? else {
        return Ok((None, plan.moved()));
    };
    if !plan.matches(&found.row) {
        return Ok((None, plan.moved()));
    }
    // A dispatch the copy fence refused (for example a lost issuer) left the upload
    // `copying` before any storage I/O: nothing was read back and nothing is charged.
    if found.row.state == "copying" {
        plan.observed = None;
    }
    let events = apply(db, &plan, &found).await?;
    Ok((events, plan.moved()))
}

async fn apply(
    db: &mut PgConnection,
    plan: &Plan,
    found: &Interrupted,
) -> Result<Option<Vec<EventDraft>>, Error> {
    let (project, observed) = (plan.project.as_str(), plan.observed.as_ref());
    match decide(db, project, &found.row, observed).await? {
        Decision::Defer => Ok(None),
        Decision::Quarantine(reason, cause) => {
            quarantine(db, project, found, (reason, cause), observed).await?;
            Ok(Some(Vec::new()))
        }
        Decision::Publish if !found.may_publish() => Ok(None),
        Decision::Publish => publish_found(db, project, found, plan.head())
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

/// The interrupted upload under the commit locks, and the storage step it needs now.
async fn choose(
    db: &mut PgConnection,
    project: &str,
    upload: Uuid,
) -> Result<Option<(Interrupted, Step)>, Error> {
    let Some(found) = locked(db, project, upload).await? else {
        return Ok(None);
    };
    let step = step(db, project, &found).await?;
    Ok(step.map(|step| (found, step)))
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
fn refusal(error: Error) -> Refused {
    Refused::Upload(match error {
        Error::Store(error) => error.into(),
        Error::Forbidden => StoreError::Fenced,
        Error::Missing => StoreError::NotFound,
        Error::Conflict => StoreError::Conflict,
        _ => StoreError::EffectRequiresReconciliation,
    })
}
