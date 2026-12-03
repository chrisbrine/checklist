//! Snapshot-authorized activity projections and transactional advisory observations.

mod health;
mod history;
mod stream;

pub use health::{
    HealthAnswer, HealthFacts, HealthLookup, HealthTarget, Progress, health_get, health_respond,
    reconcile_health_reply, validate_settings,
};
pub use history::{HistoryQuery, HistorySubject};
pub use stream::{EventPage, Start};

use crate::{Error, base::Identity, identity::Subject};
use checklist_domain::identity::{Audience, Digest, identifier_valid};
use serde_json::{Value, json};
use sqlx::PgConnection;

const PAGE_ROWS: i64 = 200;
const PAGE_BYTES: usize = 256 * 1024;
const MAX_PROJECTS: usize = 2048;

/// 3I authenticates the presented credential and resolves current capability,
/// grant and designation coverage in the supplied primary snapshot.
pub trait AuthorizeActivity: Send + Sync {
    fn authorize(
        &self,
        db: &mut PgConnection,
        request: ActivityRequest<'_>,
    ) -> impl Future<Output = Result<Coverage, Error>> + Send;
}

#[derive(Clone, Copy)]
pub struct ActivityRequest<'a> {
    pub method: &'static str,
    pub project: Option<&'a str>,
}

pub struct Coverage {
    subject: Subject,
    projects: Vec<(String, i64)>,
    /// Include designation identity, its grant generation and its home grant
    /// if it contributes to the effective coverage.
    designation: Option<(uuid::Uuid, i64, i64)>,
}

impl Coverage {
    pub(crate) fn project_ids(&self) -> Vec<&str> {
        self.projects.iter().map(|(id, _)| id.as_str()).collect()
    }

    pub fn new(
        subject: Subject,
        mut projects: Vec<(String, i64)>,
        designation: Option<(uuid::Uuid, i64, i64)>,
    ) -> Result<Self, Error> {
        if projects.len() > MAX_PROJECTS {
            return Err(Error::Conflict);
        }
        projects.sort_unstable_by(|a, b| a.0.cmp(&b.0));
        if projects
            .iter()
            .any(|(id, generation)| !identifier_valid(id) || *generation < 1)
            || projects.windows(2).any(|pair| pair[0].0 == pair[1].0)
            || (designation.is_some() && subject.audience() != Audience::Agent)
        {
            return Err(Error::Unauthorized);
        }
        Ok(Self {
            subject,
            projects,
            designation,
        })
    }

    fn includes(&self, project: &str) -> bool {
        self.projects
            .binary_search_by(|p| p.0.as_str().cmp(project))
            .is_ok()
    }

    fn owner(&self) -> bool {
        self.subject.audience() == Audience::Owner
    }

    fn check_subject(&self, epoch: i64) -> Result<(), Error> {
        if self.subject.epoch == epoch {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub(crate) fn binding(&self, identity: Identity) -> Value {
        json!([
            identity.server_id,
            identity.incarnation,
            self.subject.epoch,
            self.subject.audience(),
            self.subject.issuer_id(),
            self.subject.generation,
            self.projects,
            self.designation
        ])
    }
}

/// The caller supplies a purpose-specific key from outside the database.
#[derive(Clone)]
pub struct CursorKey {
    version: u32,
    bytes: [u8; 32],
}

impl CursorKey {
    pub fn new(version: u32, bytes: [u8; 32]) -> Self {
        Self { version, bytes }
    }
}

struct Cursor<'a> {
    key: &'a CursorKey,
    binding: String,
    now: i64,
}

impl<'a> Cursor<'a> {
    fn new(
        key: &'a CursorKey,
        now: i64,
        purpose: &str,
        authority: &Value,
        query: &Value,
    ) -> Result<Self, Error> {
        let binding = Digest::canonical(&(
            "checklist:activity:v1",
            key.version,
            purpose,
            authority,
            query,
        ))?;
        Ok(Self {
            key,
            binding: binding.to_string(),
            now,
        })
    }

    fn seal(&self, sequence: i64) -> Result<String, Error> {
        crate::tickets::seal_page(sequence, &self.binding, self.now, &self.key.bytes)
    }

    fn open(&self, token: &str) -> Result<i64, Error> {
        crate::tickets::open_page(token, &self.binding, self.now, &self.key.bytes)
    }
}

#[derive(sqlx::FromRow)]
struct Window {
    floor: i64,
    head: i64,
    epoch: i64,
    now: i64,
}

impl Window {
    async fn read(db: &mut PgConnection) -> Result<Self, Error> {
        Ok(sqlx::query_as(
            "SELECT event_floor AS floor,event_head AS head,event_window_epoch AS epoch,
             floor(EXTRACT(EPOCH FROM statement_timestamp()))::bigint AS now
             FROM checklist.installation",
        )
        .fetch_one(db)
        .await?)
    }
}
