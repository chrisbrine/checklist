use super::unavailable_receipt;
use super::{
    super::{ActiveReceiptWait, ReceiptWaitDeadline, Registry},
    agent_actions,
};
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_api::activity::StreamAuthority;
use checklist_store_admission::{OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal};
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{AgentAction, ReceiptAddress, ReceiptLocator};
use serde_json::{Value, json};
use std::{
    future::{Future, poll_fn},
    pin::pin,
    sync::{Arc, OnceLock},
    task::Poll,
    time::Duration,
};
use tokio::time::{Instant, sleep_until};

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

    async fn bound_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project_hint: Option<&str>,
        protection: &ReceiptWaitProtection<'_>,
    ) -> Result<BoundReceipt, AuthError> {
        let identity = &self.0.config.identity;
        let address = Arc::new(identity.receipt_address(access, locator).await?);
        let project = address.project.as_deref();
        if project_hint.is_some_and(|hint| Some(hint) != project) {
            return Err(Error::NotFound.into());
        }
        let owner = access.starts_with("owner.access.");
        let actions: Arc<[_]> = if owner {
            Vec::new()
        } else {
            agent_actions(&address.method)
        }
        .into();
        self.cover_receipt(access, &address, &actions, protection, owner)
            .await?;
        let (mut receipt, action) = if owner {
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
                &actions,
            )
            .await?
        };
        if let ReceiptLocator::Operation(expected) = locator
            && !matches!(&receipt.outcome, ReceiptOutcome::Operation(operation) if operation.id == expected)
        {
            let error = if owner {
                Error::receipt_unavailable(&receipt.command_id, Error::NotFound)
            } else {
                Error::NotFound
            };
            return Err(error.into());
        }
        protection.authorize();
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

    async fn cover_receipt(
        &self,
        access: &str,
        address: &Arc<ReceiptAddress>,
        actions: &Arc<[AgentAction]>,
        protection: &ReceiptWaitProtection<'_>,
        owner: bool,
    ) -> Result<(), AuthError> {
        if protection.proof.get().is_some() {
            return Ok(());
        }
        match self
            .receipt_response_authority(access, address.clone(), Some(actions.clone()))
            .await
        {
            Ok(authority) => {
                protection.proof.get_or_init(|| authority);
                Ok(())
            }
            Err(AuthError::Store(Error::Unauthorized)) if owner => {
                let authority = self
                    .receipt_response_authority(access, address.clone(), None)
                    .await?;
                protection.proof.get_or_init(|| authority);
                Err(Error::receipt_unavailable(&address.command_id, Error::Unauthorized).into())
            }
            Err(error) => Err(error),
        }
    }

    pub(in crate::registry) async fn await_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
        transport: Option<&ReceiptWaitDeadline>,
    ) -> (Result<WaitedReceipt, AuthError>, Option<StreamAuthority>) {
        let protection = ReceiptWaitProtection::new(wait, transport);
        let result = wait_for_receipt(
            || self.bound_receipt(access, locator, project, &protection),
            wait,
        )
        .await;
        let proof = protection.proof.into_inner();
        let result = match result {
            Err(AuthError::Store(Error::ReceiptUnavailable { cause, .. })) if proof.is_none() => {
                Err((*cause).into())
            }
            result => result,
        };
        (result, proof)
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

struct ReceiptWaitProtection<'a> {
    transport: Option<&'a ReceiptWaitDeadline>,
    active: OnceLock<ActiveReceiptWait<'a>>,
    proof: OnceLock<StreamAuthority>,
}

impl<'a> ReceiptWaitProtection<'a> {
    fn new(wait: Option<Duration>, transport: Option<&'a ReceiptWaitDeadline>) -> Self {
        Self {
            transport: transport.filter(|_| wait.is_some_and(|duration| !duration.is_zero())),
            active: OnceLock::new(),
            proof: OnceLock::new(),
        }
    }

    fn authorize(&self) {
        if let Some(transport) = self.transport {
            self.active.get_or_init(|| transport.begin());
        }
    }
}

const RECEIPT_POLL_INTERVAL: Duration = Duration::from_millis(250);
const RECEIPT_WAKE_MARGIN: Duration = Duration::from_millis(50);

async fn wait_for_receipt<F: Future<Output = Result<BoundReceipt, AuthError>>>(
    mut observe: impl FnMut() -> F,
    wait: Option<Duration>,
) -> Result<WaitedReceipt, AuthError> {
    let Some(duration) = wait.filter(|duration| !duration.is_zero()) else {
        return observe()
            .await
            .map(|receipt| observed_reply(receipt, wait.is_some()));
    };
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        let result = read_before_deadline(observe(), deadline).await;
        let observed_at = Instant::now();
        if observed_at >= deadline {
            break;
        }
        let wake_at = observed_at + RECEIPT_POLL_INTERVAL;
        let no_time_to_poll = deadline.saturating_duration_since(wake_at) <= RECEIPT_WAKE_MARGIN;
        match result {
            Ok(receipt) => {
                let reply = observed_reply(receipt, true);
                if reply.2 == Some(true) || no_time_to_poll {
                    return Ok(reply);
                }
            }
            Err(error) if !retryable_receipt_read(&error) => return Err(error),
            Err(_) if no_time_to_poll => break,
            Err(_) => {}
        }
        sleep_until(wake_at).await;
    }
    Err(Error::Database(None).into())
}

async fn read_before_deadline<F: Future<Output = Result<BoundReceipt, AuthError>>>(
    read: F,
    deadline: Instant,
) -> Result<BoundReceipt, AuthError> {
    let mut read = pin!(read);
    let read = poll_fn(|cx| {
        // The timer can round a fractional deadline up to the next tick.
        if Instant::now() >= deadline {
            return Poll::Ready(Err(Error::Database(None).into()));
        }
        read.as_mut().poll(cx)
    });
    tokio::select! {
        biased;
        _ = sleep_until(deadline) => Err(Error::Database(None).into()),
        _result = read => _result,
    }
}

fn retryable_receipt_read(error: &AuthError) -> bool {
    // A wait can overlap the worker's terminal receipt write.
    matches!(error, AuthError::Store(error)
        if matches!(error.sqlstate(), Some("55P03" | "40001" | "40P01")))
}

fn observed_reply((receipt, raw, reason): BoundReceipt, waited: bool) -> WaitedReceipt {
    let pending = matches!(&receipt.outcome, ReceiptOutcome::Operation(operation)
        if matches!(operation.state, OperationState::Queued | OperationState::Running));
    (receipt, raw, waited.then_some(!pending), reason)
}

async fn agent_receipt(
    identity: &checklist_store_runtime::identity::IdentityService,
    access: &str,
    project: &str,
    address: &ReceiptAddress,
    actions: &[AgentAction],
) -> Result<(Receipt, Option<AgentAction>), AuthError> {
    let mut result = Err(Error::Unauthorized);
    let ambiguous_alias = matches!(address.method.as_str(), "group_edit" | "triage_save");
    for &action in actions {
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

pub(in crate::registry) fn media_error(error: checklist_store_media_authoring::Fault) -> ReadError {
    match error {
        checklist_store_media_authoring::Fault::Auth(error) => ReadError::Auth(error),
        checklist_store_media_authoring::Fault::Rule(code, details) => {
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
                        checklist_store_admission::Interruption::Interrupted => {
                            "OPERATION_INTERRUPTED"
                        }
                        checklist_store_admission::Interruption::Restored => "OPERATION_RESTORED",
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

#[cfg(test)]
mod tests;
