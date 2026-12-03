use super::unavailable_receipt;
use super::{super::Registry, agent_actions};
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_store::{
    Error,
    admission::{OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal},
    identity::{AuthError, ReceiptLocator},
    projects::ReadError,
};
use serde_json::{Value, json};
use std::time::Duration;

impl Registry {
    pub(in crate::registry) async fn message_wire(
        &self,
        access: &str,
        project: Option<&str>,
        receipt: &Receipt,
    ) -> Result<Option<String>, AuthError> {
        let Some(body) = self
            .0
            .config
            .identity
            .raw_bound_message(access, project, receipt)
            .await?
        else {
            return Ok(None);
        };
        let id = serde_json::to_string(&receipt.command_id)
            .map_err(|_| Error::receipt_unavailable(&receipt.command_id, Error::Conflict))?;
        Ok(Some(format!(
            "{{\"command_id\":{id},\"command_outcome\":\"succeeded\",\"data\":{}}}",
            body.get()
        )))
    }

    pub(in crate::registry) async fn bound_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project_hint: Option<&str>,
    ) -> Result<BoundReceipt, AuthError> {
        let identity = &self.0.config.identity;
        let address = identity.receipt_address(access, locator).await?;
        let project = address.project.as_deref();
        if project_hint.is_some_and(|hint| Some(hint) != project) {
            return Err(Error::NotFound.into());
        }
        let (mut receipt, action) = if access.starts_with("owner.access.") {
            (
                identity
                    .owner_receipt(access, project, &address.command_id)
                    .await?,
                None,
            )
        } else {
            agent_receipt(
                identity,
                access,
                project.ok_or(Error::Unauthorized)?,
                &address,
            )
            .await?
        };
        if let ReceiptLocator::Operation(expected) = locator
            && !matches!(&receipt.outcome, ReceiptOutcome::Operation(operation) if operation.id == expected)
        {
            let error = if access.starts_with("owner.access.") {
                Error::receipt_unavailable(&receipt.command_id, Error::NotFound)
            } else {
                Error::NotFound
            };
            return Err(error.into());
        }
        let (raw, waiting_reason) = if address.method == "message_send" {
            (self.message_wire(access, project, &receipt).await?, None)
        } else {
            let waiting = identity
                .hydrate_bound_receipt(access, &address, action, &mut receipt)
                .await
                .map_err(|error| match error {
                    AuthError::Store(Error::ResultExpired) => error,
                    error => Error::receipt_unavailable(&receipt.command_id, error.into()).into(),
                })?;
            (None, waiting)
        };
        Ok((receipt, raw, waiting_reason))
    }

    pub(in crate::registry) async fn await_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
    ) -> Result<WaitedReceipt, AuthError> {
        let deadline = tokio::time::Instant::now() + wait.unwrap_or_default();
        loop {
            let observed = self.bound_receipt(access, locator, project).await;
            if let Some(receipt) = wait_result(observed, deadline, wait.is_some())? {
                return Ok(receipt);
            }
            tokio::time::sleep_until(
                deadline.min(tokio::time::Instant::now() + Duration::from_millis(250)),
            )
            .await;
        }
    }

    pub(in crate::registry) fn receipt_response(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
    ) -> Response {
        self.receipt_with_wait(ext, receipt, admitted, waited, None)
    }

    pub(super) fn receipt_with_wait(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
        waiting_reason: Option<&str>,
    ) -> Response {
        let (status, value) = wire_receipt(receipt, admitted, waited, waiting_reason);
        if is_bulk_receipt(&value) {
            let id = value["command_id"]
                .as_str()
                .expect("wire receipt command ID")
                .to_owned();
            return self.raw_receipt(ext, bulk_wire(value, super::super::BOUNDED_RAW_BYTES), &id);
        }
        let mut response = (self.0.respond)(ext, &value);
        if !response.status().is_success() {
            return super::super::receipt_unavailable_response(
                value["command_id"]
                    .as_str()
                    .expect("wire receipt command ID"),
            );
        }
        *response.status_mut() = status;
        super::super::no_store(&mut response);
        if status == StatusCode::ACCEPTED
            && response.status() == status
            && let Some(id) = value["operation_id"].as_str()
            && let Ok(location) = HeaderValue::from_str(&format!("/v1/operations/{id}"))
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
        response
    }

    pub(super) fn raw_receipt(&self, ext: &Extensions, raw: String, id: &str) -> Response {
        let response = self.raw(ext, raw);
        if response.status().is_success() {
            response
        } else {
            super::super::receipt_unavailable_response(id)
        }
    }
}

