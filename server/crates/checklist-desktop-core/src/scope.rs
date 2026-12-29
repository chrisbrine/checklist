//! Shared `PageSurface` and `AdminDesk` project-scope validation across desktop hosts.
//!
//! Mirrors the invariants enforced by macOS `PageScope` and `AdminSurface`: at most 2,048 active
//! projects, canonical `p1_<hex>` selectors, monotonic revocation, fail-closed empty scope reads,
//! single-project admin invariants on replacement, and unified owner command filtering.

use crate::api_path::parse_api_path;
use crate::error::{DesktopError, DesktopResult};
use crate::scope_types::{index_projects, validate_surface};
use checklist_wire::browser_selector;
use checklist_wire::browser_write::{is_owner_command_method, owner_http_write_method};
use std::collections::{BTreeMap, BTreeSet};

pub use crate::scope_types::{AdminArea, MAX_SCOPE_PROJECTS, PageProject, SurfaceKind};

/// Live project and surface authorization boundary for one mounted desktop WebView.
#[derive(Clone, Debug)]
pub struct DesktopScope {
    surface: SurfaceKind,
    bound_project_id: Option<String>,
    projects: BTreeMap<String, PageProject>,
    ended: BTreeSet<String>,
    epoch: u64,
}

impl DesktopScope {
    pub fn new(surface: SurfaceKind, projects: Vec<PageProject>) -> DesktopResult<Self> {
        validate_surface(&surface, &projects)?;
        let indexed = index_projects(projects)?;
        let bound_project_id = match surface {
            SurfaceKind::Admin {
                installation_only: false,
                ..
            } => indexed.keys().next().cloned(),
            _ => None,
        };
        Ok(Self {
            surface,
            bound_project_id,
            projects: indexed,
            ended: BTreeSet::new(),
            epoch: 1,
        })
    }

