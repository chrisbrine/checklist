//! Pure wire query, filter, and limit parsing for `session_inbox` (CL-646, CL-650).

use crate::{
    delivery_timeline::{build_timeline, sanitize_route_receipt},
    inbox_projection::{InboxView, NotificationRefPayload, parse_action_types, parse_opt_str},
};
use serde_json::{Value, json};

pub type QueryError = (&'static str, Value);

#[derive(Clone, Debug)]
pub struct InboxQuery<'a> {
    pub attempt: Option<&'a str>,
    pub cursor: Option<&'a str>,
    pub limit: Option<u64>,
    pub view: Option<InboxView>,
    pub task_id: Option<&'a str>,
    pub triage_id: Option<&'a str>,
    pub action_types: Option<Vec<String>>,
    pub since_cursor: Option<&'a str>,
    pub delivery_id: Option<&'a str>,
    pub message_id: Option<&'a str>,
    pub notification_ref: Option<&'a str>,
}

impl<'a> InboxQuery<'a> {
    /// Any page, filter, view, or exact-pointer selector enables a scoped inbox read.
    pub fn parse(args: &'a Value) -> Result<Option<Self>, QueryError> {
        let (attempt, cursor, limit) = (
            opt_arg(args, "attempt_id")?,
            opt_arg(args, "cursor")?,
            page_limit(&args["limit"])?,
        );
        let (view, task_id, triage_id, since_cursor, action_types) = parse_action_filters(args)?;
        let (delivery_id, message_id, notification_ref) = parse_pointer_filters(args)?;
        let query = Self {
            attempt,
            cursor,
            limit,
            view,
            task_id,
            triage_id,
            action_types,
            since_cursor,
            delivery_id,
            message_id,
            notification_ref,
        };
        Ok(query.has_selector().then_some(query))
    }

    fn has_selector(&self) -> bool {
        self.attempt.is_some()
            || self.cursor.is_some()
            || self.limit.is_some()
            || self.uses_actionable_view()
            || self.is_exact_pointer()
    }

    pub fn is_exact_pointer(&self) -> bool {
        self.delivery_id.is_some() || self.message_id.is_some() || self.notification_ref.is_some()
    }

    pub fn uses_actionable_view(&self) -> bool {
        self.view.is_some()
            || self.task_id.is_some()
            || self.triage_id.is_some()
            || self.action_types.is_some()
            || self.since_cursor.is_some()
    }
}

type ActionFilters<'a> = (
    Option<InboxView>,
    Option<&'a str>,
    Option<&'a str>,
    Option<&'a str>,
    Option<Vec<String>>,
);

fn parse_action_filters(args: &Value) -> Result<ActionFilters<'_>, QueryError> {
    let view = parse_view_opt(opt_arg(args, "view")?)?;
    let (task_id, triage_id, since_cursor) = (
        opt_arg(args, "task_id")?,
        opt_arg(args, "triage_id")?,
        opt_arg(args, "since_cursor")?,
    );
    let action_types = parse_action_types(&args["action_types"])
        .map_err(|(f, e)| ("INVALID_INPUT", json!({"field": f, "expected": e})))?;
    Ok((view, task_id, triage_id, since_cursor, action_types))
}

type PointerFilters<'a> = (Option<&'a str>, Option<&'a str>, Option<&'a str>);

fn parse_pointer_filters(args: &Value) -> Result<PointerFilters<'_>, QueryError> {
    Ok((
        opt_arg(args, "delivery_id")?,
        opt_arg(args, "message_id")?,
        opt_arg(args, "notification_ref")?,
    ))
}

fn opt_arg<'a>(args: &'a Value, field: &'static str) -> Result<Option<&'a str>, QueryError> {
    parse_opt_str(args, field).map_err(|f| ("INVALID_INPUT", json!({"field": f})))
}

fn parse_view_opt(raw: Option<&str>) -> Result<Option<InboxView>, QueryError> {
    raw.map(|v| {
        InboxView::parse(v).map_err(|(f, e)| ("INVALID_INPUT", json!({"field": f, "expected": e})))
    })
    .transpose()
}

