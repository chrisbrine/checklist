use axum::http::Method;
use checklist_domain::{browser_media, browser_selector, identity::BrowserCapability};
use checklist_store_runtime::identity::browser_protocol::{ReadKind, ReadPath};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum BrowserRoute {
    Read(BrowserReadRoute, BrowserCapability),
    Integrations,
    Media,
    PairChallenge,
    PairFinish,
    RefreshChallenge,
    RefreshFinish,
}

pub use checklist_store_runtime::identity::browser_protocol::ReadKind as BrowserReadRoute;

macro_rules! read_paths {
    ($prefix:literal; $($path:literal),+ $(,)?) => {
        pub(super) const OWNER_WEB_PREFIX: &str = $prefix;
        pub(super) const RICH_READ_PATHS: &[&str] = &[$($path),+];
        pub const OWNER_WEB_GET_PATHS: &[&str] = &[
            concat!($prefix, "/v1/projects"),
            concat!($prefix, "/v1/workspace/bootstrap"),
            $(concat!($prefix, $path)),+
        ];
    }
}

read_paths! {
    "/v1/owner/web";
    "/v1/tickets",
    "/v1/projects/{p}",
    "/v1/projects/{p}/tickets",
    "/v1/projects/{p}/triages",
    "/v1/projects/{p}/triages/{g}/stays",
    "/v1/projects/{p}/triages/{g}/batches",
    "/v1/projects/{p}/batches/{b}",
    "/v1/projects/{p}/epics",
    "/v1/projects/{p}/policy",
    "/v1/projects/{p}/taxonomy",
    "/v1/projects/{p}/tickets/{t}",
    "/v1/projects/{p}/tickets/{t}/attempts",
    "/v1/projects/{p}/tickets/{t}/review",
    "/v1/projects/{p}/tickets/{t}/relations",
    "/v1/projects/{p}/tickets/{t}/attachments",
    "/v1/projects/{p}/tickets/{t}/requests",
    "/v1/projects/{p}/tickets/{t}/health",
    "/v1/projects/{p}/tickets/{t}/earlier-files",
    "/v1/projects/{p}/tickets/{t}/sources",
    "/v1/projects/{p}/tickets/{t}/submissions",
    "/v1/projects/{p}/tickets/{t}/submissions/{m}",
    "/v1/projects/{p}/history",
    "/v1/projects/{p}/messages/{m}",
    "/v1/projects/{p}/messages/{m}/deliveries",
    "/v1/workspace",
    "/v1/workspace/activity",
    "/v1/workspace/overview",
    "/v1/workspace/overview/summary",
    "/v1/projects/{p}/requests/{r}",
    "/v1/projects/{p}/requests/{r}/answers",
    "/v1/projects/{p}/requests/{r}/files",
    "/v1/projects/{p}/requests/{r}/recipients",
    "/v1/agents",
    "/v1/agents/roster",
    "/v1/agents/{s}/received",
    "/v1/projects/{p}/media/types",
    "/v1/projects/{p}/media/rounds",
    "/v1/projects/{p}/media/rounds/{r}",
    "/v1/projects/{p}/media/rounds/{r}/items",
    "/v1/projects/{p}/media/rounds/{r}/counts",
    "/v1/projects/{p}/media/rounds/{r}/items/{i}",
    "/v1/projects/{p}/media/rounds/{r}/items/{i}/examples",
}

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
        if *method == Method::GET && path == "/v1/integrations" {
            return Some(Self::Integrations);
        }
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
        Projects | Bootstrap | Project | Policy | Taxonomy | Integrations
        | WorkspaceOverview | WorkspaceOverviewSummary => ProjectsRead,
        Tickets | Triages | TriageStays => TicketsRead,
        Events => EventsRead,
        Epics => EpicsRead,
        Ticket | Attempts | Review | Relations | Attachments | History | TriageBatches
        | BatchDetail | TicketRequests | TicketHealth | EarlierFiles | TicketSources
        | Submissions | SubmissionDetail | Note | NoteDeliveries | WorkspaceActivity => {
            TicketDetailRead
        }
        NeedsYou | Request | RequestAnswers | RequestFiles | RequestRecipients => NeedsYouRead,
        Roster | Agents | Received => AgentsRead,
        MediaTypes | MediaRounds | MediaRoundHeader | MediaItems | MediaItemCounts
        | MediaItemRead | MediaExamples => MediaRead,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_all_eleven_shared_ticket_record_routes_with_capabilities() {
        let p = browser_selector::encode("proj-demo").unwrap();
        let cases = [
            ("triages/g1/stays", ReadKind::TriageStays, BrowserCapability::TicketsRead),
            ("triages/g1/batches", ReadKind::TriageBatches, BrowserCapability::TicketDetailRead),
            ("batches/b1", ReadKind::BatchDetail, BrowserCapability::TicketDetailRead),
            ("tickets/t1/requests", ReadKind::TicketRequests, BrowserCapability::TicketDetailRead),
            ("tickets/t1/health", ReadKind::TicketHealth, BrowserCapability::TicketDetailRead),
            ("tickets/t1/earlier-files", ReadKind::EarlierFiles, BrowserCapability::TicketDetailRead),
            ("tickets/t1/sources", ReadKind::TicketSources, BrowserCapability::TicketDetailRead),
            ("tickets/t1/submissions", ReadKind::Submissions, BrowserCapability::TicketDetailRead),
            ("tickets/t1/submissions/m1", ReadKind::SubmissionDetail, BrowserCapability::TicketDetailRead),
            ("messages/msg1", ReadKind::Note, BrowserCapability::TicketDetailRead),
            ("messages/msg1/deliveries", ReadKind::NoteDeliveries, BrowserCapability::TicketDetailRead),
        ];
        assert_eq!(OWNER_WEB_GET_PATHS.len(), 44);
        for (tail, kind, cap) in cases {
            let path = format!("/v1/projects/{p}/{tail}");
            assert_eq!(BrowserRoute::recognize(&Method::GET, &path), Some(BrowserRoute::Read(kind, cap)), "{path}");
            assert_eq!(BrowserRoute::recognize(&Method::POST, &path), None, "{path}");
        }
    }

    #[test]
    fn browser_routes_allow_only_get_integrations_and_refuse_setup_check_and_webhook_paths() {
        assert_eq!(
            BrowserRoute::recognize(&Method::GET, "/v1/integrations"),
            Some(BrowserRoute::Integrations)
        );
        for (method, path) in [
            (Method::POST, "/v1/integrations"),
            (Method::HEAD, "/v1/integrations"),
            (Method::POST, "/v1/integrations/credentials/stage"),
            (Method::POST, "/v1/integrations/app-flow/start"),
            (Method::POST, "/v1/integrations/webhooks/gitea/link-1"),
            (Method::GET, "/v1/queries/integration_providers"),
            (Method::GET, "/v1/queries/integration_list"),
            (Method::GET, "/v1/queries/integration_status"),
            (Method::GET, "/v1/queries/integration_scopes_list"),
            (Method::GET, "/v1/queries/integration_link_preview"),
            (Method::GET, "/v1/queries/external_item_get"),
            (Method::POST, "/v1/commands/integration_connect"),
            (Method::POST, "/v1/commands/integration_connection_edit"),
            (Method::POST, "/v1/commands/integration_disconnect"),
            (Method::POST, "/v1/commands/integration_link_create"),
            (Method::POST, "/v1/commands/integration_link_edit"),
            (Method::POST, "/v1/commands/integration_link_remove"),
            (Method::POST, "/v1/commands/integration_links_resume"),
            (Method::POST, "/v1/commands/integration_settings_save"),
            (Method::POST, "/v1/commands/integration_check_start"),
            (Method::POST, "/v1/commands/external_item_link"),
            (Method::POST, "/v1/commands/external_item_unlink"),
        ] {
            assert_eq!(
                BrowserRoute::recognize(&method, path),
                None,
                "{method} {path} must not be admitted as a browser route"
            );
        }
    }
}
