//! Activity route metadata, bounded SSE and compatibility request shapes.

mod history;
mod stream;

pub use history::history_response;
pub use stream::Events;

use axum::{
    Json,
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_store::{Error, activity::HistorySubject, projects::ResourceView};
use serde::Deserialize;
use serde_json::json;

pub const EVENTS_PATH: &str = "/v1/events";
pub const HISTORY_PATH: &str = "/v1/projects/{project_id}/history";
pub const HEALTH_PATH: &str = "/v1/projects/{project_id}/tickets/{task_id}/health";
pub const COMMANDS: &[&str] = &["work_health_respond"];
pub const RESET: &str = "scope_or_window_changed";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct HistoryInput {
    pub task_id: Option<String>,
    pub triage_id: Option<String>,
    pub epic_id: Option<String>,
    pub conversation_id: Option<String>,
    pub entity: Option<String>,
    pub cursor: Option<String>,
    pub limit: Option<i64>,
}

impl HistoryInput {
    pub fn subject(&self) -> Result<HistorySubject<'_>, Error> {
        let ids = (
            self.task_id.as_deref(),
            self.triage_id.as_deref(),
            self.epic_id.as_deref(),
            self.conversation_id.as_deref(),
            self.entity.as_deref(),
        );
        Ok(match ids {
            (Some(id), None, None, None, None) => HistorySubject::Task(id),
            (None, Some(id), None, None, None) => HistorySubject::Triage(id),
            (None, None, Some(id), None, None) => HistorySubject::Epic(id),
            (None, None, None, Some(id), None) => HistorySubject::Conversation(id),
            (None, None, None, None, Some("project")) => HistorySubject::Project,
            (None, None, None, None, Some("backup")) => HistorySubject::Backup,
            _ => return Err(Error::InvalidInput),
        })
    }
}

/// Call only with a representation read from the currently authorized snapshot.
pub fn health_response(view: ResourceView, headers: &HeaderMap) -> Response {
    let unchanged = headers.get_all(header::IF_NONE_MATCH).iter().any(|value| {
        value.to_str().is_ok_and(|value| {
            value.split(',').any(|tag| {
                let tag = tag.trim();
                tag.strip_prefix("W/").unwrap_or(tag) == view.etag
            })
        })
    });
    let mut response = if unchanged {
        StatusCode::NOT_MODIFIED.into_response()
    } else {
        Json(view.data).into_response()
    };
    if let Ok(etag) = HeaderValue::from_str(&view.etag) {
        response.headers_mut().insert(header::ETAG, etag);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("private, no-cache"),
    );
    response
}

fn refused(error: Error) -> Response {
    let (status, details) = match error {
        Error::InvalidInput => (StatusCode::BAD_REQUEST, json!({})),
        Error::Unauthorized => (StatusCode::FORBIDDEN, json!({})),
        Error::CursorReset => (StatusCode::CONFLICT, json!({"reason":RESET})),
        _ => (StatusCode::SERVICE_UNAVAILABLE, json!({})),
    };
    (
        status,
        Json(json!({"error":{"code":error.code(),"details":details}})),
    )
        .into_response()
}

/// Apply the worker's exact correlated answer through normal command admission.
pub async fn submit_health_response(
    identity: &checklist_store::identity::IdentityService,
    access: &str,
    lookup: &impl checklist_store::activity::HealthLookup,
    project: &str,
    task: &str,
    args: &serde_json::Value,
    mutation: checklist_store::identity::Mutation<'_>,
) -> Result<checklist_store::admission::Receipt, Error> {
    use checklist_domain::identity::{Audience, Permission};
    use checklist_store::{
        activity::{HealthAnswer, health_respond},
        admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork},
        identity::AgentAction,
        projects::ReadError,
    };
    if mutation.signature.is_some() || !checklist_domain::identity::identifier_valid(task) {
        return Err(Error::InvalidInput);
    }
    let mut fields = args.as_object().cloned().ok_or(Error::InvalidInput)?;
    if fields
        .remove("task_id")
        .is_some_and(|id| id.as_str() != Some(task))
    {
        return Err(Error::InvalidInput);
    }
    let answer: HealthAnswer =
        serde_json::from_value(fields.clone().into()).map_err(|_| Error::InvalidInput)?;
    // Bind the route's task into the command digest.
    fields.insert("task_id".into(), json!(task));
    let normalized = serde_json::Value::Object(fields);
    let subject = identity
        .authenticate(access, Audience::Agent)
        .await
        .map_err(Error::from)?;
    let method = "work_health_respond";
    let action = AgentAction {
        method,
        capability: method,
        role: "worker",
        permission: Permission::Write,
    };
    identity
        .submit_agent(
            access,
            project,
            action,
            mutation.command_id,
            mutation.admission,
            &normalized,
            async |db| {
                let work = match health_respond(db, lookup, &subject, project, task, &answer).await
                {
                    Ok(work) => work,
                    Err(ReadError::Rule(code, details)) => {
                        return Ok(TransactionWork::new(CommandOutcome::Complete(
                            Terminal::Failure {
                                code: code.into(),
                                body: Some(ReceiptBody::Inline(details)),
                            },
                        )));
                    }
                    Err(ReadError::Auth(error)) => return Err(error.into()),
                };
                let mut receipt = TransactionWork::new(CommandOutcome::Complete(
                    Terminal::Success(ReceiptBody::Inline(work.outcome)),
                ));
                receipt.events = work.events;
                Ok(receipt)
            },
        )
        .await
}
