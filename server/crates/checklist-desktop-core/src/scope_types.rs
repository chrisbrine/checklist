//! Shared `PageProject`, `AdminArea`, and `SurfaceKind` types and validators for `DesktopScope`.

use crate::error::{DesktopError, DesktopResult};
use checklist_domain::identity::BROWSER_PROJECT_LIMIT;
use checklist_wire::browser_selector;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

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

pub(crate) fn validate_surface(surface: &SurfaceKind, projects: &[PageProject]) -> DesktopResult<()> {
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

pub(crate) fn index_projects(
    projects: Vec<PageProject>,
) -> DesktopResult<BTreeMap<String, PageProject>> {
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
