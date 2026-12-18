mod admit;
mod drive;
mod journal;
mod reconcile;
#[cfg(feature = "difftest-fixture")]
mod restore;
mod sweep;

use super::{Error, ScheduledObject};
use crate::backend::Locator;
use crate::backups::{ExactStorage, FileProof, StoredObject};
use checklist_object_delta::incremental::is_sealed_object_key;
use sqlx::{PgConnection, PgPool, types::Json};
use time::OffsetDateTime;
use uuid::Uuid;

/// The dispatcher supplies the exact shared queue claim, including the epoch.
#[derive(Clone, Copy)]
pub struct WorkerPermit {
    pub job_id: Uuid,
    pub owner: Uuid,
    pub epoch: i64,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Step {
    Recorded,
    Admitted,
    Finished,
}

#[derive(sqlx::FromRow)]
pub struct ExactItem {
    pub project_id: String,
    pub cause: String,
    pub object_id: Uuid,
    ticket_id: Option<String>,
    section: String,
    ordinal: i64,
    revision: i64,
    size: i64,
    sha256: Vec<u8>,
    pub(super) admitted: bool,
}

/// Opaque domain prescan computed before `epic_reference_fence FOR UPDATE`.
pub type ExactPrescan = Box<dyn std::any::Any + Send + Sync>;

pub enum RecheckCall<'a> {
    Prescan(&'a mut Option<ExactPrescan>),
    Fenced(Option<Uuid>, Option<&'a (dyn std::any::Any + Send + Sync)>),
}

/// Component-specific proof runs on the same connection as the irreversible
/// admission, with an optional unlocked snapshot prescan beforehand.
pub type RecheckExact =
    for<'db> fn(
        &'db mut PgConnection,
        &'db str,
        &'db ExactItem,
        RecheckCall<'db>,
    ) -> futures_util::future::BoxFuture<'db, Result<Option<&'static str>, Error>>;

enum Item {
    Scheduled(ScheduledObject),
    Exact(ExactItem),
}

impl Item {
    fn id(&self) -> Uuid {
        match self {
            Self::Scheduled(item) => item.id,
            Self::Exact(item) => item.object_id,
        }
    }

    fn scope(&self) -> (&str, Option<&str>) {
        match self {
            Self::Scheduled(item) => (&item.project_id, Some(&item.ticket_id)),
            Self::Exact(item) => (&item.project_id, item.ticket_id.as_deref()),
        }
    }

    fn difference(&self, current: Option<&ObjectRow>) -> Option<(&'static str, &'static str)> {
        let Some(o) = current else {
            return Some(("changed", "object_missing"));
        };
        match self {
            Self::Scheduled(item) => o.difference(item),
            Self::Exact(i)
                if (i.revision, i.size, i.sha256.as_slice(), "available")
                    != (o.revision, o.size, o.sha256.as_slice(), o.state.as_str()) =>
            {
                Some(("changed", "reviewed_state_changed"))
            }
            Self::Exact(_) => None,
        }
    }
}

pub struct Cleanup {
    pool: PgPool,
    incarnation: Uuid,
    managed: ExactStorage,
    recovery: ExactStorage,
}

/// Independent keysets let held Trash and failed abandoned copies wait for the
/// next cycle without keeping a later eligible item from being checked.
#[derive(Default)]
pub struct Sweep {
    trash: Option<(OffsetDateTime, Uuid)>,
    abandoned: Option<(OffsetDateTime, Uuid)>,
}

#[derive(sqlx::FromRow)]
struct ObjectRow {
    id: Uuid,
    project_id: String,
    ticket_id: Option<String>,
    revision: i64,
    object_version: i64,
    policy_revision: i64,
    settings_revision: i64,
    ticket_revision: Option<i64>,
    size: i64,
    sha256: Vec<u8>,
    bucket: String,
    object_key: String,
    provider_version: Option<String>,
    state: String,
    retain_until: Option<OffsetDateTime>,
    closed: bool,
    reason: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Intent {
    id: Uuid,
    object_id: Uuid,
    live_revision: i64,
    live_locator: Json<Locator>,
    trash_locator: Json<Locator>,
    state: String,
    cleanup_worker_id: Option<Uuid>,
    backup_id: Option<String>,
}

#[derive(sqlx::FromRow)]
struct Backup {
    backup_id: String,
    bucket: String,
    locator: String,
}

impl Backup {
    fn bytes(&self, object_id: Uuid, proof: FileProof) -> Result<StoredObject, Error> {
        let legacy = self
            .locator
            .starts_with(&format!("system/backups/{}/managed/", self.backup_id));
        if !legacy && !is_sealed_object_key(&self.locator, object_id, &proof.sha256) {
            return Err(Error::Unproved);
        }
        Ok(StoredObject {
            locator: Locator::new(&self.bucket, &self.locator)?,
            proof,
        })
    }
}

impl ObjectRow {
    fn proof(&self) -> Result<FileProof, Error> {
        let bytes = self.size.try_into().map_err(|_| Error::Unproved)?;
        let sha256 = self
            .sha256
            .as_slice()
            .try_into()
            .map_err(|_| Error::Unproved)?;
        Ok(FileProof { bytes, sha256 })
    }

