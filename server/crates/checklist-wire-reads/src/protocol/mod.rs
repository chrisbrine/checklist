//! Closed read routes and input shared by the gateway and private server.

mod media_view;
mod paths;
mod query;
mod validate;
mod view;
mod workspace_query;

#[cfg(test)]
mod media_tests;
#[cfg(test)]
mod ticket_tests;
#[cfg(test)]
mod workspace_tests;

pub use media_view::{MediaSameAs, MediaSort, MediaView};
pub use query::{QueryError, ReadQuery, TicketFilter, cursor_valid, strong_etag};
pub use validate::{
    AllowedProjects, bounded_unique, clear_stored_projects, decimal_u64, decode_envelope,
    decode_envelope_with_scope, digest_valid, optional_id, pagination_valid, revision_valid,
    scope_includes, scope_projects_valid, set_stored_projects, unique_items,
};
pub use view::{PreparedTicketArgs, SourceFilter, View, like_pattern, view_query_input};
pub use workspace_query::{OVERVIEW_SURFACES, overview_surface_valid, since_valid};

use crate::browser_selector;

pub const TARGET_BYTES: usize = 16 * 1024;
pub const MEDIA_FILTER_BYTES: usize = 8 * 1024;
pub const PAGE_BYTES: usize = 4 * 1024 * 1024;
pub const SMALL_PAGE_BYTES: usize = 256 * 1024;
pub const MAX_ROWS: usize = 50;
const MAX_EXAMPLE_ROWS: usize = 8;
/// Checklist web reads at most this many live projects per reader, the same
/// ceiling as the authorization reads (CL-592).
pub const MAX_PROJECTS: usize = 2048;
/// One project list page keeps its rows within this many bytes, leaving the
/// rest of `PAGE_BYTES` for the envelope and the bootstrap event cursor.
pub const PROJECT_PAGE_BYTES: usize = PAGE_BYTES - 64 * 1024;

#[derive(Clone, Copy, Debug, Eq, PartialEq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ReadKind {
    Projects,
    Bootstrap,
    Events,
    Integrations,
    Tickets,
    Triages,
    TriageStays,
    TriageBatches,
    BatchDetail,
    Epics,
    Project,
    Policy,
    Taxonomy,
    Ticket,
    Attempts,
    Review,
    Relations,
    Attachments,
    TicketRequests,
    TicketHealth,
    EarlierFiles,
    TicketSources,
    Submissions,
    SubmissionDetail,
    History,
    Note,
    NoteDeliveries,
    NeedsYou,
    Request,
    RequestAnswers,
    RequestFiles,
    RequestRecipients,
    Roster,
    Agents,
    Received,
    WorkspaceActivity,
    WorkspaceOverview,
    WorkspaceOverviewSummary,
    MediaTypes,
    MediaRounds,
    MediaRoundHeader,
    MediaItems,
    MediaItemCounts,
    MediaItemRead,
    MediaExamples,
}

#[derive(Clone, Copy, Debug)]
pub struct ReadPath<'a> {
    pub kind: ReadKind,
    pub project: Option<&'a str>,
    pub object: Option<&'a str>,
    pub item: Option<&'a str>,
}

pub fn id_valid(id: &str) -> bool {
    browser_selector::identifier_valid(id)
}

pub fn path_id(raw: &str) -> Option<String> {
    let allowed = raw
        .bytes()
        .all(|b| b.is_ascii_alphanumeric() || b"_~!$&'()+,;=:@.-%".contains(&b));
    if !allowed {
        return None;
    }
    let decoded = query::decode_component(raw, false).ok()?;
    if matches!(decoded.as_str(), "." | "..") || !id_valid(&decoded) {
        return None;
    }
    raw.as_bytes()
        .split(|b| *b == b'%')
        .skip(1)
        .map(|rest| rest.get(..2))
        .all(|hex| {
            hex == Some(b"20")
                || matches!(
                    hex,
                    Some([b'8'..=b'9' | b'A'..=b'F', b'0'..=b'9' | b'A'..=b'F'])
                )
        })
        .then_some(decoded)
}

fn segment(id: &str) -> bool {
    path_id(id).is_some()
}

const NOT_PAGED: &[ReadKind] = &[
    ReadKind::Projects,
    ReadKind::Bootstrap,
    ReadKind::Events,
    ReadKind::Project,
    ReadKind::Policy,
    ReadKind::Taxonomy,
    ReadKind::Ticket,
    ReadKind::BatchDetail,
    ReadKind::TicketHealth,
    ReadKind::SubmissionDetail,
    ReadKind::Note,
    ReadKind::Request,
    ReadKind::MediaRoundHeader,
    ReadKind::MediaItemCounts,
    ReadKind::MediaItemRead,
];

const SMALL_PAGES: &[ReadKind] = &[
    ReadKind::Roster,
    ReadKind::RequestRecipients,
    ReadKind::Agents,
    ReadKind::TriageStays,
    ReadKind::TriageBatches,
    ReadKind::TicketRequests,
    ReadKind::EarlierFiles,
    ReadKind::TicketSources,
    ReadKind::NoteDeliveries,
    ReadKind::MediaTypes,
    ReadKind::MediaRounds,
    ReadKind::MediaItemCounts,
];

impl ReadKind {
    pub fn paged(self) -> bool {
        !NOT_PAGED.contains(&self)
    }

    pub fn cacheable(self, query: &ReadQuery) -> bool {
        !matches!(
            self,
            Self::Events
                | Self::Request
                | Self::TicketSources
                | Self::Note
                | Self::NoteDeliveries
                | Self::WorkspaceActivity
                | Self::WorkspaceOverview
                | Self::WorkspaceOverviewSummary
        ) && !query.has("message_id")
            && !query.has("ids")
    }

    pub fn byte_limit(self, query: &ReadQuery) -> usize {
        if SMALL_PAGES.contains(&self) || (self == Self::Received && !query.has("message_id")) {
            SMALL_PAGE_BYTES
        } else {
            PAGE_BYTES
        }
    }

    pub fn max_rows(self) -> usize {
        if self == Self::MediaExamples {
            MAX_EXAMPLE_ROWS
        } else {
            MAX_ROWS
        }
    }
}

pub mod dto;
