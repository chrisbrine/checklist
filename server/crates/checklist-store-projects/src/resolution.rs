//! The calling conversation's project resolution (CL-637). `service_info` and
//! `project_resolve` report this one value, so they agree on the binding source,
//! the accessible candidates and a missing or ambiguous scope.

#[cfg(test)]
mod tests;

use checklist_domain::protocol::MAX_PROJECTS;
use checklist_store_core::{Error, agent_actions::LiveAgentActions};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

/// The most compact candidates that one resolution lists; `candidate_count` gives the total.
const CANDIDATE_LIMIT: usize = 100;

#[derive(sqlx::FromRow)]
struct Candidate {
    id: String,
    generation: i64,
    name: String,
    key_prefix: String,
    archived: bool,
    revision: i64,
    storage_order: i64,
    home: bool,
    all_projects: bool,
    folder: bool,
    container: bool,
    permission: String,
    roles: Value,
    attested: Value,
    owner_capabilities: Option<Value>,
    agent: Value,
    workspace: Value,
    machine: Value,
}

/// Compact project row plus its ordering and access route, loaded alongside live actions.
pub struct CompactProject {
    pub id: String,
    pub archived: bool,
    pub storage_order: i64,
    pub choice: Value,
}

/// One `broker_project_access` pass supplying project resolution, live actions and compact rows.
pub struct SessionProjectAccess {
    pub resolution: Resolution,
    pub actions: Vec<LiveAgentActions>,
    pub primary_project: Option<String>,
    pub compact: Vec<CompactProject>,
}

/// The resolution, and the selected project with its grant generation.
pub struct Resolution {
    pub value: Value,
    pub selected: Option<(String, i64)>,
}

/// `service_info.caller`: the session, its resolution and the selected project's
/// grant generation. The Triage lookup fills `orchestrated_triage`.
pub fn caller(session: &str, generation: i64, resolution: &Resolution) -> Value {
    let resolved = &resolution.value;
    json!({
        "session_id": session,
        "authorization_generation": generation,
        "project_id": resolved["project_id"],
        "home_project_id": resolved["home_project_id"],
        "project_grant_generation": resolution.selected.as_ref().map(|(_, grant)| grant),
        "project_resolution": resolved,
        "orchestrated_triage": null,
    })
}

/// Resolve the session's scope in this snapshot. `explicit` selects one accessible
/// project and refuses any other with `Unauthorized`.
pub async fn resolve(
    db: &mut PgConnection,
    issuer: &str,
    explicit: Option<&str>,
) -> Result<Resolution, Error> {
    resolution(candidates(db, issuer).await?, explicit)
}

/// Load the session's project resolution, live actions and compact choices in one query.
pub async fn load_with_actions(
    db: &mut PgConnection,
    issuer: &str,
    explicit: Option<&str>,
) -> Result<SessionProjectAccess, Error> {
    let rows = candidates(db, issuer).await?;
    let primary_project = rows.iter().find(|row| row.home).map(|row| row.id.clone());
    let actions = rows.iter().map(to_live_actions).collect();
    let mut compact: Vec<CompactProject> = rows
        .iter()
        .map(|row| CompactProject {
            id: row.id.clone(),
            archived: row.archived,
            storage_order: row.storage_order,
            choice: compact(row),
        })
        .collect();
    compact.sort_by_key(|row| row.storage_order);
    let resolved = resolution(rows, explicit)?;
    Ok(SessionProjectAccess {
        resolution: resolved,
        actions,
        primary_project,
        compact,
    })
}

fn to_live_actions(row: &Candidate) -> LiveAgentActions {
    let caps = [
        row.attested.clone(),
        row.agent.clone(),
        row.workspace.clone(),
        row.machine.clone(),
    ];
    LiveAgentActions::from_row(
        row.id.clone(),
        row.generation,
        row.permission.clone(),
        row.roles.clone(),
        caps,
        row.owner_capabilities.clone(),
    )
}

async fn candidates(db: &mut PgConnection, issuer: &str) -> Result<Vec<Candidate>, Error> {
    let rows: Vec<Candidate> = sqlx::query_as(include_str!("resolution.sql"))
        .bind(issuer)
        .bind(MAX_PROJECTS as i64 + 1)
        .fetch_all(db)
        .await?;
    if rows.len() > MAX_PROJECTS {
        return Err(Error::Conflict);
    }
    Ok(rows)
}

