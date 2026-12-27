//! Closed read routes and input shared by the gateway and private server.

mod media_view;
mod query;
mod view;

#[cfg(test)]
mod media_tests;

pub use media_view::{MediaSameAs, MediaSort, MediaView};
pub use query::{QueryError, ReadQuery, TicketFilter, cursor_valid, strong_etag};
pub use view::{PreparedTicketArgs, SourceFilter, View, like_pattern, view_query_input};

use crate::browser_selector;

pub const TARGET_BYTES: usize = 16 * 1024;
pub const MEDIA_FILTER_BYTES: usize = 8 * 1024;
pub const PAGE_BYTES: usize = 4 * 1024 * 1024;
pub const SMALL_PAGE_BYTES: usize = 256 * 1024;
pub const MAX_ROWS: usize = 50;
const MAX_EXAMPLE_ROWS: usize = 8;
/// Checklist web reads at most this many live projects per reader, the same
/// ceiling as the authorization reads (CL-592). The project list is paged by
/// bytes (`PROJECT_PAGE_BYTES`) instead of refusing a reader that holds many.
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
    Epics,
    Project,
    Policy,
    Taxonomy,
    Ticket,
    Attempts,
    Review,
    Relations,
    Attachments,
    History,
    NeedsYou,
    Request,
    RequestAnswers,
    RequestFiles,
    RequestRecipients,
    Roster,
    Agents,
    Received,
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
        .all(|byte| byte.is_ascii_alphanumeric() || b"_~!$&'()+,;=:@.-%".contains(&byte));
    if !allowed {
        return None;
    }
    let decoded = query::decode_component(raw, false).ok()?;
    if matches!(decoded.as_str(), "." | "..") || !id_valid(&decoded) {
        return None;
    }
    let escaped = raw.as_bytes().split(|byte| *byte == b'%').skip(1);
    escaped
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

impl<'a> ReadPath<'a> {
    pub fn recognize(path: &'a str) -> Option<Self> {
        use ReadKind::*;
        let parts: Vec<_> = path.strip_prefix("/v1/")?.split('/').collect();
        let (kind, project, object, item) = match parts.as_slice() {
            ["agents", session, "received"] if segment(session) => {
                (Received, None, Some(*session), None)
            }
            ["projects", project, rest @ ..] if browser_selector::valid(project) => {
                let (kind, object, item) = Self::project_route(rest)?;
                (kind, Some(*project), object, item)
            }
            parts => (Self::global(parts)?, None, None, None),
        };
        Some(Self {
            kind,
            project,
            object,
            item,
        })
    }

    fn global(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        Some(match parts {
            ["projects"] => Projects,
            ["workspace", "bootstrap"] => Bootstrap,
            ["events"] => Events,
            ["integrations"] => Integrations,
            ["tickets"] => Tickets,
            ["workspace"] => NeedsYou,
            ["agents"] => Agents,
            ["agents", "roster"] => Roster,
            _ => return None,
        })
    }

    fn project_route(parts: &[&'a str]) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        Some(match parts {
            ["requests", request, rest @ ..] if segment(request) => {
                (Self::request_section(rest)?, Some(request), None)
            }
            ["tickets", task, rest @ ..] if segment(task) => {
                (Self::section(rest)?, Some(task), None)
            }
            ["media", rest @ ..] => Self::media_route(rest)?,
            rest => (Self::project_surface(rest)?, None, None),
        })
    }

    fn request_section(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        match parts {
            [] => Some(Request),
            ["answers"] => Some(RequestAnswers),
            ["files"] => Some(RequestFiles),
            ["recipients"] => Some(RequestRecipients),
            _ => None,
        }
    }

    fn media_route(parts: &[&'a str]) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        match parts {
            ["types"] => Some((MediaTypes, None, None)),
            ["rounds"] => Some((MediaRounds, None, None)),
            ["rounds", round, rest @ ..] if segment(round) => Self::media_round_route(round, rest),
            _ => None,
        }
    }

    fn media_round_route(
        round: &'a str,
        rest: &[&'a str],
    ) -> Option<(ReadKind, Option<&'a str>, Option<&'a str>)> {
        use ReadKind::*;
        Some(match rest {
            [] => (MediaRoundHeader, Some(round), None),
            ["items"] => (MediaItems, Some(round), None),
            ["counts"] => (MediaItemCounts, Some(round), None),
            ["items", item] if segment(item) => (MediaItemRead, Some(round), Some(item)),
            ["items", item, "examples"] if segment(item) => {
                (MediaExamples, Some(round), Some(item))
            }
            _ => return None,
        })
    }

    fn project_surface(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        Some(match parts {
            [] => Project,
            ["tickets"] => Tickets,
            ["triages"] => Triages,
            ["epics"] => Epics,
            ["policy"] => Policy,
            ["taxonomy"] => Taxonomy,
            ["history"] => History,
            _ => return None,
        })
    }

    fn section(parts: &[&str]) -> Option<ReadKind> {
        use ReadKind::*;
        Some(match parts {
            [] => Ticket,
            ["attempts"] => Attempts,
            ["review"] => Review,
            ["relations"] => Relations,
            ["attachments"] => Attachments,
            _ => return None,
        })
    }
}

impl ReadKind {
    pub fn paged(self) -> bool {
        !matches!(
            self,
            Self::Projects
                | Self::Bootstrap
                | Self::Events
                | Self::Project
                | Self::Policy
                | Self::Taxonomy
                | Self::Ticket
                | Self::Request
                | Self::MediaRoundHeader
                | Self::MediaItemCounts
                | Self::MediaItemRead
        )
    }

    pub fn cacheable(self, query: &ReadQuery) -> bool {
        !matches!(self, Self::Events | Self::Request)
            && !query.has("message_id")
            && !query.has("ids")
    }

    pub fn byte_limit(self, query: &ReadQuery) -> usize {
        match self {
            Self::Roster
            | Self::RequestRecipients
            | Self::Agents
            | Self::MediaTypes
            | Self::MediaRounds
            | Self::MediaItemCounts => SMALL_PAGE_BYTES,
            Self::Received if !query.has("message_id") => SMALL_PAGE_BYTES,
            _ => PAGE_BYTES,
        }
    }

    pub fn max_rows(self) -> usize {
        match self {
            Self::MediaExamples => MAX_EXAMPLE_ROWS,
            _ => MAX_ROWS,
        }
    }
}

pub mod dto;
