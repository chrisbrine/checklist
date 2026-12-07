use super::Registry;
use axum::http::Method;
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
    /// Match the request target before the router decodes path parameters.
    pub fn client_route_allowed(method: &Method, raw_path: &str) -> bool {
        static ROUTES: OnceLock<Vec<Route>> = OnceLock::new();
        let routes = ROUTES.get_or_init(|| {
            deployment_routes()
                .unwrap_or_default()
                .into_iter()
                .filter(public_client_route)
                .collect()
        });
        let method = method.as_str();
        let exact = routes
            .binary_search_by(|route| (route.method, route.path.as_str()).cmp(&(method, raw_path)))
            .is_ok_and(|index| !routes[index].path.contains('{'));
        exact
            || routes.iter().any(|route| {
                route.method == method
                    && route.path.contains('{')
                    && path_matches(&route.path, raw_path)
            })
    }
}

fn public_client_route(route: &Route) -> bool {
    route.access == Access::Client
        && !matches!(
            route.path.as_str(),
            "/health/ready" | "/readyz" | "/metrics"
        )
        && !route.path.starts_with("/v1/host/hooks/")
}

fn path_matches(template: &str, raw_path: &str) -> bool {
    let mut raw = raw_path.split('/');
    for part in template.split('/') {
        let Some(value) = raw.next() else {
            return false;
        };
        if part.starts_with('{') {
            if !encoded_segment(value.as_bytes()) {
                return false;
            }
        } else if part != value {
            return false;
        }
    }
    raw.next().is_none()
}

fn encoded_segment(raw: &[u8]) -> bool {
    // This is the published ingress segment grammar, in encoded characters.
    // A leading dot needs a path character immediately after it.
    let raw = raw.strip_prefix(b".").unwrap_or(raw);
    let Some(mut rest) = path_char(raw) else {
        return false;
    };
    for _ in 0..510 {
        rest = match rest {
            [] => return true,
            [b'.', tail @ ..] => tail,
            raw => match path_char(raw) {
                Some(tail) => tail,
                None => return false,
            },
        };
    }
    rest.is_empty()
}

fn path_char(raw: &[u8]) -> Option<&[u8]> {
    match raw {
        [b'%', b'2', b'0', tail @ ..]
        | [
            b'%',
            b'8'..=b'9' | b'A'..=b'F',
            b'0'..=b'9' | b'A'..=b'F',
            tail @ ..,
        ] => Some(tail),
        [head, tail @ ..] if head.is_ascii_alphanumeric() || b"_~!$&'()+,;=:@-".contains(head) => {
            Some(tail)
        }
        _ => None,
    }
}

fn build_deployment_routes() -> Result<Vec<Route>, &'static str> {
    let mut pairs = BTreeMap::new();
    for path in GET_PATHS {
        insert(&mut pairs, "GET", path, Access::Client)?;
    }
    for path in POST_PATHS {
        insert(&mut pairs, "POST", path, Access::Client)?;
    }
    command_routes(&mut pairs)?;
    query_routes(&mut pairs)?;
    media_routes(&mut pairs)?;
    for path in ["/health/ready", "/readyz", "/metrics"] {
        insert(&mut pairs, "GET", path, Access::Operator)?;
    }
    insert(
        &mut pairs,
        "POST",
        "/v1/host/hooks/codex/confirm",
        Access::ShimPrivate,
    )?;
    insert(
        &mut pairs,
        "GET",
        "/v1/host/hooks/codex/pickup",
        Access::ShimPrivate,
    )?;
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
    for name in super::commands::PROJECT_COMMANDS
        .iter()
        .chain(super::commands::COMPATIBILITY_COMMANDS)
        .chain(checklist_api::authority::COMMANDS)
        .chain(checklist_api::authority::OWNER_COMMANDS)
        .chain(checklist_api::review::OWNER_COMMANDS)
        .chain(checklist_api::review::WORKER_COMMANDS)
        .chain(checklist_api::review::REVIEWER_COMMANDS)
        .chain(checklist_api::triages::COMMANDS)
        .chain(checklist_api::communication::WORKER_COMMANDS)
        .chain(checklist_api::communication::OWNER_COMMANDS)
        .chain(checklist_api::activity::COMMANDS)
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
const GET_PATHS: &[&str] = &[
    "/health/live",
    "/healthz",
    "/v1/service",
    "/v1/workspace/bootstrap",
    checklist_api::owner_inbox::PATH,
    "/v1/orchestrator",
    "/v1/projects",
    "/v1/tickets",
    "/v1/projects/{project_id}/taxonomy",
    "/v1/projects/{project_id}/policy",
    super::reads::SESSION_LIST,
    "/v1/projects/{project_id}/epics",
    "/v1/projects/{project_id}/tickets",
    "/v1/projects/{project_id}/tickets/{task_ref}",
    "/v1/projects/{project_id}/relations",
    "/v1/projects/{project_id}/tickets/{task_ref}/relations",
    checklist_api::triages::LIST_PATH,
    checklist_api::owner_settings_slice::SETTINGS_PATH,
    checklist_api::communication::PROJECT_INBOX,
    checklist_api::communication::ALL_PROJECTS_INBOX,
    checklist_api::communication::DELIVERIES,
    checklist_api::communication::REQUEST,
    checklist_api::agents::ROSTER_PATH,
    checklist_api::agents::RECEIVED_PATH,
    checklist_api::activity::EVENTS_PATH,
    checklist_api::activity::HISTORY_PATH,
    checklist_api::activity::HEALTH_PATH,
    "/v1/commands/{command_id}",
    "/v1/operations/{operation_id}",
    "/v1/operations/{operation_id}/wait",
    "/v1/backups/{backup_id}",
    "/v1/queries/project_resolve",
    "/v1/queries/import_receipt_get",
    "/v1/queries/diagnostics_summary",
    "/v1/queries/source_execution_get",
    "/v1/queries/agent_resolve",
    checklist_api::object_routes::ATTACHMENT_METADATA_PATH,
    checklist_api::object_routes::PROJECT_ICON_LEASE_PATH,
    checklist_api::object_routes::ATTACHMENT_MISSING_LIST_PATH,
    checklist_api::object_routes::STORAGE_MISSING_LIST_PATH,
    super::objects::SCHEDULE,
    super::objects::RESULT,
    super::objects::PART,
    "/v1/queries/storage_status",
    "/v1/projects/{project_id}/tickets/{task_id}/context",
    "/v1/queries/task_context",
    checklist_api::review::REVIEW_CONTEXT,
    "/v1/projects/{project_id}/review-requests/{review_request_id}",
    checklist_api::review::BATCH_LIST,
    checklist_api::review::BATCH_GET,
    "/v1/queries/review_batch_inputs",
];