/// The schema declares `limit` a JSON integer of at least 0, which admits
/// integer-valued numbers such as `1.0` and `-0`. Those page like the
/// equivalent integer; any other value is refused with its field.
fn page_limit(value: &Value) -> Result<Option<u64>, QueryError> {
    if value.is_null() {
        return Ok(None);
    }
    if let Some(limit) = value.as_u64() {
        return Ok(Some(limit));
    }
    match value.as_f64() {
        // A float cast saturates, and the page size is capped later.
        Some(limit) if limit.fract() == 0.0 && limit >= 0.0 => Ok(Some(limit as u64)),
        _ => Err((
            "INVALID_INPUT",
            json!({"field":"limit","expected":"integer of at least 0"}),
        )),
    }
}

/// Validate an opened `notification_ref` payload against caller generation, explicit selectors,
/// and accessible projects.
pub fn validate_opened_pointer(
    opened: NotificationRefPayload,
    caller_gen: i64,
    projects: &[String],
    (explicit_project, delivery_id, message_id): (Option<&str>, Option<&str>, Option<&str>),
) -> Result<(String, Option<String>, Option<String>), PointerError> {
    if opened.g != caller_gen {
        return Err(PointerError::Forbidden(
            "notification_ref belongs to a stale session generation.",
        ));
    }
    if explicit_project.is_some_and(|p| p != opened.p)
        || delivery_id.is_some_and(|d| d != opened.d)
        || message_id.is_some_and(|m| m != opened.m)
    {
        return Err(PointerError::InvalidInput);
    }
    if !projects.iter().any(|p| p == &opened.p) {
        return Err(PointerError::Unauthorized);
    }
    Ok((opened.p, Some(opened.d), Some(opened.m)))
}

/// Resolve target project for a plain `delivery_id` / `message_id` exact pointer read.
pub fn select_pointer_project(
    projects: &[String],
    explicit_project: Option<&str>,
) -> Result<String, PointerError> {
    let project = explicit_project
        .map(str::to_owned)
        .or_else(|| (projects.len() == 1).then(|| projects[0].clone()))
        .ok_or(PointerError::MissingProject)?;
    if !projects.iter().any(|p| p == &project) {
        return Err(PointerError::Unauthorized);
    }
    Ok(project)
}

pub enum PointerError {
    Forbidden(&'static str),
    InvalidInput,
    MissingProject,
    Unauthorized,
}

/// Project one `message_delivery_list` row with normalized state, route receipts, and timeline.
pub fn format_delivery_row(
    mut row: Value,
    (transport, history): (Option<&Value>, Option<&Value>),
    (reaction, disposition): (Option<String>, Option<String>),
    route_receipt: Option<Value>,
    format_ts: fn(i64) -> Option<String>,
) -> Value {
    if let Some(p) = route_receipt {
        row["route_receipt"] = p;
    }
    let arr = history.and_then(Value::as_array);
    let receipts: Vec<Value> = match arr {
        Some(es) => es.iter().filter_map(sanitize_route_receipt).collect(),
        None => transport
            .and_then(sanitize_route_receipt)
            .into_iter()
            .collect(),
    };
    let raw = row["state"].as_str().unwrap_or("queued").to_owned();
    for f in ["addressed_at", "fenced_at"] {
        if let Some(text) = row.get(f).and_then(Value::as_i64).and_then(format_ts) {
            row[f] = json!(text);
        }
    }
    if let Some(r) = reaction {
        row["reaction"] = json!(r);
    }
    if let Some(d) = disposition {
        row["disposition_id"] = json!(d);
    }
    let received =
        row["acknowledged_at"].is_string() && matches!(raw.as_str(), "acknowledged" | "addressed");
    let addressed = raw == "addressed" || !row["addressed_at"].is_null();
    let state = match raw.as_str() {
        "addressed" | "acknowledged" => "acknowledged",
        "fenced" | "quarantined" | "delivered" => raw.as_str(),
        _ => "queued",
    };
    row["timeline"] = json!(build_timeline(&row, &receipts));
    row["explicitly_received"] = json!(received);
    row["addressed"] = json!(addressed);
    row["state"] = json!(state);
    row["route_receipts"] = json!(receipts);
    row
}

#[cfg(test)]
mod tests;
