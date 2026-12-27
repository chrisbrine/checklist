use checklist_store_core::Error;
use checklist_wire_overview::{
    ActiveAttemptRow, OverviewRequestRow, OverviewTicketRow, ProjectCountRow, RecentReviewRow,
};
use serde_json::Value;

pub(crate) fn project_count_rows(rows: Vec<Value>) -> Result<Vec<ProjectCountRow>, Error> {
    rows.into_iter().map(project_count_row).collect()
}

pub(crate) fn overview_ticket_rows(rows: Vec<Value>) -> Result<Vec<OverviewTicketRow>, Error> {
    rows.into_iter().map(overview_ticket_row).collect()
}

pub(crate) fn recent_review_rows(rows: Vec<Value>) -> Result<Vec<RecentReviewRow>, Error> {
    rows.into_iter().map(recent_review_row).collect()
}

pub(crate) fn summary_request_rows(rows: Vec<Value>) -> Result<Vec<OverviewRequestRow>, Error> {
    rows.into_iter()
        .map(|row| serde_json::from_value(row).map_err(|_| Error::Conflict))
        .collect()
}

fn project_count_row(row: Value) -> Result<ProjectCountRow, Error> {
    Ok(ProjectCountRow {
        id: required_str(&row, "id")?,
        project_id: required_str(&row, "project_id")?,
        ticket_count: decimal_field(&row, "ticket_count")?,
    })
}

fn overview_ticket_row(row: Value) -> Result<OverviewTicketRow, Error> {
    let attempt = row
        .get("active_work")
        .filter(|value| !value.is_null())
        .map(active_attempt_row)
        .transpose()?;
    Ok(OverviewTicketRow {
        project_id: required_str(&row, "project_id")?,
        id: required_str(&row, "id")?,
        key: required_str(&row, "key")?,
        title: required_str(&row, "title")?,
        revision: decimal_field(&row, "revision")?,
        status_id: required_str(&row, "status_id")?,
        category: required_str(&row, "status_category")?,
        status_name: required_str(&row, "status_name")?,
        readiness: required_str(&row, "readiness")?,
        completed_at: optional_non_empty(&row, "completed_at"),
        attempt,
    })
}

fn active_attempt_row(work: &Value) -> Result<ActiveAttemptRow, Error> {
    let state = required_str(work, "session_state")?;
    let handler = if state == "owner" {
        Some("You".to_owned())
    } else {
        optional_non_empty(work, "session_label")
    };
    Ok(ActiveAttemptRow {
        phase: required_str(work, "phase")?,
        handler,
        provider: optional_non_empty(work, "provider"),
        state,
        last_checkpoint: optional_non_empty(work, "last_checkpoint"),
        waiting_for_resource: optional_non_empty(work, "waiting_for_resource"),
    })
}

fn recent_review_row(row: Value) -> Result<RecentReviewRow, Error> {
    Ok(RecentReviewRow {
        project_id: required_str(&row, "project_id")?,
        id: required_str(&row, "id")?,
        task_id: required_str(&row, "task_id")?,
        key: required_str(&row, "task_key")?,
        title: required_str(&row, "task_title")?,
        verdict: required_str(&row, "verdict")?,
        created_at: required_str(&row, "created_at")?,
    })
}

fn required_str(row: &Value, field: &str) -> Result<String, Error> {
    row.get(field)
        .and_then(Value::as_str)
        .map(str::to_owned)
        .ok_or(Error::Conflict)
}

fn optional_non_empty(row: &Value, field: &str) -> Option<String> {
    row.get(field)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|value| !value.is_empty())
        .map(str::to_owned)
}

fn decimal_field(row: &Value, field: &str) -> Result<String, Error> {
    match row.get(field) {
        Some(Value::String(text)) => Ok(text.clone()),
        Some(Value::Number(num)) => num
            .as_u64()
            .map(|value| value.to_string())
            .ok_or(Error::Conflict),
        _ => Err(Error::Conflict),
    }
}
