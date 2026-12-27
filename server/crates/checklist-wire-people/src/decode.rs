use crate::dto::{
    ActivityPage, ActivityRow, AgentWork, ComputerWork, ReceivedWork, StatedRole, WorkItem,
};
use checklist_wire_reads::protocol::{
    MAX_ROWS, PAGE_BYTES, SMALL_PAGE_BYTES, cursor_valid, decimal_u64, decode_envelope, dto::Page,
    id_valid, optional_id, pagination_valid, scope_includes, scope_projects_valid, unique_items,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

const INVALID: &str = "Invalid or out-of-scope Checklist people projection";
const MAX_KIND_CHARS: usize = 128;
const MAX_REASON_CHARS: usize = 256;
const MAX_PREVIEW_CHARS: usize = 2048;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Scope {
    #[serde(default)]
    allowed_projects: Vec<String>,
    project_id: Option<String>,
    parent_id: Option<String>,
    machine_id: Option<String>,
}

impl Scope {
    fn valid(&self) -> bool {
        scope_projects_valid(&self.allowed_projects, &self.project_id)
            && optional_id(&self.parent_id)
            && optional_id(&self.machine_id)
    }

    fn includes(&self, project: &str) -> bool {
        scope_includes(&self.allowed_projects, &self.project_id, project)
    }
}

pub fn decode_workspace_activity(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<ActivityPage>(body, selected, PAGE_BYTES, activity_valid)
}

pub fn decode_agents_roster(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Page<ComputerWork>>(body, selected, SMALL_PAGE_BYTES, |page, scope| {
        page_valid(page, scope, |row| (&row.project_id, &row.id), |row| {
            computer_valid(row, scope)
        })
    })
}

pub fn decode_agents(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Page<AgentWork>>(body, selected, SMALL_PAGE_BYTES, |page, scope| {
        page_valid(page, scope, |row| (&row.project_id, &row.id), |row| {
            agent_valid(row, scope, None)
        })
    })
}

pub fn decode_agent_received(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Page<ReceivedWork>>(body, selected, SMALL_PAGE_BYTES, |page, scope| {
        page_valid(
            page,
            scope,
            |row| (&row.base.project_id, &row.base.id),
            |row| received_valid(row, scope),
        )
    })
}

fn decode<T: DeserializeOwned + Serialize>(
    body: &str,
    selected: &str,
    cap: usize,
    validate: impl FnOnce(&T, &Scope) -> bool,
) -> Result<String, &'static str> {
    decode_envelope(body, selected, cap, INVALID, Scope::valid, validate)
}

fn page_valid<T>(
    page: &Page<T>,
    scope: &Scope,
    key: impl Fn(&T) -> (&str, &str),
    valid: impl Fn(&T) -> bool,
) -> bool {
    page.schema_version == 1
        && page.project_id == scope.project_id
        && page.parent_id == scope.parent_id
        && pagination_valid(page.rows.len(), page.has_more, &page.next_cursor)
        && unique_items(page.rows.iter().map(key), MAX_ROWS)
        && page.rows.iter().all(valid)
}

fn activity_valid(page: &ActivityPage, scope: &Scope) -> bool {
    let total = decimal_u64(&page.total);
    page.schema_version == 1
        && page.workspace_version == 1
        && page.surface == "activity"
        && page.project_id == scope.project_id
        && total.is_some_and(|count| count >= page.rows.len() as u64)
        && pagination_valid(page.rows.len(), page.has_more, &page.next_cursor)
        && page.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(
            page.rows.iter().map(|row| (row.project_id.as_str(), row.id.as_str())),
            MAX_ROWS,
        )
        && page.rows.iter().all(|row| activity_row_valid(row, scope))
}