    fn live(&self) -> Result<StoredObject, Error> {
        let locator = Locator::new(&self.bucket, &self.object_key)?;
        if self.provider_version.is_some() || !locator.is_final_managed() {
            return Err(Error::Unproved);
        }
        let proof = self.proof()?;
        Ok(StoredObject { locator, proof })
    }

    fn difference(&self, i: &ScheduledObject) -> Option<(&'static str, &'static str)> {
        let s = self;
        let a = (s.id, s.project_id.as_str(), s.ticket_id.as_deref());
        let b = (i.id, i.project_id.as_str(), Some(i.ticket_id.as_str()));
        let c = (
            s.revision,
            s.object_version,
            s.policy_revision,
            s.settings_revision,
        );
        let d = (
            i.object_revision,
            i.object_version,
            i.policy_revision,
            i.settings_revision,
        );
        let e = (s.ticket_revision, s.size, s.retain_until);
        let f = (Some(i.ticket_revision), i.size, Some(i.due_at));
        let same = (a, c, e) == (b, d, f);
        let hash_ok = crate::versions::hash_bytes(&i.sha256)
            .is_ok_and(|h| h.as_slice() == s.sha256.as_slice());
        if !same || !hash_ok || s.state != "available" || !s.closed {
            return Some(("changed", "reviewed_state_changed"));
        }
        s.reason.as_deref().map(|reason| match reason {
            "active_hold" | "active_reader" => ("newly_held", "active_hold"),
            "backup_required" => ("newly_held", "backup_required"),
            "ticket_work_pending" => ("newly_held", "pending_check"),
            "active_reference" | "retained_reference" | "reference_unproved" => {
                ("newly_held", "reference_protection")
            }
            _ => ("skipped", "not_eligible"),
        })
    }
}

impl Cleanup {
    pub fn new(
        pool: PgPool,
        incarnation: Uuid,
        managed: ExactStorage,
        recovery: ExactStorage,
    ) -> Result<Self, Error> {
        if managed.bucket() == recovery.bucket() {
            return Err(Error::Forbidden);
        }
        let cleanup = Self {
            pool,
            incarnation,
            managed,
            recovery,
        };
        Ok(cleanup)
    }

    /// Advance one item or reconcile one admitted effect. A return after
    /// admission leaves a durable restart point, with the source and proof fenced.
    pub async fn step(&self, permit: WorkerPermit) -> Result<Step, Error> {
        self.drive(permit, None).await
    }

    pub async fn step_exact(
        &self,
        permit: WorkerPermit,
        recheck: RecheckExact,
    ) -> Result<Step, Error> {
        self.drive(permit, Some(recheck)).await
    }

    async fn remove_then_prove_absent(&self, locator: &Locator) -> Result<(), Error> {
        if !self.managed.absent(locator).await? {
            self.managed.remove(locator).await?;
        }
        let absent = self.managed.absent(locator).await?;
        absent.then_some(()).ok_or(Error::Unproved)
    }
}
