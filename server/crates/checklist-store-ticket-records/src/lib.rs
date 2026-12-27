//! Browser and owner-web Triage stays/batches, ticket requests/health/earlier-files/sources/submissions
//! and note/delivery read projections (CL-913 T0 scaffold; T8 implements each arm).

use checklist_domain::protocol::{ReadKind, ReadQuery};
use checklist_store_activity::CursorKey;
use checklist_store_core::Error;
use checklist_store_request_browser::Access as RequestAccess;
use serde_json::Value;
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
    let _ = (
        db,
        key,
        binding,
        validator,
        scope.project,
        scope.object,
        scope.item,
        scope.query,
        scope.event_families,
        &scope.request_access,
        scope.can_read_agents,
        scope.can_read_needs_you,
        scope.can_read_tickets,
        scope.can_read_detail,
    );
    use ReadKind::*;
    match scope.kind {
        TriageStays => Err(Error::InvalidInput),
        TriageBatches => Err(Error::InvalidInput),
        BatchDetail => Err(Error::InvalidInput),
        TicketRequests => Err(Error::InvalidInput),
        TicketHealth => Err(Error::InvalidInput),
        EarlierFiles => Err(Error::InvalidInput),
        TicketSources => Err(Error::InvalidInput),
        Submissions => Err(Error::InvalidInput),
        SubmissionDetail => Err(Error::InvalidInput),
        Note => Err(Error::InvalidInput),
        NoteDeliveries => Err(Error::InvalidInput),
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
