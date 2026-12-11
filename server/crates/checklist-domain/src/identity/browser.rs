use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use uuid::Uuid;

#[derive(Clone, Copy, Debug, Deserialize, Eq, Ord, PartialEq, PartialOrd, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum BrowserCapability {
    AgentsRead,
    EpicsRead,
    EventsRead,
    MediaRead,
    NeedsYouRead,
    ProjectsRead,
    TicketDetailRead,
    TicketsRead,
}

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
    }
}
