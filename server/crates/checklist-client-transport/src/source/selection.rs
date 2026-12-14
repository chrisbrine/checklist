use super::{
    MAX_SOURCE_FILES,
    failure::{CaptureFailure, check_source_attempt, refusal},
    valid_source_path,
};
use crate::{Error, command::canonical_id, mcp::tool_error_details};
use checklist_domain::identity::identifier_valid;
use reqwest::StatusCode;
use serde_json::{Value, json};

const PATHS: &str = "an array of workspace-relative file paths (up to 50,000 files, 1–1,024 bytes per path). Use / separators, no empty, dot, parent or .git components, backslashes, colons or control characters";
const TICKET: &str = "an exact ticket key in this project or the internal task ID from the claim";

#[derive(Clone, PartialEq, Eq)]
pub struct SourceSelection {
    pub project_id: String,
    task_id: String,
    resolved_id: Option<String>,
    pub attempt_id: String,
    pub ticket_revision: i64,
    pub attempt_revision: i64,
    pub additional_paths: Vec<String>,
}

fn invalid(id: &Value, field: &str, expected: &str) -> Value {
    tool_error_details(
        id.clone(),
        "INVALID_INPUT",
        &format!("Use {expected} for {field}."),
        json!({"field":field,"expected":expected}),
        None,
    )
}

fn paths(args: &Value, id: &Value) -> Result<Vec<String>, Value> {
    let Some(value) = args.get("additional_paths") else {
        return Ok(Vec::new());
    };
    let error = || invalid(id, "additional_paths", PATHS);
    let items = value
        .as_array()
        .filter(|v| v.len() <= MAX_SOURCE_FILES)
        .ok_or_else(error)?;
    items
        .iter()
        .map(|item| {
            item.as_str()
                .filter(|path| valid_source_path(path))
                .map(str::to_owned)
                .ok_or_else(error)
        })
        .collect()
}

impl SourceSelection {
    pub fn parse(args: &Value, id: &Value) -> Result<Self, Value> {
        let fields = args
            .as_object()
            .ok_or_else(|| invalid(id, "arguments", "a source selection object"))?;
        let identifier = |field: &str, expected| {
            args[field]
                .as_str()
                .filter(|s| identifier_valid(s) && !matches!(*s, "." | ".."))
                .map(str::to_owned)
                .ok_or_else(|| invalid(id, field, expected))
        };
        let revision = |field: &str| {
            args[field]
                .as_i64()
                .filter(|n| *n > 0)
                .ok_or_else(|| invalid(id, field, "a positive integer"))
        };
        let attempt_id = args["attempt_id"]
            .as_str()
            .filter(|s| canonical_id(s).is_ok_and(|uuid| !uuid.is_nil()))
            .ok_or_else(|| {
                invalid(
                    id,
                    "attempt_id",
                    "the canonical nonzero UUID of the active attempt",
                )
            })?;
        let selection = Self {
            project_id: identifier("project_id", "the enrolled project ID")?,
            task_id: identifier("task_id", TICKET)?,
            resolved_id: None,
            attempt_id: attempt_id.to_owned(),
            ticket_revision: revision("ticket_revision")?,
            attempt_revision: revision("attempt_revision")?,
            additional_paths: paths(args, id)?,
        };
        const FIELDS: [&str; 6] = [
            "project_id",
            "task_id",
            "attempt_id",
            "ticket_revision",
            "attempt_revision",
            "additional_paths",
        ];
        if fields.keys().any(|k| !FIELDS.contains(&k.as_str())) {
            return Err(invalid(
                id,
                "arguments",
                &format!("only the fields {}", FIELDS.join(", ")),
            ));
        }
        Ok(selection)
    }

    pub fn ticket_id(&self) -> &str {
        self.resolved_id.as_deref().unwrap_or(&self.task_id)
    }

    // Replay compares exactly the original arguments, never re-resolving a mutable key.
    pub fn matches_request(&self, request: Self) -> bool {
        *self
            == Self {
                resolved_id: self.resolved_id.clone(),
                ..request
            }
    }

    pub fn bind_attempt(&mut self, ticket: &Value, workspace: &str) -> Result<(), CaptureFailure> {
        if ticket["active_attempt_id"] != self.attempt_id {
            return Err(refusal("STALE_CLAIM"));
        }
        if ticket["revision"] != self.ticket_revision {
            return Err(refusal("REVISION_CONFLICT"));
        }
        check_source_attempt(ticket, &self.attempt_id, &self.project_id, workspace)?;
        self.resolved_id = ticket["id"].as_str().map(str::to_owned);
        Ok(())
    }

    pub fn validate_ticket(&self, ticket: &Value) -> Result<(), CaptureFailure> {
        let exact = ticket["id"] == self.ticket_id();
        let by_key = self.resolved_id.is_none() && ticket["key"] == self.task_id;
        if ticket["project_id"] != self.project_id
            || !(exact || by_key)
            || !ticket["id"].as_str().is_some_and(identifier_valid)
        {
            return Err(CaptureFailure::RefusedDetailed {
                code: "INVALID_INPUT".into(),
                message: format!("Use {TICKET} for task_id."),
                details: json!({"field":"task_id","expected":TICKET}),
            });
        }
        Ok(())
    }
}

pub fn lookup_failure(error: Error) -> CaptureFailure {
    let code = match error {
        Error::Http(StatusCode::NOT_FOUND) => "NOT_FOUND",
        Error::Http(StatusCode::CONFLICT) => "CONFLICT",
        _ => return error.into(),
    };
    CaptureFailure::RefusedDetailed {
        code: code.into(),
        message: format!("Could not resolve task_id. Use {TICKET}."),
        details: json!({"field":"task_id","expected":TICKET}),
    }
}
