use crate::dto::{
    ActivityPage, ActivityRow, AgentWork, ComputerWork, Page, ReceivedWork, StatedRole, WorkItem,
};
use checklist_wire_reads::protocol::{
    MAX_ROWS, PAGE_BYTES, SMALL_PAGE_BYTES, cursor_valid, decimal_u64, decode_envelope, id_valid,
    optional_id, pagination_valid, scope_includes, scope_projects_valid, unique_items,
};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::collections::BTreeSet;

const INVALID: &str = "Invalid or out-of-scope Checklist people projection";
pub(super) const MAX_KIND_CHARS: usize = 128;
pub(super) const MAX_REASON_CHARS: usize = 256;
pub(super) const MAX_PREVIEW_CHARS: usize = 2048;

const MAX_LABEL_CHARS: usize = 128;
const MAX_TITLE_CHARS: usize = 256;
const MAX_SHORT_CHARS: usize = 64;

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
        page_valid(
            page,
            scope,
            |row| (&row.project_id, &row.id),
            |row| computer_valid(row, scope),
        )
    })
}

pub fn decode_agents(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Page<AgentWork>>(body, selected, SMALL_PAGE_BYTES, |page, scope| {
        page_valid(
            page,
            scope,
            |row| (&row.project_id, &row.id),
            |row| agent_valid(row, scope, None),
        )
    })
}

