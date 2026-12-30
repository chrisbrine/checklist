use super::Registry;
use super::route_index::ClientRouteIndex;
use axum::http::Method;
use checklist_api::{agents, media_intake};
use checklist_api_identity::browser;
use checklist_api_objects::object_routes::{OBJECT_GET_PATHS, OBJECT_POST_PATHS};
use std::{collections::BTreeMap, sync::OnceLock};

macro_rules! route_manifest {
    ($visibility:vis) => {
        #[derive(Clone, Copy, Debug, Eq, Ord, PartialEq, PartialOrd)]
        $visibility enum Access {
            Client,
            Operator,
            ShimPrivate,
        }

        #[derive(Clone, Debug, Eq, PartialEq)]
        $visibility struct Route {
            $visibility method: &'static str,
            $visibility path: String,
            $visibility access: Access,
        }

        /// Exact method pairs for proxy generation. The dynamic command and query
        /// router patterns never enter this list.
        $visibility fn deployment_routes() -> Result<Vec<Route>, &'static str> {
            build_deployment_routes()
        }
    };
}

#[cfg(feature = "difftest-fixture")]
route_manifest!(pub);
#[cfg(not(feature = "difftest-fixture"))]
route_manifest!(pub(crate));

impl Registry {
    pub fn client_protected_route(method: &Method, path: &str) -> bool {
        !matches!(path, "/health/live" | "/healthz") && Self::client_route_allowed(method, path)
    }

    /// Match the request target before the router decodes path parameters.
    pub fn client_route_allowed(method: &Method, raw_path: &str) -> bool {
        static ROUTES: OnceLock<ClientRouteIndex> = OnceLock::new();
        ROUTES
            .get_or_init(ClientRouteIndex::build)
            .allows(method, raw_path)
    }
}

fn build_deployment_routes() -> Result<Vec<Route>, &'static str> {
    let mut pairs = BTreeMap::new();
    for path in GET_PATHS.iter().copied().flatten() {
        insert(&mut pairs, "GET", path, Access::Client)?;
    }
    let post_paths = POST_PATHS.iter().chain(OBJECT_POST_PATHS).copied();
    for path in post_paths
        .chain(checklist_api_identity::identity::post_paths())
        .chain(media_intake::reader_paths())
    {
        insert(&mut pairs, "POST", path, Access::Client)?;
    }
    command_routes(&mut pairs)?;
    query_routes(&mut pairs)?;
    media_routes(&mut pairs)?;
    for path in ["/health/ready", "/readyz", "/metrics"] {
        insert(&mut pairs, "GET", path, Access::Operator)?;
    }
    for (method, path) in [
        ("POST", "/v1/host/hooks/codex/confirm"),
        ("GET", "/v1/host/hooks/codex/pickup"),
    ] {
        insert(&mut pairs, method, path, Access::ShimPrivate)?;
    }
    Ok(pairs
        .into_iter()
        .map(|((method, path), access)| Route {
            method,
            path,
            access,
        })
        .collect())
}

fn command_routes(pairs: &mut RoutePairs) -> Result<(), &'static str> {
    for name in checklist_api_catalog::PROJECT_COMMANDS
        .iter()
        .chain(checklist_api_catalog::COMPATIBILITY_COMMANDS)
        .chain(checklist_api::authority::COMMANDS)
        .chain(checklist_api::authority::OWNER_COMMANDS)
        .chain(checklist_api::review::OWNER_COMMANDS)
        .chain(checklist_api::review::WORKER_COMMANDS)
        .chain(checklist_api::review::REVIEWER_COMMANDS)
        .chain(checklist_api::triages::COMMANDS)
        .chain(checklist_api::communication::WORKER_COMMANDS)
        .chain(checklist_api::communication::OWNER_COMMANDS)
        .chain(checklist_api::activity::COMMANDS)
        .chain(checklist_store_owner_service::workspace_files::COMMANDS)
        .copied()
        .chain(
            checklist_api::backup_records::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            checklist_api::backup_records::WORKER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            checklist_api::retention_records::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            checklist_api::project_transfer::OWNER_COMMANDS
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            checklist_api_integrations::commands::INTEGRATION_COMMAND_NAMES
                .iter()
                .copied(),
        )
        .chain(["external_item_link", "external_item_unlink"])
    {
        insert(
            pairs,
            "POST",
            &format!("/v1/commands/{name}"),
            Access::Client,
        )?;
    }
    Ok(())
}