const POST_PATHS: &[&str] = &[
    "/mcp",
    "/v1/command-admissions",
    super::reads::POLICY_PREVIEW,
    "/v1/auth/owner/pair/challenge",
    "/v1/auth/owner/pair/finish",
    "/v1/auth/owner/challenges",
    checklist_api::identity::OWNER_REAUTH_CHALLENGE,
    checklist_api::identity::OWNER_REAUTH_FINISH,
    "/v1/auth/owner/enrollments",
    "/v1/auth/machines/enrollments",
    "/v1/auth/machines/pair/challenge",
    "/v1/auth/machines/pair",
    "/v1/auth/agents/challenge",
    "/v1/auth/agents/enroll",
    "/v1/auth/token/challenge",
    "/v1/auth/token/refresh",
    "/v1/auth/issuers/{id}/revoke",
    "/v1/auth/issuers/{id}/key-approvals",
    "/v1/auth/project-grants/{project_id}/{issuer_id}/revoke",
    checklist_api::owner_settings_slice::SAVE_PATH,
    checklist_api::object_routes::RESERVE_PATH,
    checklist_api::object_routes::COMMIT_PATH,
    checklist_api::object_routes::ATTACHMENT_ADD_PATH,
    checklist_api::object_routes::ATTACHMENT_UPDATE_PATH,
    checklist_api::object_routes::ATTACHMENT_MISSING_SETTLE_PATH,
    checklist_api::object_routes::STORAGE_MISSING_SETTLE_PATH,
    checklist_api::object_routes::ATTACHMENT_READ_PATH,
    checklist_api::object_routes::ATTACHMENT_RELEASE_PATH,
    super::objects::APPLY,
    super::objects::EXPORT,
    "/v1/commands/media_original_read",
    "/v1/commands/backup_attention_dismiss",
    "/v1/commands/t3_thread_start",
    "/v1/commands/source_capture_register",
    "/v1/commands/codex_thread_start",
    "/v1/commands/session_attach_task",
    "/v1/commands/task_handoff_prepare",
    "/v1/host/observations",
    "/v1/host/deliveries/lease",
    "/v1/host/deliveries/{delivery_id}/result",
    checklist_api::review::REVIEW_PREPARE,
];

#[cfg(test)]
mod route_tests {
    use super::*;

    fn sample_segment(part: &str) -> &str {
        if part.starts_with('{') {
            "id-123"
        } else {
            part
        }
    }

    #[test]
    fn project_icon_lease_is_a_public_get_in_the_generated_manifest() {
        let mut leases = deployment_routes()
            .unwrap()
            .into_iter()
            .filter(|route| route.path == checklist_api::object_routes::PROJECT_ICON_LEASE_PATH);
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
            let sample = route
                .path
                .split('/')
                .map(sample_segment)
                .collect::<Vec<_>>()
                .join("/");
            let method = Method::from_bytes(route.method.as_bytes()).unwrap();
            assert_eq!(
                Registry::client_route_allowed(&method, &sample),
                public_client_route(&route),
                "{method} {sample}",
            );
            assert!(!Registry::client_route_allowed(&Method::HEAD, &sample));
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