pub fn decode_agent_received(body: &str, selected: &str) -> Result<String, &'static str> {
    decode::<Page<ReceivedWork>>(body, selected, SMALL_PAGE_BYTES, |page, scope| {
        page_valid(
            page,
            scope,
            |row| (&row.project_id, &row.id),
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

fn total_valid(page: &ActivityPage) -> bool {
    let len = page.rows.len() as u64;
    let paged = page.has_more || page.previous_cursor.is_some();
    decimal_u64(&page.total).is_some_and(|count| {
        if paged {
            len > 0 && count > len
        } else {
            count == len
        }
    })
}

fn activity_valid(page: &ActivityPage, scope: &Scope) -> bool {
    page.schema_version == 1
        && page.workspace_version == 1
        && page.surface == "activity"
        && page.project_id == scope.project_id
        && scope.parent_id.is_none()
        && scope.machine_id.is_none()
        && total_valid(page)
        && pagination_valid(page.rows.len(), page.has_more, &page.next_cursor)
        && page.previous_cursor.as_deref().is_none_or(cursor_valid)
        && unique_items(
            page.rows
                .iter()
                .map(|row| (row.project_id.as_str(), row.id.as_str())),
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
    let Some(count) = decimal_u64(&row.session_count) else {
        return false;
    };
    let head_ok = id_valid(&row.id)
        && scope.machine_id.as_ref().is_none_or(|id| id == &row.id)
        && scope.includes(&row.project_id)
        && bounded_text(&row.label, MAX_LABEL_CHARS)
        && row
            .name_source
            .as_deref()
            .is_none_or(|s| matches!(s, "verified" | "reported" | "unknown"))
        && optional_short_id(&row.platform);
    head_ok
        && row
            .sessions
            .as_deref()
            .is_none_or(|s| embedded_sessions_valid(row, s, count, scope))
}

fn embedded_sessions_valid(
    computer: &ComputerWork,
    sessions: &[AgentWork],
    count: u64,
    scope: &Scope,
) -> bool {
    sessions.len() <= MAX_ROWS
        && (sessions.len() as u64) <= count
        && unique_items(
            sessions
                .iter()
                .map(|s| (s.project_id.as_str(), s.id.as_str())),
            MAX_ROWS,
        )
        && sessions.iter().all(|s| {
            s.project_id == computer.project_id && agent_valid(s, scope, Some(&computer.id))
        })
}

fn agent_valid(row: &AgentWork, scope: &Scope, expected_machine: Option<&str>) -> bool {
    agent_identity_valid(row, scope, expected_machine) && agent_details_valid(row)
}

fn agent_identity_valid(row: &AgentWork, scope: &Scope, expected_machine: Option<&str>) -> bool {
    let machine_ok = match expected_machine.or(scope.machine_id.as_deref()) {
        Some("unknown") => row.machine_id.is_none() || row.machine_id.as_deref() == Some("unknown"),
        Some(machine) => row.machine_id.as_deref() == Some(machine),
        None => true,
    };
    id_valid(&row.id)
        && scope.includes(&row.project_id)
        && optional_id(&row.machine_id)
        && machine_ok
        && bounded_text(&row.label, MAX_LABEL_CHARS)
        && id_valid(&row.provider)
        && id_valid(&row.lifecycle)
        && id_valid(&row.role)
}

fn agent_details_valid(row: &AgentWork) -> bool {
    let obs_ok = matches!(row.observation.as_str(), "observed" | "unknown");
    let contact_ok = row
        .last_contact
        .as_deref()
        .is_none_or(|ts| row.observation == "observed" && bounded_text(ts, MAX_SHORT_CHARS));
    let activity_ok = row
        .activity
        .as_deref()
        .is_none_or(|a| matches!(a, "active" | "quiet"));
    let meta_ok = optional_short_id(&row.platform)
        && optional_short_id(&row.environment)
        && row.stated_role.as_ref().is_none_or(stated_role_valid);
    obs_ok
        && contact_ok
        && activity_ok
        && meta_ok
        && row
            .work
            .as_deref()
            .is_none_or(|items| work_list_valid(items, &row.project_id))
}

fn stated_role_valid(stated: &StatedRole) -> bool {
    bounded_text(&stated.role, MAX_SHORT_CHARS)
        && stated
            .note
            .as_deref()
            .is_none_or(|note| note.chars().count() <= MAX_REASON_CHARS)
        && stated
            .stated_at
            .as_deref()
            .is_none_or(|ts| bounded_text(ts, MAX_SHORT_CHARS))
}

fn work_list_valid(items: &[WorkItem], owner_project: &str) -> bool {
    if items.len() > MAX_ROWS {
        return false;
    }
    let mut seen = BTreeSet::new();
    items.iter().all(|item| {
        work_item_valid(item, owner_project)
            && seen.insert((
                item.kind.as_str(),
                item.project_id.as_str(),
                item.id.as_str(),
            ))
    })
}

fn work_item_valid(item: &WorkItem, owner_project: &str) -> bool {
    matches!(item.kind.as_str(), "ticket" | "triage")
        && item.project_id == owner_project
        && id_valid(&item.id)
        && id_valid(&item.key)
        && bounded_text(&item.title, MAX_TITLE_CHARS)
        && bounded_text(&item.state, MAX_SHORT_CHARS)
        && matches!(
            item.role.as_str(),
            "implementer" | "reviewer" | "orchestrator"
        )
        && item
            .since
            .as_deref()
            .is_none_or(|ts| bounded_text(ts, MAX_SHORT_CHARS))
}

fn received_valid(row: &ReceivedWork, scope: &Scope) -> bool {
    received_scope_valid(row, scope) && received_body_valid(row)
}

fn received_scope_valid(row: &ReceivedWork, scope: &Scope) -> bool {
    let task_meta_ok = row.task_id.is_some()
        || (row.task_key.is_none() && row.task_title.is_none() && row.status_category.is_none());
    id_valid(&row.id)
        && scope.includes(&row.project_id)
        && scope.parent_id.as_deref() == Some(row.session_id.as_str())
        && optional_id(&row.task_id)
        && task_meta_ok
        && optional_id(&row.task_key)
        && row
            .task_title
            .as_deref()
            .is_none_or(|t| bounded_text(t, MAX_TITLE_CHARS))
        && optional_short_id(&row.status_category)
}

fn received_meta_valid(row: &ReceivedWork) -> bool {
    row.purpose
        .as_deref()
        .is_none_or(|v| bounded_text(v, MAX_SHORT_CHARS))
        && row
            .action_requested
            .as_deref()
            .is_none_or(|v| bounded_text(v, MAX_TITLE_CHARS))
        && row
            .expected_response_state
            .as_deref()
            .is_none_or(|v| bounded_text(v, MAX_SHORT_CHARS))
}

fn received_body_valid(row: &ReceivedWork) -> bool {
    let preview_chars = row.text_preview.chars().count();
    id_valid(&row.message_id)
        && bounded_text(&row.sender, MAX_LABEL_CHARS)
        && id_valid(&row.origin)
        && id_valid(&row.kind)
        && bounded_text(&row.created_at, MAX_SHORT_CHARS)
        && id_valid(&row.delivery_state)
        && received_meta_valid(row)
        && preview_chars <= MAX_PREVIEW_CHARS
        && (!row.truncated || preview_chars == MAX_PREVIEW_CHARS)
}

fn bounded_text(value: &str, max_chars: usize) -> bool {
    !value.is_empty() && value.chars().count() <= max_chars
}

fn optional_short_id(value: &Option<String>) -> bool {
    value
        .as_deref()
        .is_none_or(|v| id_valid(v) && v.chars().count() <= MAX_SHORT_CHARS)
}