fn query_routes(pairs: &mut RoutePairs) -> Result<(), &'static str> {
    for name in checklist_api::backup_records::OWNER_QUERIES
        .iter()
        .map(|entry| entry.name())
        .chain(
            checklist_api::retention_records::QUERIES
                .iter()
                .map(|entry| entry.name()),
        )
        .chain(
            checklist_api_integrations::queries::INTEGRATION_QUERY_NAMES
                .iter()
                .copied(),
        )
        .chain(["external_item_get"])
    {
        insert(pairs, "GET", &format!("/v1/queries/{name}"), Access::Client)?;
    }
    Ok(())
}

fn media_routes(pairs: &mut RoutePairs) -> Result<(), &'static str> {
    for (name, read) in checklist_store_media_authoring::METHODS
        .iter()
        .map(|entry| (entry.name(), entry.read()))
        .chain(
            checklist_store_media_intake::METHODS
                .iter()
                .map(|entry| (entry.name(), entry.name() == "media_intake_get")),
        )
        .chain(
            checklist_store_media_decisions::METHODS
                .iter()
                .map(|entry| (entry.name(), entry.read())),
        )
    {
        let (verb, group) = if read {
            ("GET", "queries")
        } else {
            ("POST", "commands")
        };
        insert(pairs, verb, &format!("/v1/{group}/{name}"), Access::Client)?;
    }
    Ok(())
}

type RoutePairs = BTreeMap<(&'static str, String), Access>;

fn insert(
    pairs: &mut RoutePairs,
    method: &'static str,
    path: &str,
    access: Access,
) -> Result<(), &'static str> {
    let previous = pairs.insert((method, path.to_owned()), access);
    if previous.is_some_and(|existing| existing != access) {
        return Err("conflicting deployment route class");
    }
    Ok(())
}
const GET_PATHS: &[&[&str]] = &[
    CLIENT_GET_PATHS,
    agents::GET_PATHS,
    OBJECT_GET_PATHS,
    browser::OWNER_WEB_GET_PATHS,
];

const CLIENT_GET_PATHS: &[&str] = &[
    "/health/live",
    "/healthz",
    "/v1/service",
    "/v1/workspace/bootstrap",
    checklist_api_identity::owner_workspace::PATH,
    checklist_api_identity::owner_workspace::OWNER_PATH,
    "/v1/orchestrator",
    "/v1/projects",
    "/v1/tickets",
    "/v1/projects/{project_id}/taxonomy",
    "/v1/projects/{project_id}/policy",
    checklist_api_reads::SESSION_LIST,
    "/v1/projects/{project_id}/epics",
    "/v1/projects/{project_id}/tickets",
    "/v1/projects/{project_id}/tickets/{task_ref}",
    "/v1/projects/{project_id}/relations",
    "/v1/projects/{project_id}/tickets/{task_ref}/relations",
    "/v1/projects/{project_id}/tickets/{task_id}/attachments",
    checklist_api::triages::LIST_PATH,
    checklist_api::owner_settings_slice::SETTINGS_PATH,
    checklist_api::communication::PROJECT_INBOX,
    checklist_api::communication::ALL_PROJECTS_INBOX,
    checklist_api::communication::DELIVERIES,
    checklist_api::communication::REQUEST,
    checklist_api::activity::EVENTS_PATH,
    checklist_api_identity::desktop_observations::HINTS_PATH,
    checklist_api::activity::HISTORY_PATH,
    checklist_api::activity::HEALTH_PATH,
    "/v1/commands/{command_id}",
    "/v1/operations/{operation_id}",
    "/v1/operations/{operation_id}/wait",
    "/v1/backups/{backup_id}",
    "/v1/queries/project_resolve",
    "/v1/queries/import_receipt_get",
    "/v1/queries/diagnostics_summary",
    "/v1/queries/delivery_host_status",
    "/v1/queries/source_execution_get",
    "/v1/queries/agent_resolve",
    checklist_api_objects::object_routes::PROJECT_ICON_LEASE_PATH,
    super::objects::SCHEDULE,
    super::objects::RESULT,
    super::objects::PART,
    "/v1/queries/storage_status",
    "/v1/projects/{project_id}/tickets/{task_id}/context",
    "/v1/queries/task_context",
    "/v1/queries/policy_get",
    "/v1/queries/session_list",
    "/v1/queries/human_request_get",
    "/v1/queries/work_health_get",
    "/v1/queries/review_prepare",
    "/v1/queries/triage_overview",
    checklist_api::review::REVIEW_CONTEXT,
    "/v1/projects/{project_id}/review-requests/{review_request_id}",
    checklist_api::review::BATCH_LIST,
    checklist_api::review::BATCH_GET,
    "/v1/queries/review_batch_inputs",
    "/v1/queries/work_submit_prepare",
    "/v1/queries/review_prepare_assessment",
    "/v1/queries/work_validate",
    "/v1/queries/task_find_related",
    "/v1/queries/work_impact_preview",
];