/// `folder`: a verified CL-586 folder binding. `workspace`: an approved workspace
/// that a non-container host matched. `home`: a container's configured workspace,
/// which the host also uses as the fallback for an unmatched folder, so it does not
/// prove the folder. `none`: no live binding.
fn binding_source(home: Option<&Candidate>) -> &'static str {
    match home {
        None => "none",
        Some(row) if row.folder => "folder",
        Some(row) if row.container => "home",
        Some(_) => "workspace",
    }
}

fn select<'a>(
    rows: &'a [Candidate],
    source: &str,
    explicit: Option<&str>,
) -> Result<Option<(&'a Candidate, &'static str)>, Error> {
    if let Some(project) = explicit {
        let row = rows.iter().find(|row| row.id == project);
        return Ok(Some((row.ok_or(Error::Unauthorized)?, "explicit")));
    }
    Ok(match (source, rows) {
        ("folder" | "workspace", _) => rows.iter().find(|row| row.home).map(|row| (row, "binding")),
        (_, [only]) => Some((only, "only_candidate")),
        _ => None,
    })
}

fn resolution(mut rows: Vec<Candidate>, explicit: Option<&str>) -> Result<Resolution, Error> {
    let home = rows.iter().find(|row| row.home).map(|row| row.id.clone());
    let source = binding_source(rows.iter().find(|row| row.home));
    let (selected, selected_by) = match select(&rows, source, explicit)? {
        Some((row, by)) => (Some((row.id.clone(), row.generation)), Some(by)),
        None => (None, None),
    };
    let state = match (&selected, rows.len()) {
        (Some(_), _) => "registered",
        (None, 0) => "unregistered",
        (None, _) => "ambiguous",
    };
    let first = selected.as_ref().map(|(id, _)| id.as_str());
    rows.sort_by_cached_key(|row| {
        let rank = if Some(row.id.as_str()) == first {
            0
        } else {
            u8::from(!row.home) + 1
        };
        (rank, row.name.to_lowercase(), row.id.clone())
    });
    let candidates: Vec<Value> = rows.iter().take(CANDIDATE_LIMIT).map(compact).collect();
    let value = json!({
        "state": state,
        "project_id": first,
        "selected_by": selected_by,
        "binding_source": source,
        "home_project_id": home,
        "candidates": candidates,
        "candidate_count": rows.len(),
        "candidates_truncated": rows.len() > CANDIDATE_LIMIT,
        "duplicate_key_prefixes": duplicate_key_prefixes(&rows),
    });
    Ok(Resolution { value, selected })
}

/// One choice without policy, brief or decisions; only the selected project supplies those.
fn compact(row: &Candidate) -> Value {
    let project = json!({
        "id": row.id,
        "name": row.name,
        "key_prefix": row.key_prefix,
        "archived": row.archived,
        "revision": row.revision,
    });
    choice(&project, access(row))
}

fn access(row: &Candidate) -> &'static str {
    match (row.home, row.all_projects) {
        (true, _) => "binding",
        (false, true) => "all_projects",
        (false, false) => "workspace",
    }
}

/// The fields of a project choice besides `access`.
const CHOICE_FIELDS: [&str; 5] = ["id", "name", "key_prefix", "archived", "revision"];

/// One project choice: the compact `project_resolve` candidate and the compact
/// `project_list` row (CL-639). It names the project and how the caller reaches it, and
/// leaves policy, rules, brief and pinned decisions to the full row.
pub fn choice(project: &Value, access: &str) -> Value {
    let mut choice = json!({"access": access});
    for field in CHOICE_FIELDS {
        choice[field] = project[field].clone();
    }
    choice
}

/// Key prefixes that two or more candidates share, so a display key such as
/// `CL-12` needs the project ID to name one ticket.
fn duplicate_key_prefixes(rows: &[Candidate]) -> Vec<&str> {
    let mut counts = BTreeMap::<&str, usize>::new();
    for row in rows {
        *counts.entry(row.key_prefix.as_str()).or_default() += 1;
    }
    counts
        .into_iter()
        .filter_map(|(prefix, count)| (count > 1).then_some(prefix))
        .collect()
}
