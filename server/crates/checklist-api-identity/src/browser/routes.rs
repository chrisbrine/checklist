use axum::http::Method;
use checklist_domain::{browser_media, browser_selector, identity::BrowserCapability};
use checklist_store_runtime::identity::browser_protocol::{ReadKind, ReadPath};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserRoute {
    Read(BrowserReadRoute, BrowserCapability),
    Media,
    PairChallenge,
    PairFinish,
    RefreshChallenge,
    RefreshFinish,
}

pub use checklist_store_runtime::identity::browser_protocol::ReadKind as BrowserReadRoute;

const BROWSER_ROUTES: &[(&str, &str, BrowserRoute)] = &[
    (
        "POST",
        "/v1/auth/browser/pair/challenge",
        BrowserRoute::PairChallenge,
    ),
    (
        "POST",
        "/v1/auth/browser/pair/finish",
        BrowserRoute::PairFinish,
    ),
    (
        "POST",
        "/v1/auth/browser/token/challenge",
        BrowserRoute::RefreshChallenge,
    ),
    (
        "POST",
        "/v1/auth/browser/token/refresh",
        BrowserRoute::RefreshFinish,
    ),
];

impl BrowserRoute {
    pub fn recognize(method: &Method, path: &str) -> Option<Self> {
        if media_pair(method, path) {
            return Some(Self::Media);
        }
        if *method == Method::GET {
            let kind = ReadPath::recognize(path)?.kind;
            return Some(Self::Read(kind, capability(kind)));
        }
        BROWSER_ROUTES
            .iter()
            .find(|(verb, template, _)| {
                method == *verb && crate::base::target::path_matches(template, path)
            })
            .map(|(_, _, route)| *route)
    }
}

fn media_pair(method: &Method, path: &str) -> bool {
    match *method {
        Method::GET => path
            .strip_prefix("/v1/projects/")
            .and_then(|path| path.strip_suffix("/icon/lease"))
            .is_some_and(browser_selector::valid),
        Method::POST => matches!(
            path,
            browser_media::RESOLVE
                | browser_media::AUTHORITY
                | browser_media::RELEASE
                | browser_media::ATTACHMENT
                | browser_media::ORIGINAL
        ),
        _ => false,
    }
}

fn capability(kind: ReadKind) -> BrowserCapability {
    use BrowserCapability::*;
    use ReadKind::*;
    match kind {
        Projects | Bootstrap | Project | Policy | Taxonomy => ProjectsRead,
        Tickets | Triages => TicketsRead,
        Events => EventsRead,
        Epics => EpicsRead,
        Ticket | Attempts | Review | Relations | Attachments | History => TicketDetailRead,
        NeedsYou | Request => NeedsYouRead,
        Roster | Agents | Received => AgentsRead,
    }
}