fn activity_row_valid(row: &ActivityRow, scope: &Scope) -> bool {
    id_valid(&row.id)
        && scope.includes(&row.project_id)
        && !row.kind.is_empty()
        && row.kind.chars().count() <= MAX_KIND_CHARS
        && !row.created_at.is_empty()
        && optional_id(&row.task_id)
        && row
            .data
            .reason
            .as_deref()
            .is_none_or(|reason| reason.chars().count() <= MAX_REASON_CHARS)
}

fn computer_valid(row: &ComputerWork, scope: &Scope) -> bool {
    id_valid(&row.id)
        && scope.includes(&row.project_id)
        && decimal_u64(&row.session_count).is_some()
        && row
            .name_source
            .as_deref()
            .is_none_or(|src| matches!(src, "verified" | "reported" | "unknown"))
        && row.sessions.as_deref().is_none_or(|sessions| {
            sessions.len() <= MAX_ROWS
                && unique_items(
                    sessions.iter().map(|s| (s.project_id.as_str(), s.id.as_str())),
                    MAX_ROWS,
                )
                && sessions
                    .iter()
                    .all(|s| s.project_id == row.project_id && agent_valid(s, scope, Some(&row.id)))
        })
}

fn machine_matches(machine: &Option<String>, scope: &Scope, expected: Option<&str>) -> bool {
    match expected {
        Some("unknown") => machine.is_none() || machine.as_deref() == Some("unknown"),
        Some(target) => machine.as_deref() == Some(target),
        None => scope.machine_id.as_ref().is_none_or(|m| machine.as_ref() == Some(m)),
    }
}

fn stated_role_valid(role: &Option<StatedRole>) -> bool {
    role.as_ref().is_none_or(|sr| {
        id_valid(&sr.role) && sr.stated_at.as_deref().is_none_or(|ts| !ts.is_empty())
    })
}

fn agent_valid(row: &AgentWork, scope: &Scope, expected_machine: Option<&str>) -> bool {
    id_valid(&row.id)
        && scope.includes(&row.project_id)
        && optional_id(&row.machine_id)
        && machine_matches(&row.machine_id, scope, expected_machine)
        && [row.provider.as_str(), &row.lifecycle, &row.role].into_iter().all(id_valid)
        && matches!(row.observation.as_str(), "observed" | "unknown")
        && row.activity.as_deref().is_none_or(|a| matches!(a, "active" | "quiet"))
        && stated_role_valid(&row.stated_role)
        && row.work.as_deref().is_none_or(|items| work_list_valid(items, scope))
}

fn work_list_valid(items: &[WorkItem], scope: &Scope) -> bool {
    if items.len() > MAX_ROWS {
        return false;
    }
    let mut seen = BTreeSet::new();
    items.iter().all(|item| {
        matches!(item.kind.as_str(), "ticket" | "triage")
            && scope.includes(&item.project_id)
            && [item.id.as_str(), &item.key, &item.state].into_iter().all(id_valid)
            && !item.title.is_empty()
            && matches!(item.role.as_str(), "implementer" | "reviewer" | "orchestrator")
            && seen.insert((item.kind.as_str(), item.project_id.as_str(), item.id.as_str()))
    })
}

fn received_preview_valid(text: &str, truncated: bool) -> bool {
    let chars = text.chars().count();
    chars <= MAX_PREVIEW_CHARS && (!truncated || chars == MAX_PREVIEW_CHARS)
}

fn received_valid(row: &ReceivedWork, scope: &Scope) -> bool {
    let base = &row.base;
    let task_meta_ok = base.task_id.is_some()
        || (row.task_key.is_none() && row.task_title.is_none() && row.status_category.is_none());
    let ids = [base.id.as_str(), &base.message_id, &base.origin, &base.kind, &base.delivery_state];
    ids.into_iter().all(id_valid)
        && scope.includes(&base.project_id)
        && scope.parent_id.as_deref() == Some(base.session_id.as_str())
        && optional_id(&base.task_id)
        && task_meta_ok
        && base.meta.expected_response_state.as_deref().is_none_or(id_valid)
        && received_preview_valid(&base.text_preview, base.truncated)
}
