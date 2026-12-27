//! Browser and owner-web Triage stays/batches, ticket requests/health/earlier-files/sources/submissions
//! and note/delivery read projections (CL-921 / CL-864 T8).

mod batches;
mod deliveries;
mod earlier_files;
mod fence;
mod format;
mod health;
mod health_warnings;
mod notes;
mod paging;
mod requests;
mod sources;
mod stays;
mod submission_parts;
mod submissions;

use crate::fence::{Gate, PreparedRead, TargetCheck};
use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_activity::CursorKey;
use checklist_store_core::Error;
use checklist_store_request_browser::Access as RequestAccess;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub struct RecordScope<'a> {
    pub kind: ReadKind,
    pub project: &'a str,
    pub object: &'a str,
    pub item: Option<&'a str>,
    pub query: &'a ReadQuery,
    pub event_families: &'static [&'static str],
    pub request_access: RequestAccess<'a>,
    pub can_read_agents: bool,
    pub can_read_needs_you: bool,
    pub can_read_tickets: bool,
    pub can_read_detail: bool,
}

pub struct RecordReply {
    pub body: Value,
    pub etag: Option<String>,
    pub not_modified: bool,
}

impl RecordReply {
    pub(crate) fn not_modified(etag: String) -> Self {
        Self {
            body: Value::Null,
            etag: Some(etag),
            not_modified: true,
        }
    }

    pub(crate) fn json(
        scope: &RecordScope<'_>,
        data: Value,
        etag: Option<String>,
    ) -> Result<Self, Error> {
        let wrapped = json!({"data": data});
        if format::json_bytes(&wrapped)? > scope.kind.byte_limit(scope.query) {
            return Err(Error::ResultTooLarge);
        }
        Ok(Self {
            body: wrapped,
            etag,
            not_modified: false,
        })
    }
}

pub fn is_record_kind(kind: ReadKind) -> bool {
    matches!(
        kind,
        ReadKind::TriageStays
            | ReadKind::TriageBatches
            | ReadKind::BatchDetail
            | ReadKind::TicketRequests
            | ReadKind::TicketHealth
            | ReadKind::EarlierFiles
            | ReadKind::TicketSources
            | ReadKind::Submissions
            | ReadKind::SubmissionDetail
            | ReadKind::Note
            | ReadKind::NoteDeliveries
    )
}

pub async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    key: &CursorKey,
    binding: &Value,
    validator: Option<&str>,
) -> Result<RecordReply, Error> {
    use ReadKind::*;
    match scope.kind {
        Note => return notes::read(db, scope).await,
        NoteDeliveries => return deliveries::read(db, scope, key, binding).await,
        TicketSources => return sources::read_list(db, scope, key, binding).await,
        TicketRequests if !scope.can_read_needs_you => return Err(Error::CapabilityForbidden),
        _ => {}
    }
    let target = target_check(scope)?;
    let prep = match fence::prepare_read(db, scope, key, binding, validator, target).await? {
        Gate::NotModified(reply) => return Ok(reply),
        Gate::Continue(prep) => prep,
    };
    dispatch_cached(db, scope, &prep).await
}

fn target_check<'a>(scope: &'a RecordScope<'_>) -> Result<TargetCheck<'a>, Error> {
    use ReadKind::*;
    match scope.kind {
        TriageStays | TriageBatches => Ok(TargetCheck::Triage(scope.object)),
        BatchDetail => Ok(TargetCheck::Batch(scope.object)),
        SubmissionDetail => Ok(TargetCheck::Manifest(
            scope.object,
            scope.item.ok_or(Error::InvalidInput)?,
        )),
        TicketRequests | TicketHealth | EarlierFiles | Submissions => Ok(TargetCheck::None),
        _ => Err(Error::InvalidInput),
    }
}

async fn dispatch_cached(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    use ReadKind::*;
    match scope.kind {
        TriageStays => stays::read(db, scope, prep).await,
        TriageBatches => batches::read_list(db, scope, prep).await,
        BatchDetail => batches::read_detail(db, scope, prep).await,
        TicketRequests => requests::read(db, scope, prep).await,
        TicketHealth => health::read(db, scope, prep).await,
        EarlierFiles => earlier_files::read(db, scope, prep).await,
        Submissions => submissions::read_list(db, scope, prep).await,
        SubmissionDetail => submissions::read_detail(db, scope, prep).await,
        _ => Err(Error::InvalidInput),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn record_kind_set_covers_all_eleven_new_reads() {
        for kind in [
            ReadKind::TriageStays,
            ReadKind::TriageBatches,
            ReadKind::BatchDetail,
            ReadKind::TicketRequests,
            ReadKind::TicketHealth,
            ReadKind::EarlierFiles,
            ReadKind::TicketSources,
            ReadKind::Submissions,
            ReadKind::SubmissionDetail,
            ReadKind::Note,
            ReadKind::NoteDeliveries,
        ] {
            assert!(is_record_kind(kind), "{kind:?}");
        }
        for kind in [
            ReadKind::Tickets,
            ReadKind::Ticket,
            ReadKind::Triages,
            ReadKind::Epics,
            ReadKind::History,
            ReadKind::Request,
            ReadKind::MediaTypes,
        ] {
            assert!(!is_record_kind(kind), "{kind:?}");
        }
    }
}