const POST_PATHS: &[&str] = &[
    "/v1/commands/connection_allow",
    "/v1/commands/connection_revoke",
    "/mcp",
    checklist_api_reads::POLICY_PREVIEW,
    checklist_api::owner_settings_slice::SAVE_PATH,
    super::objects::APPLY,
    super::objects::EXPORT,
    "/v1/commands/backup_attention_dismiss",
    "/v1/commands/t3_thread_start",
    "/v1/commands/source_capture_register",
    "/v1/commands/codex_thread_start",
    "/v1/commands/session_attach_task",
    "/v1/commands/task_handoff_prepare",
    "/v1/host/observations",
    "/v1/host/deliveries/lease",
    checklist_api_identity::desktop_observations::HINTS_PATH,
    "/v1/host/deliveries/{delivery_id}/result",
    checklist_api::review::REVIEW_PREPARE,
    checklist_api_integrations::http::ROUTE_STAGE_CREDENTIAL,
    checklist_api_integrations::http::ROUTE_APP_FLOW_START,
    super::gitea_webhook::ROUTE_PATH,
];

#[cfg(test)]
impl Route {
    pub(super) fn sample_request(&self, segment: &str) -> (Method, String) {
        let path = self
            .path
            .split('/')
            .map(|part| if part.starts_with('{') { segment } else { part })
            .collect::<Vec<_>>()
            .join("/");
        let method = Method::from_bytes(self.method.as_bytes()).unwrap();
        (method, path)
    }
}

#[cfg(test)]
mod route_tests {
    use super::*;

    #[test]
    fn browser_route_table_keeps_owner_web_reads_on_the_native_listener() {
        let templates = browser::OWNER_WEB_GET_PATHS;
        assert_eq!(templates.len(), 44);
        let selector = checklist_domain::browser_selector::encode(&"a".repeat(512)).unwrap();
        for template in templates {
            let path = template
                .replace("{p}", &selector)
                .replace("{t}", "ticket")
                .replace("{g}", "triage")
                .replace("{b}", "batch")
                .replace("{m}", "message")
                .replace("{r}", "request")
                .replace("{i}", "item")
                .replace("{s}", "session");
            assert!(
                Registry::client_protected_route(&Method::GET, &path),
                "{path}"
            );
            assert!(
                !Registry::browser_route_allowed(&Method::GET, &path),
                "{path}"
            );
            assert!(
                Registry::browser_route_forbidden(&Method::GET, &path),
                "{path}"
            );
        }
    }

    #[test]
    fn project_icon_lease_is_a_public_get_in_the_generated_manifest() {
        let mut leases = deployment_routes().unwrap().into_iter().filter(|route| {
            route.path == checklist_api_objects::object_routes::PROJECT_ICON_LEASE_PATH
        });
        let lease = leases.next().unwrap();
        assert!(leases.next().is_none());
        assert_eq!((lease.method, lease.access), ("GET", Access::Client));
        let path = "/v1/projects/project-id/icon/lease";
        assert!(Registry::client_route_allowed(&Method::GET, path));
        assert!(!Registry::client_route_allowed(&Method::HEAD, path));
        assert!(!Registry::client_route_allowed(&Method::POST, path));
    }