    pub fn surface(&self) -> &SurfaceKind {
        &self.surface
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn project_count(&self) -> usize {
        self.projects.len()
    }

    pub fn allows_project(&self, project_id: Option<&str>) -> bool {
        match project_id {
            None => true,
            Some(id) => self.projects.contains_key(id),
        }
    }

    /// Validate a relative `/v1/...` read path using the shared strict parser and current scope.
    pub fn allows_read_path(&self, raw_path: &str) -> DesktopResult<()> {
        if self.projects.is_empty() {
            return Err(DesktopError::ScopeDenied(
                "desktop view has no authorized projects",
            ));
        }
        let parsed = parse_api_path(raw_path)?;
        if matches!(
            parsed.segments.get(1).map(String::as_str),
            Some("commands" | "auth" | "events")
        ) {
            return Err(DesktopError::ScopeDenied(
                "read path targets a non-read endpoint",
            ));
        }
        self.check_path_scope(&parsed.segments)?;
        self.check_query_scope(&parsed.query)
    }

    /// Validate an administration desk protocol request (`schema == "1"` and matching `AdminArea`).
    pub fn allows_admin_request(&self, area: &str, schema: &str) -> DesktopResult<()> {
        if schema != "1" {
            return Err(DesktopError::ScopeDenied("unsupported admin schema version"));
        }
        let requested = AdminArea::parse(area)?;
        match self.surface {
            SurfaceKind::Admin {
                area: bound,
                installation_only,
            } if bound == requested && (installation_only || !self.projects.is_empty()) => Ok(()),
            _ => Err(DesktopError::ScopeDenied(
                "admin request does not match mounted surface",
            )),
        }
    }

    /// Validate an owner command against unified owner parity rules (no 4-command cap) and scope.
    pub fn allows_owner_command(
        &self,
        method: &str,
        project_id: Option<&str>,
    ) -> DesktopResult<()> {
        if !is_owner_command_method(method) {
            return Err(DesktopError::ScopeDenied(
                "command is not admitted on the desktop bridge",
            ));
        }
        if let Some(id) = project_id
            && (!browser_selector::identifier_valid(id) || !self.projects.contains_key(id))
        {
            return Err(DesktopError::ScopeDenied(
                "command project is outside view scope",
            ));
        }
        Ok(())
    }

    /// Validate a non-`/v1/commands/*` owner HTTP POST route and resolve its scoped project ID.
    pub(crate) fn allows_http_write(
        &self,
        path: &str,
        project_id: Option<&str>,
    ) -> DesktopResult<(&'static str, Option<String>)> {
        let Some((wire_method, route_project)) = owner_http_write_method(path) else {
            return Err(DesktopError::ScopeDenied("unsupported owner HTTP write route"));
        };
        let resolved_route = route_project
            .map(|raw| self.resolve_project_token(raw))
            .transpose()?;
        let effective = self.reconcile_write_project(resolved_route, project_id)?;
        Ok((wire_method, effective))
    }

    /// Verify a canonical `p1_<hex>` selector decodes to an active project in this view's scope.
    pub(crate) fn allows_encoded_selector(&self, selector: &str) -> DesktopResult<String> {
        let project_id = browser_selector::decode(selector)
            .ok_or(DesktopError::ScopeDenied("invalid project selector"))?;
        if !self.projects.contains_key(&project_id) {
            return Err(DesktopError::ScopeDenied(
                "project selector is outside view scope",
            ));
        }
        Ok(project_id)
    }

    /// Monotonically revoke one project from this view; older project lists cannot restore it.
    pub fn revoke_project(&mut self, project_id: &str) -> bool {
        if self.projects.remove(project_id).is_none() {
            return false;
        }
        self.ended.insert(project_id.to_owned());
        self.epoch += 1;
        true
    }

    /// Replace active projects while enforcing surface invariants and monotonic revocation.
    pub fn replace_projects(&mut self, projects: Vec<PageProject>) -> DesktopResult<bool> {
        if let Some(unchanged) = self.validate_replacement_surface(&projects)? {
            return Ok(unchanged);
        }
        let incoming_ids: BTreeSet<String> = projects.iter().map(|p| p.id.clone()).collect();
        self.ended.retain(|id| incoming_ids.contains(id));
        let filtered: Vec<PageProject> = projects
            .into_iter()
            .filter(|p| !self.ended.contains(&p.id))
            .collect();
        let next = index_projects(filtered)?;
        if next == self.projects {
            return Ok(false);
        }
        self.projects = next;
        self.epoch += 1;
        Ok(true)
    }

    fn reconcile_write_project(
        &self,
        resolved_route: Option<String>,
        explicit_id: Option<&str>,
    ) -> DesktopResult<Option<String>> {
        let Some(pid) = explicit_id else {
            return Ok(resolved_route);
        };
        if !browser_selector::identifier_valid(pid) || !self.projects.contains_key(pid) {
            return Err(DesktopError::ScopeDenied(
                "httpWrite project is outside view scope",
            ));
        }
        if resolved_route.as_deref().is_some_and(|route| route != pid) {
            return Err(DesktopError::ScopeDenied(
                "httpWrite project_id does not match route project",
            ));
        }
        Ok(Some(pid.to_owned()))
    }

    fn validate_replacement_surface(&self, projects: &[PageProject]) -> DesktopResult<Option<bool>> {
        match self.surface {
            SurfaceKind::Admin {
                installation_only: true,
                ..
            } => projects
                .is_empty()
                .then_some(Some(false))
                .ok_or(DesktopError::ScopeDenied(
                    "installation-only surface cannot acquire projects",
                )),
            SurfaceKind::Admin {
                installation_only: false,
                ..
            } => self.validate_bound_admin_replacement(projects),
            SurfaceKind::Workspace { .. } => Ok(None),
        }
    }

    fn validate_bound_admin_replacement(
        &self,
        projects: &[PageProject],
    ) -> DesktopResult<Option<bool>> {
        if projects.len() != 1 {
            return Err(DesktopError::ScopeDenied(
                "project administration requires exactly one bound project",
            ));
        }
        if self.bound_project_id.as_deref() != Some(projects[0].id.as_str()) {
            return Err(DesktopError::ScopeDenied(
                "project administration cannot switch bound project",
            ));
        }
        Ok(None)
    }

    fn check_path_scope(&self, segments: &[String]) -> DesktopResult<()> {
        let refs: Vec<&str> = segments.iter().map(String::as_str).collect();
        match refs.as_slice() {
            ["v1", "projects", selector, ..] => {
                let _ = self.allows_encoded_selector(selector)?;
                Ok(())
            }
            ["v1", "web", "projects"] => Err(DesktopError::ScopeDenied(
                "missing project selector in read path",
            )),
            ["v1", "web", "projects", selector, ..] => {
                let _ = self.allows_encoded_selector(selector)?;
                Ok(())
            }
            _ => Ok(()),
        }
    }

    fn check_query_scope(&self, query: &[(String, String)]) -> DesktopResult<()> {
        let project_values: Vec<&str> = query
            .iter()
            .filter(|(key, _)| key.eq_ignore_ascii_case("project_id"))
            .map(|(_, value)| value.as_str())
            .collect();
        if project_values.len() > 1 {
            return Err(DesktopError::ScopeDenied(
                "duplicate project_id query parameter",
            ));
        }
        if let Some(value) = project_values.first() {
            let _ = self.resolve_project_token(value)?;
        }
        Ok(())
    }

    fn resolve_project_token(&self, token: &str) -> DesktopResult<String> {
        if token.is_empty() {
            return Err(DesktopError::ScopeDenied("empty project identifier"));
        }
        let decoded = browser_selector::decode(token).unwrap_or_else(|| token.to_owned());
        if !self.projects.contains_key(&decoded) {
            return Err(DesktopError::ScopeDenied("project is outside view scope"));
        }
        Ok(decoded)
    }
}
