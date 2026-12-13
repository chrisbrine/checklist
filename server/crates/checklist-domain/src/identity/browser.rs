use crate::browser_write::BrowserAction;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserCapability {
    AgentsRead,
    EpicsRead,
    EventsRead,
    HumanRequestAnswer,
    HumanRequestCancel,
    HumanRequestSnooze,
    MediaRead,
    MessageSend,
    NeedsYouRead,
    ProjectsRead,
    TicketDetailRead,
    TicketsRead,
}

impl BrowserCapability {
    /// Every browser capability, in canonical order. Checklist web holds all of
    /// them on every project, as the Mac app does (owner direction, 13 December
    /// 2026: "I want the browser to see the same things as the Mac app").
    pub const ALL: [Self; 12] = [
        Self::AgentsRead,
        Self::EpicsRead,
        Self::EventsRead,
        Self::HumanRequestAnswer,
        Self::HumanRequestCancel,
        Self::HumanRequestSnooze,
        Self::MediaRead,
        Self::MessageSend,
        Self::NeedsYouRead,
        Self::ProjectsRead,
        Self::TicketDetailRead,
        Self::TicketsRead,
    ];

    fn for_write(action: BrowserAction) -> Self {
        match action {
            BrowserAction::HumanRequestAnswer => Self::HumanRequestAnswer,
            BrowserAction::HumanRequestCancel => Self::HumanRequestCancel,
            BrowserAction::HumanRequestSnooze => Self::HumanRequestSnooze,
            BrowserAction::MessageSend => Self::MessageSend,
        }
    }

    pub fn allows_write(capabilities: &[Self], action: BrowserAction) -> bool {
        capabilities.contains(&Self::ProjectsRead)
            && capabilities.contains(&Self::for_write(action))
            && match action {
                BrowserAction::MessageSend => {
                    capabilities.contains(&Self::TicketDetailRead)
                        || capabilities.contains(&Self::AgentsRead)
                }
                _ => capabilities.contains(&Self::NeedsYouRead),
            }
    }
}

/// Checklist web reads at most this many live projects per reader, those it
/// can stream first, then the newest. It equals the authorization-read ceiling
/// (2,048 projects), so the web sees every project the Mac app sees (CL-592).
/// Grant reads, event coverage, the operator scope commands and the web
/// frontend's page scope share the bound; the project list is paged by bytes.
/// Further projects stay granted but hidden from the web (CL-591).
pub const BROWSER_PROJECT_LIMIT: usize = crate::protocol::MAX_PROJECTS;

pub fn browser_capabilities_valid(capabilities: &[BrowserCapability]) -> bool {
    let unique: BTreeSet<_> = capabilities.iter().copied().collect();
    unique.len() == capabilities.len() && unique.contains(&BrowserCapability::ProjectsRead)
}

pub fn browser_issuer_valid(issuer: &str) -> bool {
    Uuid::parse_str(issuer).is_ok_and(|id| !id.is_nil() && id.to_string() == issuer)
}

pub fn browser_login_valid(login: &str) -> bool {
    (1..=128).contains(&login.len()) && login.bytes().all(|b| b.is_ascii_graphic() && b != b',')
}

#[cfg(test)]
mod tests {
    use super::{BrowserCapability::*, *};

    #[test]
    fn browser_grants_require_projects_and_unique_closed_capabilities() {
        assert!(browser_capabilities_valid(&[
            ProjectsRead,
            TicketsRead,
            EventsRead
        ]));
        assert!(!browser_capabilities_valid(&[]));
        assert!(!browser_capabilities_valid(&[TicketsRead, EventsRead]));
        assert!(!browser_capabilities_valid(&[ProjectsRead, ProjectsRead]));
        for bad in [r#""full""#, r#""*""#] {
            assert!(serde_json::from_str::<BrowserCapability>(bad).is_err());
        }
        assert!(browser_capabilities_valid(&BrowserCapability::ALL));
        assert!(BrowserCapability::ALL.is_sorted());
    }
}