    #[test]
    fn public_listener_matches_every_manifest_method_and_path() {
        for route in deployment_routes().unwrap() {
            let (method, sample) = route.sample_request("id-123");
            assert_eq!(
                Registry::client_route_allowed(&method, &sample),
                route.access == Access::Client,
                "{method} {sample}",
            );
            assert!(!Registry::client_route_allowed(&Method::HEAD, &sample));
        }
    }

    #[test]
    fn policy_and_session_contract_pairs_are_registered() {
        let routes = deployment_routes().unwrap();
        let expected = [
            (
                "policy_preview",
                "POST",
                "/v1/commands/policy_preview",
                true,
            ),
            (
                "policy_propose",
                "POST",
                "/v1/commands/policy_propose",
                false,
            ),
            ("policy_apply", "POST", "/v1/commands/policy_apply", false),
            (
                "policy_acknowledge",
                "POST",
                "/v1/commands/policy_acknowledge",
                false,
            ),
            (
                "session_list",
                "GET",
                "/v1/projects/{project_id}/sessions",
                true,
            ),
            (
                "session_update",
                "POST",
                "/v1/commands/session_update",
                false,
            ),
        ];
        for (name, verb, path, read_only) in expected {
            assert!(
                routes
                    .iter()
                    .any(|route| route.method == verb && route.path == path),
                "{verb} {path}"
            );
            let tool = checklist_api_catalog::tools()
                .iter()
                .find(|tool| tool.name == name)
                .expect(name);
            assert_eq!(tool.read_only, read_only, "{name}");
            assert!(
                tool.actions.iter().any(|action| action.role == "worker"),
                "{name}"
            );
        }
    }

    #[test]
    fn named_policy_and_session_queries_are_registered() {
        let routes = deployment_routes().unwrap();
        for path in [
            "/v1/owner/workspace",
            "/v1/queries/policy_get",
            "/v1/queries/session_list",
            "/v1/queries/human_request_get",
            "/v1/queries/work_health_get",
            "/v1/queries/review_prepare",
            "/v1/queries/triage_overview",
        ] {
            assert!(
                routes
                    .iter()
                    .any(|route| route.method == "GET" && route.path == path),
                "GET {path}"
            );
        }
    }

    #[test]
    fn public_listener_uses_raw_segments_and_exact_verbs() {
        for path in [
            "/mcp/",
            "//mcp",
            "/MCP",
            "/%6Dcp",
            "/v1/commands/unknown_command",
            "/v1/host/hooks/codex/confirm",
        ] {
            assert!(
                !Registry::client_route_allowed(&Method::POST, path),
                "{path}"
            );
        }
        for path in [
            "/v1/operations/{operation_id}",
            "/v1/operations/../wait",
            "/v1/operations/%2F",
            "/v1/operations/%2E",
            "/v1/operations/%c3%a9",
            "/v1/operations/id//wait",
            "/v1/operations/id/wait/",
        ] {
            assert!(
                !Registry::client_route_allowed(&Method::GET, path),
                "{path}"
            );
        }
        for path in [
            "/v1/operations/.id",
            "/v1/operations/id%20%C3%A9/wait",
            "/v1/commands/id.1",
        ] {
            assert!(Registry::client_route_allowed(&Method::GET, path), "{path}");
        }
        assert!(!Registry::client_route_allowed(&Method::GET, "/mcp"));
        assert!(!Registry::client_route_allowed(&Method::DELETE, "/mcp"));
        assert!(Registry::client_route_allowed(&Method::POST, "/mcp"));
        let max = "a".repeat(511);
        assert!(Registry::client_route_allowed(
            &Method::GET,
            &format!("/v1/operations/{max}")
        ));
        assert!(!Registry::client_route_allowed(
            &Method::GET,
            &format!("/v1/operations/{max}a")
        ));
    }
}
