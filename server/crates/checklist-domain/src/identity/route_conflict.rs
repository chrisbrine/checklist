//! A container directory whose checkout routes select different approved workspaces
//! for different providers (CL-606). The host reports it; it never refuses (CL-626).

use super::{BrokerBinding, Digest, InvalidIdentity};
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

/// The most routes in one report: one for each provider issuer of a container.
const MAX_CONFLICT_ROUTES: usize = 16;
/// Container and issuer name bound (matches container-host config issuer limit).
const MAX_NAME_BYTES: usize = 128;
/// Absolute container path bound so 20 notices in MCP `service_info` stay well under 4 MiB.
const MAX_PATH_BYTES: usize = 1024;

/// One provider's checkout route for the directory.
#[derive(Clone, Debug, Deserialize, Serialize, PartialEq, Eq, PartialOrd, Ord)]
#[serde(deny_unknown_fields)]
pub struct ConflictRoute {
    pub issuer: String,
    /// `exact`, `prefix` or `linked`.
    pub kind: String,
    /// The approved workspace path that the route selects.
    pub workspace: String,
}

impl ConflictRoute {
    /// `<issuer>:<kind>:<workspace>,...`, as the journal line and the owner notice show it.
    pub fn summary(routes: &[Self]) -> String {
        let routes: Vec<_> = routes
            .iter()
            .map(|route| format!("{}:{}:{}", route.issuer, route.kind, route.workspace))
            .collect();
        routes.join(",")
    }
}

/// The report that the host sends with the reporting channel's own binding.
#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RouteConflictReport {
    pub binding: BrokerBinding,
    pub container: String,
    pub dir: String,
    pub routes: Vec<ConflictRoute>,
}

impl RouteConflictReport {
    /// One project-scoped notice ID for each project, container, directory and
    /// route set, in any order.
    pub fn notice_id(&self, project_id: &str) -> Result<String, InvalidIdentity> {
        let mut routes = self.routes.clone();
        routes.sort();
        let digest = Digest::canonical(&(
            "checklist-route-conflict-v1",
            project_id,
            &self.container,
            &self.dir,
            &routes,
        ))?;
        Ok(format!("route-conflict:{digest}"))
    }

    /// Per-workspace in-process deduplication key for the container host so
    /// providers bound to different projects each report their own project once.
    pub fn dedup_key(&self) -> Result<String, InvalidIdentity> {
        let mut routes = self.routes.clone();
        routes.sort();
        let digest = Digest::canonical(&(
            "checklist-route-conflict-host-v1",
            &self.binding.workspace_id,
            &self.container,
            &self.dir,
            &routes,
        ))?;
        Ok(format!("route-conflict:{digest}"))
    }

    pub fn validate(&self) -> Result<(), InvalidIdentity> {
        let text = |value: &str, max: usize| {
            (1..=max).contains(&value.len()) && !value.chars().any(char::is_control)
        };
        let path = |value: &str| text(value, MAX_PATH_BYTES) && value.starts_with('/');
        let workspaces: BTreeSet<_> = self.routes.iter().map(|route| &route.workspace).collect();
        let issuers: BTreeSet<_> = self.routes.iter().map(|route| &route.issuer).collect();
        let valid = text(&self.container, MAX_NAME_BYTES)
            && path(&self.dir)
            && (2..=MAX_CONFLICT_ROUTES).contains(&self.routes.len())
            && workspaces.len() >= 2
            && issuers.len() == self.routes.len()
            && self.routes.iter().all(|route| {
                text(&route.issuer, MAX_NAME_BYTES)
                    && path(&route.workspace)
                    && matches!(route.kind.as_str(), "exact" | "prefix" | "linked")
            });
        valid.then_some(()).ok_or(InvalidIdentity)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn route(issuer: &str, kind: &str, workspace: &str) -> ConflictRoute {
        ConflictRoute {
            issuer: issuer.into(),
            kind: kind.into(),
            workspace: workspace.into(),
        }
    }

    fn report(routes: Vec<ConflictRoute>) -> RouteConflictReport {
        let binding = serde_json::from_value(serde_json::json!({
            "provider":"claude","native_installation":"i","conversation":"c","subagent":null,
            "parent_session":null,"workspace_id":"w","root_ref":"r",
            "root_fingerprint":"00".repeat(32),"binding_scope":"claude_container",
            "roles":[],"capabilities":[]
        }))
        .unwrap();
        RouteConflictReport {
            binding,
            container: "box".into(),
            dir: "/workspaces/x".into(),
            routes,
        }
    }

    #[test]
    fn notice_id_is_project_scoped_and_ignores_route_order() {
        let a = route("box-claude", "exact", "/workspaces/x");
        let b = route("box-codex", "linked", "/workspaces/y");
        let first = report(vec![a.clone(), b.clone()]);
        let swapped = report(vec![b.clone(), a.clone()]);
        assert!(first.validate().is_ok());
        assert_eq!(
            first.notice_id("project-a").unwrap(),
            swapped.notice_id("project-a").unwrap()
        );
        assert_ne!(
            first.notice_id("project-a").unwrap(),
            first.notice_id("project-b").unwrap()
        );
        let other = report(vec![a, route("box-codex", "prefix", "/workspaces/y")]);
        assert_ne!(
            first.notice_id("project-a").unwrap(),
            other.notice_id("project-a").unwrap()
        );
    }

    #[test]
    fn dedup_key_scopes_to_workspace_and_ignores_route_order() {
        let a = route("box-claude", "exact", "/workspaces/x");
        let b = route("box-codex", "linked", "/workspaces/y");
        let first = report(vec![a.clone(), b.clone()]);
        let mut swapped = report(vec![b, a]);
        assert_eq!(first.dedup_key().unwrap(), swapped.dedup_key().unwrap());
        swapped.binding.workspace_id = "w2".into();
        assert_ne!(first.dedup_key().unwrap(), swapped.dedup_key().unwrap());
    }

    #[test]
    fn validate_needs_two_workspaces_and_known_kinds() {
        let a = route("box-claude", "exact", "/workspaces/x");
        for bad in [
            vec![a.clone(), route("box-codex", "exact", "/workspaces/x")],
            vec![a.clone(), route("box-codex", "fallback", "/workspaces/y")],
            vec![a.clone(), route("box-claude", "exact", "/workspaces/y")],
            vec![a],
        ] {
            assert!(report(bad).validate().is_err());
        }
    }

    #[test]
    fn validate_enforces_name_and_absolute_path_bounds() {
        let a = route("box-claude", "exact", "/workspaces/x");
        let b = route("box-codex", "exact", "/workspaces/y");
        let mut long_container = report(vec![a.clone(), b.clone()]);
        long_container.container = "c".repeat(MAX_NAME_BYTES + 1);
        assert!(long_container.validate().is_err());
        let mut long_dir = report(vec![a.clone(), b]);
        long_dir.dir = format!("/{}", "d".repeat(MAX_PATH_BYTES));
        assert!(long_dir.validate().is_err());
        for bad_b in [
            route("box-codex", "exact", "workspaces/y"),
            route(&"i".repeat(MAX_NAME_BYTES + 1), "exact", "/workspaces/y"),
            route(
                "box-codex",
                "exact",
                &format!("/{}", "w".repeat(MAX_PATH_BYTES)),
            ),
        ] {
            assert!(report(vec![a.clone(), bad_b]).validate().is_err());
        }
    }
}