type BoundReceipt = (Receipt, Option<String>, Option<&'static str>);
type WaitedReceipt = (Receipt, Option<String>, Option<bool>, Option<&'static str>);

fn wait_result(
    observation: Result<BoundReceipt, AuthError>,
    deadline: tokio::time::Instant,
    waited: bool,
) -> Result<Option<WaitedReceipt>, AuthError> {
    match observation {
        Ok((receipt, raw, reason)) => {
            let running = matches!(&receipt.outcome, ReceiptOutcome::Operation(operation)
                if matches!(operation.state, OperationState::Queued | OperationState::Running));
            Ok(
                (!running || tokio::time::Instant::now() >= deadline).then_some((
                    receipt,
                    raw,
                    waited.then_some(!running),
                    reason,
                )),
            )
        }
        // A wait can overlap the worker's terminal receipt write. Keep
        // observing after a rolled-back lock or serialization conflict.
        Err(AuthError::Store(error))
            if tokio::time::Instant::now() < deadline
                && matches!(error.sqlstate(), Some("55P03" | "40001" | "40P01")) =>
        {
            Ok(None)
        }
        Err(error) => Err(error),
    }
}

async fn agent_receipt(
    identity: &checklist_store::identity::IdentityService,
    access: &str,
    project: &str,
    address: &checklist_store::identity::ReceiptAddress,
) -> Result<(Receipt, Option<checklist_store::identity::AgentAction>), AuthError> {
    let mut result = Err(Error::Unauthorized);
    let ambiguous_alias = matches!(address.method.as_str(), "group_edit" | "triage_save");
    for action in agent_actions(&address.method) {
        result = identity
            .agent_receipt(access, project, action, &address.command_id)
            .await
            .map(|receipt| (receipt, Some(action)));
        if ambiguous_alias {
            // A carried alias has no canonical discriminator in its
            // receipt. Require both live capabilities before exposing it.
            if result.is_err() {
                break;
            }
        } else if !matches!(result, Err(Error::Unauthorized)) {
            break;
        }
    }
    Ok(result?)
}

pub(in crate::registry) fn is_bulk_receipt(value: &Value) -> bool {
    matches!(
        value["data"]["kind"].as_str(),
        Some("task_bulk_edit" | "task_bulk_undo")
    )
}

pub(in crate::registry) fn bulk_wire(mut value: Value, budget: usize) -> String {
    let encoded = value.to_string();
    if encoded.len() <= budget {
        return encoded;
    }
    drop(encoded);
    // Undo reads the original journal payload. A wire response over the
    // transport budget still carries each applied row and its exact revision.
    if let Some(rows) = value["data"]["rows"].as_array_mut() {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            for field in [
                "before",
                "after",
                "before_triages",
                "after_triages",
                "progress",
            ] {
                row.remove(field);
            }
        }
    }
    value.to_string()
}

pub(in crate::registry) fn media_error(
    error: checklist_store::media_authoring::Fault,
) -> ReadError {
    match error {
        checklist_store::media_authoring::Fault::Auth(error) => ReadError::Auth(error),
        checklist_store::media_authoring::Fault::Rule(code, details) => {
            ReadError::Rule(code, details)
        }
    }
}

pub(in crate::registry) fn wire_receipt(
    receipt: Receipt,
    admitted: bool,
    waited: Option<bool>,
    waiting_reason: Option<&str>,
) -> (StatusCode, Value) {
    let id = receipt.command_id;
    let (status, mut value) = match receipt.outcome {
        ReceiptOutcome::Terminal(terminal) => wire_terminal(&id, terminal),
        ReceiptOutcome::Operation(operation) => {
            let (status, mut value) = match operation.state {
                OperationState::Queued | OperationState::Running => {
                    let state = if operation.state == OperationState::Queued {
                        "queued"
                    } else {
                        "running"
                    };
                    (
                        if admitted {
                            StatusCode::ACCEPTED
                        } else {
                            StatusCode::OK
                        },
                        json!({
                            "command_id":id,"command_outcome":if operation.outcome_unknown { "unknown" } else { "accepted" },
                            "data":{"id":operation.id,"state":state,"revision":operation.revision},
                        }),
                    )
                }
                OperationState::Succeeded(body) => wire_terminal(&id, Terminal::Success(body)),
                OperationState::Failed(terminal) => wire_terminal(&id, terminal),
                OperationState::Interrupted(reason) => {
                    let code = match reason {
                        checklist_store::admission::Interruption::Interrupted => {
                            "OPERATION_INTERRUPTED"
                        }
                        checklist_store::admission::Interruption::Restored => "OPERATION_RESTORED",
                    };
                    (
                        StatusCode::CONFLICT,
                        json!({"command_id":id,
                            "command_outcome":if operation.outcome_unknown {"unknown"} else {"rejected"},
                            "error":{"code":code,"details":{"recoverable":operation.recoverable}}
                        }),
                    )
                }
            };
            value["operation_id"] = json!(operation.id);
            (status, value)
        }
        ReceiptOutcome::HistoricalStatus { state } => (
            StatusCode::OK,
            json!({
                "command_id":id,"data":{"state":state},"command_outcome":"historical"
            }),
        ),
    };
    if let Some(finished) = waited {
        value["wait"] = json!({"finished":finished});
    }
    if let Some(reason) = waiting_reason {
        value["data"]["waiting_reason"] = json!(reason);
    }
    (status, value)
}

fn wire_terminal(id: &str, terminal: Terminal) -> (StatusCode, Value) {
    match terminal {
        Terminal::Success(ReceiptBody::Inline(data)) => (
            StatusCode::OK,
            json!({
                "data":data,"command_id":id,"command_outcome":"succeeded"
            }),
        ),
        Terminal::Failure { code, body } => {
            let details = if let Some(ReceiptBody::Inline(data)) = body {
                data
            } else {
                json!({})
            };
            let status = match code.as_str() {
                "INVALID_INPUT" => StatusCode::BAD_REQUEST,
                "FORBIDDEN" | "HUMAN_CHANNEL_REQUIRED" | "POLICY_DENIED" => StatusCode::FORBIDDEN,
                "NOT_FOUND" => StatusCode::NOT_FOUND,
                "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
                "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
                "COMMAND_RESULT_EXPIRED" => StatusCode::GONE,
                "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
                _ => StatusCode::CONFLICT,
            };
            let outcome = if code == "BATCH_REVIEW_RETRY" {
                "not_committed"
            } else {
                "rejected"
            };
            (
                status,
                json!({"error":{"code":code,"details":details},"command_id":id,"command_outcome":outcome}),
            )
        }
        Terminal::Success(ReceiptBody::Payload(_)) => {
            (StatusCode::SERVICE_UNAVAILABLE, unavailable_receipt(id))
        }
    }
}
