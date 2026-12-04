//! Activity route metadata, bounded SSE and compatibility request shapes.

mod history;
mod stream;

pub use history::history_response;
pub use stream::{Events, HEARTBEAT, SEND_BUDGET, StreamAuthority};

#[cfg(feature = "difftest-fixture")]
use axum::http::{HeaderMap, HeaderValue, header};
use axum::{
    Json,
    http::StatusCode,
    response::{IntoResponse, Response},
};
use checklist_store_activity_service::activity::HistorySubject;
use checklist_store_core::Error;
#[cfg(feature = "difftest-fixture")]
use checklist_store_projects::ResourceView;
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
    conversation_id: Option<String>,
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
#[cfg(feature = "difftest-fixture")]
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

#[cfg(feature = "difftest-fixture")]
pub struct HealthResponse<'a> {
    pub project: &'a str,
    pub task: &'a str,
    pub args: &'a serde_json::Value,
    pub mutation: checklist_store_runtime::identity::Mutation<'a>,
}

/// Apply the worker's exact correlated answer through normal command admission.
#[cfg(feature = "difftest-fixture")]
pub async fn submit_health_response(
    identity: &checklist_store_runtime::identity::IdentityService,
    access: &str,
    lookup: &impl checklist_store_activity_service::activity::HealthLookup,
    response: HealthResponse<'_>,
) -> Result<checklist_store_admission::Receipt, Error> {
    let HealthResponse {
        project,
        task,
        args,
        mutation,
    } = response;
    let (normalized, answer) = command_answer(task, args, &mutation)?;
    let subject = identity
        .authenticate(access, checklist_domain::identity::Audience::Agent)
        .await?;
    let action = identity
        .agent_project_action(access, project, &health_actions())
        .await?;
    identity
        .submit_agent(
            access,
            checklist_store_runtime::identity::AgentCommand {
                project,
                action,
                mutation,
                args: &normalized,
            },
            async |db| apply_answer(db, lookup, &subject, project, task, &answer).await,
        )
        .await
}

pub async fn submit_registry_health(
    identity: &checklist_store_runtime::identity::IdentityService,
    access: &str,
    project: &str,
    task: &str,
    args: &serde_json::Value,
    mutation: checklist_store_runtime::identity::Mutation<'_>,
) -> Result<checklist_store_admission::Receipt, Error> {
    let (normalized, answer) = command_answer(task, args, &mutation)?;
    let subject = identity
        .authenticate(access, checklist_domain::identity::Audience::Agent)
        .await?;
    let action = identity
        .agent_project_action(access, project, &health_actions())
        .await?;
    identity
        .submit_agent_boxed(
            access,
            checklist_store_runtime::identity::AgentCommand {
                project,
                action,
                mutation,
                args: &normalized,
            },
            (subject, project.to_owned(), task.to_owned(), answer),
            |db, (subject, project, task, answer)| {
                Box::pin(apply_answer(
                    db,
                    &checklist_store_runtime::production::Health,
                    subject,
                    project,
                    task,
                    answer,
                ))
            },
        )
        .await
}

fn health_actions() -> [checklist_store_runtime::identity::AgentAction; 2] {
    ["worker", "reviewer"].map(|role| checklist_store_runtime::identity::AgentAction {
        method: "work_health_respond",
        capability: "work_health_respond",
        role,
        permission: checklist_domain::identity::Permission::Write,
    })
}

fn command_answer(
    task: &str,
    args: &serde_json::Value,
    mutation: &checklist_store_runtime::identity::Mutation<'_>,
) -> Result<
    (
        serde_json::Value,
        checklist_store_activity_service::activity::HealthAnswer,
    ),
    Error,
> {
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
    let answer = serde_json::from_value(fields.clone().into()).map_err(|_| Error::InvalidInput)?;
    fields.insert("task_id".into(), json!(task));
    Ok((serde_json::Value::Object(fields), answer))
}

async fn apply_answer(
    db: &mut sqlx::PgConnection,
    lookup: &impl checklist_store_activity_service::activity::HealthLookup,
    subject: &checklist_store_runtime::identity::Subject,
    project: &str,
    task: &str,
    answer: &checklist_store_activity_service::activity::HealthAnswer,
) -> Result<
    checklist_store_admission::TransactionWork<checklist_store_admission::CommandOutcome>,
    Error,
> {
    use checklist_store_admission::{CommandOutcome, ReceiptBody, Terminal, TransactionWork};
    use checklist_store_projects::ReadError;
    use checklist_store_runtime::activity::health_respond;
    let work = match health_respond(db, lookup, subject, project, task, answer).await {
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
    let mut receipt = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
        ReceiptBody::Inline(work.outcome),
    )));
    receipt.events = work.events;
    Ok(receipt)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn health_answer_actions_require_exact_write_capability_for_each_role() {
        let actions = health_actions();
        assert_eq!(actions.map(|action| action.role), ["worker", "reviewer"]);
        for action in actions {
            assert_eq!(action.method, "work_health_respond");
            assert_eq!(action.capability, action.method);
            assert!(action.permission == checklist_domain::identity::Permission::Write);
        }
    }

    #[test]
    fn health_answer_normalization_preserves_the_exact_task_and_request() {
        let mutation = checklist_store_runtime::identity::Mutation {
            command_id: "synthetic-command",
            admission: None,
            signature: None,
        };
        for answer in [
            json!({"progress":"captured progress"}),
            json!({"known_wait":"fixture wait"}),
        ] {
            let mut args = answer;
            args["expected_revision"] = json!(7);
            args["request_id"] = json!("health-request");
            let mut explicit = args.clone();
            explicit["task_id"] = json!("task-one");
            for supplied in [&args, &explicit] {
                let (normalized, answer) = command_answer("task-one", supplied, &mutation).unwrap();
                assert_eq!(normalized["task_id"], "task-one");
                assert_eq!(answer.request_id, "health-request");
                assert_eq!(answer.expected_revision, 7);
            }
            args["task_id"] = json!("other-task");
            assert!(matches!(
                command_answer("task-one", &args, &mutation),
                Err(Error::InvalidInput)
            ));
        }
    }
}
