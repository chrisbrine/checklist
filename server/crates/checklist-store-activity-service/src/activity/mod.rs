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
    ActivityRequest, ActivitySubject, AuthorizeActivity, ChangesCursorOrigin, ChangesReadQuery,
    ChangesScopeTarget, Coverage, Cursor, CursorKey, EventPage, HistoryQuery, HistorySubject,
    ObservedEvents, SnapshotWindow, Start, StreamWakeScope,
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

use checklist_store_core::Error;
use sqlx::PgConnection;

const PAGE_ROWS: i64 = 200;
const PAGE_BYTES: usize = 256 * 1024;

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
