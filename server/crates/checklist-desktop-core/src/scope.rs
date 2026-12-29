//! Shared `PageSurface` and `AdminDesk` project-scope validation across desktop hosts.
//!
//! Mirrors the invariants enforced by macOS `PageScope` and `AdminSurface`: at most 2,048 active
//! projects, canonical `p1_<hex>` selectors, monotonic revocation (an older list cannot resurrect a
//! revoked project), closed `AdminArea` checks, and unified owner command filtering with no 4-command cap.

use crate::error::{DesktopError, DesktopResult};
use checklist_domain::identity::BROWSER_PROJECT_LIMIT;
use checklist_wire::browser_selector;
use checklist_wire::browser_write::is_owner_command_method;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Maximum active projects admitted into one desktop page scope (CL-592).
pub const MAX_SCOPE_PROJECTS: usize = BROWSER_PROJECT_LIMIT;

/// One project row authorized for a desktop view.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PageProject {
    pub id: String,
    pub selector: String,
    pub name: String,
    pub archived: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub grant_generation: Option<String>,
}

impl PageProject {
    pub fn new(id: &str, name: &str, archived: bool) -> DesktopResult<Self> {
        let selector = browser_selector::encode(id)
            .ok_or(DesktopError::ScopeDenied("invalid project identifier"))?;
        Ok(Self {
            id: id.to_owned(),
            selector,
            name: name.to_owned(),
            archived,
            grant_generation: None,
        })
    }

    pub fn validate(&self) -> DesktopResult<()> {
        let expected = browser_selector::encode(&self.id)
            .ok_or(DesktopError::ScopeDenied("invalid project identifier"))?;
        if self.selector != expected {
            return Err(DesktopError::ScopeDenied(
                "project selector does not match project id",
            ));
        }
        Ok(())
    }
}

/// Closed set of shared administration desks matching `AdminArea` in `apps/web/workspace-admin.js`.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AdminArea {
    Settings,
    Storage,
    Intake,
    Rounds,
}

impl AdminArea {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Settings => "settings",
            Self::Storage => "storage",
            Self::Intake => "intake",
            Self::Rounds => "rounds",
        }
    }

    pub fn parse(value: &str) -> DesktopResult<Self> {
        match value {
            "settings" => Ok(Self::Settings),
            "storage" => Ok(Self::Storage),
            "intake" => Ok(Self::Intake),
            "rounds" => Ok(Self::Rounds),
            _ => Err(DesktopError::ScopeDenied("unknown administration area")),
        }
    }
}

/// Classification of the mounted desktop page surface.
#[derive(Clone, Debug, Eq, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SurfaceKind {
    Workspace { surface: String },
    Admin { area: AdminArea, installation_only: bool },
}

/// Live project and surface authorization boundary for one mounted desktop WebView.
#[derive(Clone, Debug)]
pub struct DesktopScope {
    surface: SurfaceKind,
    projects: BTreeMap<String, PageProject>,
    ended: BTreeSet<String>,
    epoch: u64,
}

