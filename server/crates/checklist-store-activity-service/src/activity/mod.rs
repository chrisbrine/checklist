//! Snapshot-authorized activity projections and transactional advisory observations.

mod browser;
mod changes;
mod health;
mod history;
mod stream;

pub use changes::{
    ChangesQuery, activity_changes, activity_changes_anchored, attach_checkpoint_changes,
    mint_changes_continuation, summarize_resume_changes,
};

pub use checklist_store_activity::{
    ChangesCursorOrigin, ChangesReadQuery, ChangesScopeTarget, Cursor, CursorKey, EventPage,
    HistoryQuery, HistorySubject, ObservedEvents, SnapshotWindow, Start, StreamWakeScope,
};
pub use health::{
    HealthAnswer, HealthFacts, HealthLookup, HealthNotes, HealthObservation, HealthTarget,
    Progress, health_get, health_respond, observe_activity_health, reconcile_health_reply,
    try_observe_activity_health, validate_settings,
};
pub use history::activity_history;
pub use stream::{
    Bootstrap, activity_events, check_activity_output, check_activity_transport,
    prepare_activity_bootstrap, prepare_covered_bootstrap,
};

use checklist_store_core::{Error, Identity};

use checklist_domain::identity::{Audience, identifier_valid};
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

#[derive(Clone)]
pub struct Coverage {
    subject: ActivitySubject,
    projects: Vec<(String, i64)>,
    /// Include designation identity, its grant generation and its home grant
    /// if it contributes to the effective coverage.
    designation: Option<(uuid::Uuid, i64, i64)>,
    browser: Option<browser::BrowserCoverage>,
}

impl Coverage {
    pub fn subject(&self) -> &ActivitySubject {
        &self.subject
    }

    pub fn project_ids(&self) -> Vec<&str> {
        self.projects.iter().map(|(id, _)| id.as_str()).collect()
    }

    pub fn new(
        subject: ActivitySubject,
        mut projects: Vec<(String, i64)>,
        designation: Option<(uuid::Uuid, i64, i64)>,
    ) -> Result<Self, Error> {
        if subject.audience() == Audience::Browser {
            return Err(Error::Unauthorized);
        }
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
            browser: None,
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
        if self.subject.authority_epoch() == epoch {
            Ok(())
        } else {
            Err(Error::Unauthorized)
        }
    }

    pub fn binding(&self, identity: Identity) -> Value {
        let mut binding = json!([
            identity.server_id,
            identity.incarnation,
            self.subject.authority_epoch(),
            self.subject.audience(),
            self.subject.issuer_id(),
            self.subject.generation(),
            self.projects,
            self.designation
        ]);
        if let Some(browser) = &self.browser {
            binding = json!([binding, browser]);
        }
        binding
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

    fn snapshot(&self) -> SnapshotWindow {
        SnapshotWindow {
            floor: self.floor,
            head: self.head,
            epoch: self.epoch,
            now: self.now,
        }
    }
}

/// Data captured by the trusted credential boundary for activity evaluation.
#[derive(Clone)]
pub struct ActivitySubject {
    pub audience: Audience,
    pub id: String,
    pub principal: String,
    pub generation: i64,
    pub epoch: i64,
}
impl ActivitySubject {
    fn audience(&self) -> Audience {
        self.audience
    }
    fn issuer_id(&self) -> &str {
        &self.id
    }
    fn principal(&self) -> &str {
        &self.principal
    }
    fn generation(&self) -> i64 {
        self.generation
    }
    fn authority_epoch(&self) -> i64 {
        self.epoch
    }
}
