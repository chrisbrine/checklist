mod admit;
mod drive;
mod journal;
mod reconcile;
#[cfg(feature = "difftest-fixture")]
mod restore;
mod sweep;

use super::{Error, ScheduledObject};
use crate::{
    backend::Locator,
    backups::{ExactStorage, FileProof, StoredObject},
};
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
}

/// Component-specific proof runs on the same connection as the irreversible
/// admission. The result is a typed reason to retain the exact frozen version.
pub type RecheckExact =
    for<'db> fn(
        &'db mut PgConnection,
        &'db str,
        &'db ExactItem,
        Option<Uuid>,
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
        let Some(object) = current else {
            return Some(("changed", "object_missing"));
        };
        match self {
            Self::Scheduled(item) => object.difference(item),
            Self::Exact(item)
                if item.revision != object.revision
                    || item.size != object.size
                    || item.sha256 != object.sha256
                    || object.state != "available" =>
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
        let sealed = checklist_object_delta::incremental::is_sealed_object_key(
            &self.locator,
            object_id,
            &proof.sha256,
        );
        if !legacy && !sealed {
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
        Ok(FileProof {
            bytes: self.size.try_into().map_err(|_| Error::Unproved)?,
            sha256: self
                .sha256
                .as_slice()
                .try_into()
                .map_err(|_| Error::Unproved)?,
        })
    }

    fn live(&self) -> Result<StoredObject, Error> {
        let locator = Locator::new(&self.bucket, &self.object_key)?;
        if self.provider_version.is_some() || !locator.is_final_managed() {
            return Err(Error::Unproved);
        }
        Ok(StoredObject {
            locator,
            proof: self.proof()?,
        })
    }

    fn difference(&self, item: &ScheduledObject) -> Option<(&'static str, &'static str)> {
        if (
            self.id,
            self.project_id.as_str(),
            self.ticket_id.as_deref(),
            self.revision,
            self.object_version,
            self.policy_revision,
            self.settings_revision,
            self.ticket_revision,
            self.size,
            self.retain_until,
        ) != (
            item.id,
            item.project_id.as_str(),
            Some(item.ticket_id.as_str()),
            item.object_revision,
            item.object_version,
            item.policy_revision,
            item.settings_revision,
            Some(item.ticket_revision),
            item.size,
            Some(item.due_at),
        ) || crate::versions::hash_bytes(&item.sha256)
            .ok()
            .as_ref()
            .map(|h| h.as_slice())
            != Some(self.sha256.as_slice())
            || self.state != "available"
            || !self.closed
        {
            return Some(("changed", "reviewed_state_changed"));
        }
        self.reason.as_deref().map(|reason| match reason {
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
        Ok(Self {
            pool,
            incarnation,
            managed,
            recovery,
        })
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
        if !self.managed.absent(locator).await? {
            return Err(Error::Unproved);
        }
        Ok(())
    }
}
