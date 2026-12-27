//! Use only the visible project names supplied by the authorization layer.

use super::ScopeSuggestion;
use checklist_integration_core::ExternalScope;
use serde::Serialize;
use std::collections::BTreeMap;

#[derive(Serialize)]
pub struct ScopeListItem {
    #[serde(flatten)]
    scope: ExternalScope,
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_project_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    linked_project_name: Option<String>,
}

pub fn annotate_scopes(
    scopes: Vec<ExternalScope>,
    suggestions: &mut [ScopeSuggestion],
    linked: &BTreeMap<String, (String, String)>,
) -> Vec<ScopeListItem> {
    let lookup = |id: &str| linked.get(&id.to_ascii_lowercase()).cloned().unzip();
    for row in suggestions {
        (row.linked_project_id, row.linked_project_name) = lookup(&row.canonical_id);
    }
    scopes
        .into_iter()
        .map(|scope| {
            let (linked_project_id, linked_project_name) = lookup(&scope.canonical_id);
            ScopeListItem {
                scope,
                linked_project_id,
                linked_project_name,
            }
        })
        .collect()
}

pub fn valid_owner(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 512
        && !matches!(id, "." | "..")
        && id
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn matches_owner(scope: &mut ExternalScope, selected: Option<&str>) -> bool {
    let pair = scope.canonical_id.split_once('/');
    if let Some(org) = selected {
        return pair.is_some_and(|(owner, repo)| {
            owner.eq_ignore_ascii_case(org) && !repo.is_empty() && !repo.contains('/')
        });
    }
    if let Some((owner, _)) = pair {
        scope.display_name = owner.to_owned();
        scope.canonical_id = owner.to_owned();
        scope.visibility = checklist_integration_core::ExternalVisibility::Unknown;
        scope.metadata.clear();
    }
    valid_owner(&scope.canonical_id)
}

pub fn project_discovery(
    request: &checklist_integration_core::source::ScopeDiscovery,
    page: &mut checklist_integration_core::ScopePage,
) {
    let needle = request
        .query
        .as_deref()
        .unwrap_or_default()
        .trim()
        .to_ascii_lowercase();
    let mut seen = std::collections::BTreeSet::new();
    page.scopes.retain_mut(|scope| {
        if !matches_owner(scope, request.organization.as_deref()) {
            return false;
        }
        let id = scope.canonical_id.to_ascii_lowercase();
        (id.contains(&needle) || scope.display_name.to_ascii_lowercase().contains(&needle))
            && seen.insert(id)
    });
}
