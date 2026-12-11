use axum::http::Method;
use checklist_domain::identity::BrowserCapability;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserRoute {
    Read(BrowserReadRoute, BrowserCapability),
    PairChallenge,
    PairFinish,
    RefreshChallenge,
    RefreshFinish,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserReadRoute {
    Projects,
    Bootstrap,
    Tickets,
    Events,
}

const BROWSER_ROUTES: &[(&str, &str, BrowserRoute)] = &[
    (
        "GET",
        "/v1/projects",
        BrowserRoute::Read(BrowserReadRoute::Projects, BrowserCapability::ProjectsRead),
    ),
    (
        "GET",
        "/v1/workspace/bootstrap",
        BrowserRoute::Read(BrowserReadRoute::Bootstrap, BrowserCapability::ProjectsRead),
    ),
    (
        "GET",
        "/v1/events",
        BrowserRoute::Read(BrowserReadRoute::Events, BrowserCapability::EventsRead),
    ),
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

fn tickets_path(path: &str) -> bool {
    path.strip_prefix("/v1/projects/")
        .and_then(|rest| rest.strip_suffix("/tickets"))
        .is_some_and(checklist_domain::browser_selector::valid)
}

impl BrowserRoute {
    pub fn recognize(method: &Method, path: &str) -> Option<Self> {
        if *method == Method::GET && tickets_path(path) {
            return Some(Self::Read(
                BrowserReadRoute::Tickets,
                BrowserCapability::TicketsRead,
            ));
        }
        BROWSER_ROUTES
            .iter()
            .find(|(verb, template, _)| {
                method == *verb && crate::base::target::path_matches(template, path)
            })
            .map(|(_, _, route)| *route)
    }
}