impl DesktopScope {
    pub fn new(surface: SurfaceKind, projects: Vec<PageProject>) -> DesktopResult<Self> {
        validate_surface(&surface, &projects)?;
        let indexed = index_projects(projects)?;
        Ok(Self {
            surface,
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

    /// Validate a relative `/v1/...` read path against syntax hygiene and current project scope.
    pub fn allows_read_path(&self, raw_path: &str) -> DesktopResult<()> {
        if raw_path.len() > 16_384 || !raw_path.starts_with("/v1/") {
            return Err(DesktopError::ScopeDenied("read path must start with /v1/"));
        }
        if raw_path.contains('\\')
            || raw_path.contains("..")
            || raw_path.bytes().any(|b| b.is_ascii_control() || b == b' ')
        {
            return Err(DesktopError::ScopeDenied("read path contains forbidden characters"));
        }
        let (path, query) = raw_path.split_once('?').unwrap_or((raw_path, ""));
        if path.starts_with("/v1/commands/") || path.starts_with("/v1/auth/") {
            return Err(DesktopError::ScopeDenied("read path targets a non-read endpoint"));
        }
        self.check_path_scope(path)?;
        self.check_query_scope(query)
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

    /// Monotonically revoke one project from this view; older project lists cannot restore it.
    pub fn revoke_project(&mut self, project_id: &str) -> bool {
        if self.projects.remove(project_id).is_none() {
            return false;
        }
        self.ended.insert(project_id.to_owned());
        self.epoch += 1;
        true
    }

    /// Replace active projects while preventing resurrection of already-ended projects.
    pub fn replace_projects(&mut self, projects: Vec<PageProject>) -> DesktopResult<bool> {
        if matches!(
            self.surface,
            SurfaceKind::Admin {
                installation_only: true,
                ..
            }
        ) {
            return projects
                .is_empty()
                .then_some(false)
                .ok_or(DesktopError::ScopeDenied(
                    "installation-only surface cannot acquire projects",
                ));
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

    fn check_path_scope(&self, path: &str) -> DesktopResult<()> {
        let Some(rest) = path.strip_prefix("/v1/projects/") else {
            return Ok(());
        };
        let selector = rest.split('/').next().unwrap_or_default();
        if selector.is_empty() {
            return Err(DesktopError::ScopeDenied("missing project selector in read path"));
        }
        let project_id = browser_selector::decode(selector)
            .ok_or(DesktopError::ScopeDenied("invalid project selector in read path"))?;
        if !self.projects.contains_key(&project_id) {
            return Err(DesktopError::ScopeDenied("project selector is outside view scope"));
        }
        Ok(())
    }

    fn check_query_scope(&self, query: &str) -> DesktopResult<()> {
        let project_values = query
            .split('&')
            .filter_map(|pair| pair.split_once('='))
            .filter(|(key, _)| *key == "project_id")
            .map(|(_, value)| browser_selector::decode(value).unwrap_or_else(|| value.to_owned()));
        for decoded in project_values {
            self.ensure_query_project(&decoded)?;
        }
        Ok(())
    }

    fn ensure_query_project(&self, project_id: &str) -> DesktopResult<()> {
        if !self.projects.contains_key(project_id) {
            return Err(DesktopError::ScopeDenied("query project_id is outside view scope"));
        }
        Ok(())
    }
}

fn validate_surface(surface: &SurfaceKind, projects: &[PageProject]) -> DesktopResult<()> {
    match surface {
        SurfaceKind::Workspace { surface: name } => validate_workspace_name(name),
        SurfaceKind::Admin {
            area,
            installation_only,
        } => validate_admin_surface(*area, *installation_only, projects),
    }
}

fn validate_workspace_name(name: &str) -> DesktopResult<()> {
    if name.is_empty() || name.len() > 64 {
        return Err(DesktopError::InvalidConfig("invalid workspace surface name"));
    }
    Ok(())
}

fn validate_admin_surface(
    area: AdminArea,
    installation_only: bool,
    projects: &[PageProject],
) -> DesktopResult<()> {
    if installation_only {
        return (area == AdminArea::Storage && projects.is_empty())
            .then_some(())
            .ok_or(DesktopError::ScopeDenied(
                "only storage administration supports installation-only scope",
            ));
    }
    if projects.len() != 1 {
        return Err(DesktopError::ScopeDenied(
            "project administration requires exactly one bound project",
        ));
    }
    Ok(())
}

fn index_projects(projects: Vec<PageProject>) -> DesktopResult<BTreeMap<String, PageProject>> {
    if projects.len() > MAX_SCOPE_PROJECTS {
        return Err(DesktopError::ScopeDenied(
            "project list exceeds the 2,048 project scope ceiling",
        ));
    }
    let mut map = BTreeMap::new();
    for project in projects {
        project.validate()?;
        if map.insert(project.id.clone(), project).is_some() {
            return Err(DesktopError::ScopeDenied("duplicate project in scope"));
        }
    }
    Ok(map)
}
