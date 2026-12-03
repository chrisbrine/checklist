use super::{Registry, bearer, single};
pub(super) use crate::base::unavailable_receipt;
use axum::{
    Router,
    body::to_bytes,
    extract::{Path, Query, Request, State},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
    routing::{get, post},
};
use checklist_domain::identity::{Permission, identifier_valid};
use checklist_store::{
    Error,
    admission::{CommandId, OperationState, Receipt, ReceiptBody, ReceiptOutcome, Terminal},
    identity::{AgentAction, AgentCommand, AuthError, Mutation, ReceiptLocator},
    projects::ReadError,
};
use serde::Deserialize;
use serde_json::{Value, json, value::RawValue};
use std::{collections::BTreeMap, time::Duration};

pub(super) const PROJECT_COMMANDS: &[&str] = &[
    "project_create",
    "project_edit",
    "project_archive",
    "epic_create",
    "epic_edit",
    "epic_delete",
    "group_membership",
    "status_create",
    "status_edit",
    "status_retire",
    "tag_create",
    "tag_edit",
    "tag_retire",
    "task_create",
    "task_edit",
    "task_transition",
    "task_archive",
    "task_link",
    "relation_import",
    "task_bulk_edit",
    "task_bulk_undo",
];

pub(super) const COMPATIBILITY_COMMANDS: &[&str] = &[
    "policy_propose",
    "policy_apply",
    "policy_acknowledge",
    "session_update",
    "project_icon_clear",
];

pub(super) fn router(registry: Registry) -> Router {
    Router::new()
        .route("/v1/commands/{method}", post(command).get(command_status))
        .route("/v1/operations/{operation_id}", get(operation))
        .route("/v1/operations/{operation_id}/wait", get(operation_wait))
        .with_state(registry)
}

fn is_communication(method: &str) -> bool {
    crate::communication::OWNER_COMMANDS.contains(&method)
        || crate::communication::WORKER_COMMANDS.contains(&method)
}

pub(super) fn agent_actions(method: &str) -> Vec<AgentAction> {
    if method == crate::source_capture::METHOD {
        return vec![crate::source_capture::ACTION];
    }
    if let Some(action) = crate::native_handoff::agent_action(method) {
        return vec![action];
    }
    if method == "message_ack" {
        return checklist_store::communication::pickup_actions("message_ack").into();
    }
    if let Some(&method) = COMPATIBILITY_COMMANDS.iter().find(|&&name| name == method) {
        let roles: &[&str] = match method {
            "policy_acknowledge" => &["worker", "reviewer"],
            "session_update" => &["worker", "reviewer", "orchestrator"],
            _ => &["worker"],
        };
        return roles.iter().map(|role| AgentAction {
            method,
            capability: method,
            role,
            permission: Permission::Write,
        }).collect();
    }
    let alias = match method {
        "group_edit" => Some(("group_edit", &["epic_edit", "triage_edit"][..])),
        "triage_save" => Some(("triage_save", &["triage_create", "triage_edit"][..])),
        "triage_membership" => Some(("triage_membership", &["group_membership"][..])),
        _ => None,
    };
    if let Some((name, capabilities)) = alias {
        return capabilities
            .iter()
            .map(|capability| AgentAction {
                method: name,
                capability,
                role: "worker",
                permission: Permission::Write,
            })
            .collect();
    }
    if let Some(name) = [
        "upload_reserve",
        "upload_commit",
        "attachment_read",
        "attachment_read_release",
    ]
    .into_iter()
    .find(|name| *name == method)
    {
        let scope = match name {
            "upload_reserve" => &["attachment_add", "import_preview"][..],
            "upload_commit" => &["attachment_add", "import_preview"][..],
            _ => std::slice::from_ref(&name),
        };
        return scope
            .iter()
            .map(|capability| AgentAction {
                method: name,
                capability,
                role: "worker",
                permission: if name == "attachment_read" {
                    Permission::Read
                } else {
                    Permission::Write
                },
            })
            .collect();
    }
    if let Some(worker) = crate::authority::agent_action(method, false) {
        return [Some(worker), crate::authority::agent_action(method, true)]
            .into_iter()
            .flatten()
            .collect();
    }
    if let Some(worker) = crate::review::agent_action(method, false) {
        return std::iter::once(worker)
            .chain(
                crate::review::agent_action(method, true)
                    .filter(|reviewer| reviewer.role != worker.role),
            )
            .collect();
    }
    if method == "project_create" {
        return Vec::new();
    }
    if let Some(method) = crate::project_transfer::WORKER_COMMANDS
        .iter()
        .find(|m| m.name() == method)
    {
        return vec![checklist_store::project_transfer::action(*method)];
    }
    let name = PROJECT_COMMANDS
        .iter()
        .chain(crate::triages::COMMANDS)
        .chain(crate::communication::WORKER_COMMANDS)
        .chain(crate::activity::COMMANDS)
        .copied()
        .chain(
            crate::backup_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            crate::retention_records::WORKER_COMMANDS
                .iter()
                .map(|method| method.name()),
        )
        .chain(
            checklist_store::media_authoring::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store::media_intake::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .chain(
            checklist_store::media_decisions::METHODS
                .iter()
                .filter(|m| m.worker())
                .map(|m| m.name()),
        )
        .find(|name| *name == method);
    name.map(|name| AgentAction {
        method: name,
        capability: name,
        role: if name == "triage_orchestrate" {
            "orchestrator"
        } else {
            "worker"
        },
        permission: Permission::Write,
    })
    .into_iter()
    .collect()
}

pub(super) struct Input {
    pub project: Option<String>,
    pub id: String,
    pub args: Value,
    pub communication: Option<Vec<u8>>,
}

impl Input {
    pub(super) fn decode(method: &str, raw: &[u8], headers: &HeaderMap) -> Result<Self, Error> {
        Self::decode_with_id(
            method,
            raw,
            single(headers, "checklist-command-id")?.map(str::parse).transpose()?,
            single(headers, "if-match")?,
        )
    }

    pub(super) fn decode_with_id(
        method: &str,
        raw: &[u8],
        transport_id: Option<CommandId>,
        validator: Option<&str>,
    ) -> Result<Self, Error> {
        let crate::identity::StrictJson(value) =
            serde_json::from_slice(raw).map_err(|_| Error::InvalidInput)?;
        let mut args = match value {
            Value::Object(args) => args,
            _ => return Err(Error::InvalidInput),
        };
        let project = args
            .remove("project_id")
            .map(|id| {
                id.as_str()
                    .filter(|id| identifier_valid(id))
                    .map(str::to_owned)
                    .ok_or(Error::InvalidInput)
            })
            .transpose()?;
        let body_id: Option<CommandId> = args
            .remove("command_id")
            .map(|id| id.as_str().ok_or(Error::InvalidInput)?.parse())
            .transpose()?;
        if body_id.zip(transport_id).is_some_and(|(a, b)| a != b) || args.contains_key("if_match") {
            return Err(Error::InvalidInput);
        }
        if let Some(validator) = validator {
            if !matches!(
                method,
                "task_archive"
                    | "group_membership"
                    | "triage_edit"
                    | "triage_transition"
                    | "triage_orchestrate"
            ) {
                return Err(Error::InvalidInput);
            }
            let revision = validator
                .strip_prefix('"')
                .and_then(|tag| tag.strip_suffix('"'))
                .and_then(|tag| tag.split_once('-'))
                .filter(|(_, digest)| {
                    digest.len() == 64 && digest.bytes().all(|ch| ch.is_ascii_hexdigit())
                })
                .and_then(|(revision, _)| revision.parse::<i64>().ok())
                .filter(|rev| *rev > 0)
                .ok_or(Error::InvalidInput)?;
            if args
                .get("expected_revision")
                .is_some_and(|value| value.as_i64() != Some(revision))
            {
                return Err(Error::InvalidInput);
            }
            args.insert("expected_revision".into(), json!(revision));
            args.insert("if_match".into(), json!(validator));
        }
        let id = transport_id
            .or(body_id)
            .ok_or(Error::AdmissionRequired)?
            .to_string();
        let communication = if is_communication(method) {
            let mut fields: BTreeMap<String, &RawValue> =
                serde_json::from_slice(raw).map_err(|_| Error::InvalidInput)?;
            fields.remove("command_id");
            fields.remove("project_id");
            Some(serde_json::to_vec(&fields).map_err(|_| Error::InvalidInput)?)
        } else {
            None
        };
        Ok(Self {
            project,
            id,
            args: Value::Object(args),
            communication,
        })
    }
}

async fn command(
    State(registry): State<Registry>,
    Path(method): Path<String>,
    request: Request,
) -> Response {
    let (parts, body) = request.into_parts();
    let mut command_id = None;
    let result = async {
        let access = bearer(&parts.headers)?;
        if parts.uri.query().is_some()
            || single(&parts.headers, "content-type")?
                .and_then(|value| value.split(';').next())
                .map(str::trim)
                != Some("application/json")
        {
            return Err(Error::InvalidInput.into());
        }
        let limit = if method == "message_send" {
            512 * 1024
        } else {
            256 * 1024
        };
        let bytes = to_bytes(body, limit)
            .await
            .map_err(|_| ReadError::Rule("PAYLOAD_TOO_LARGE", json!({})))?;
        let input = Input::decode(&method, &bytes, &parts.headers)?;
        command_id = Some(input.id.clone());
        let signature = crate::identity::owner_headers(&parts.headers)?;
        let mutation = Mutation {
            command_id: &input.id,
            admission: single(&parts.headers, "checklist-command-admission")?,
            signature: signature.as_ref(),
        };
        let receipt = registry
            .dispatch_command(access, &method, &input, mutation)
            .await?;
        let raw = if method == "message_send" {
            registry
                .message_wire(access, input.project.as_deref(), &receipt)
                .await?
        } else {
            None
        };
        Ok((receipt, raw))
    }
    .await;
    match (result, command_id) {
        (Ok((receipt, Some(raw))), _) => registry.raw_receipt(&parts.extensions, raw, &receipt.command_id),
        (Ok((receipt, None)), _) => registry.receipt_response(&parts.extensions, receipt, true, None),
        (Err(error), Some(id)) if admission_refusal(&error) => registry.json(
            &parts.extensions, &admission_refusal_wire(&id), StatusCode::CONFLICT,
        ),
        (Err(error), _) => registry.refused_read(&parts.extensions, error),
    }
}
pub(super) fn admission_refusal(error: &ReadError) -> bool {
    matches!(error, ReadError::Auth(AuthError::Store(Error::AdmissionRequired))
        | ReadError::Rule("COMMAND_ADMISSION_REQUIRED", _))
}

pub(super) fn admission_refusal_wire(command_id: &str) -> Value {
    json!({"command_id":command_id,"command_outcome":"unknown",
        "error":{"code":"COMMAND_ADMISSION_REQUIRED","details":{}}})
}

impl Registry {
    pub(super) async fn message_wire(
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
            .await? else {
                return Ok(None);
            };
        let id = serde_json::to_string(&receipt.command_id)
            .map_err(|_| Error::receipt_unavailable(&receipt.command_id, Error::Conflict))?;
        Ok(Some(format!(
            "{{\"command_id\":{id},\"command_outcome\":\"succeeded\",\"data\":{}}}",
            body.get()
        )))
    }

    pub(super) fn dispatch_command<'a>(
        &'a self,
        access: &'a str,
        method: &'a str,
        input: &'a Input,
        mutation: Mutation<'a>,
    ) -> futures_util::future::BoxFuture<'a, Result<Receipt, ReadError>> {
        Box::pin(async move {
            let project = input.project.as_deref();
            let args = &input.args;
            let require_project = || project.ok_or(Error::InvalidInput);
            let identity = &self.0.config.identity;
            if let Some(&method) = COMPATIBILITY_COMMANDS.iter().find(|&&name| name == method) {
                return identity.compatibility_write(
                    access, require_project()?, method, &agent_actions(method), args, mutation,
                ).await;
            }
            if method == crate::source_capture::METHOD {
                let project = require_project()?;
                let registration = match crate::source_capture::Registration::new(
                    identity, &self.0.config.origin, access, project, args, &mutation,
                ).await {
                    Ok(registration) => Some(registration),
                    Err(error) if admission_refusal(&error) => None,
                    Err(error) => return Err(error),
                };
                return Ok(identity.submit_agent_boxed(
                    access,
                    AgentCommand { project, action: crate::source_capture::ACTION, mutation, args },
                    registration,
                    |db, registration| Box::pin(async move {
                        registration.as_ref().ok_or(Error::AdmissionRequired)?.apply(db).await
                    }),
                ).await?);
            }
            if method == crate::native_handoff::PREPARE
                || crate::native_handoff::WORKER_COMMANDS.contains(&method)
            {
                return Ok(crate::native_handoff::submit(
                    identity, access, require_project()?, method, args, mutation,
                )
                .await?);
            }
            if method == checklist_store::agents::t3::METHOD {
                return self.0.t3.start(access, require_project()?, args, mutation).await;
            }
            if method == "backup_attention_dismiss" {
                if project.is_some() {
                    return Err(Error::InvalidInput.into());
                }
                return Ok(self
                    .0
                    .backups
                    .dismiss_attention(access, args, mutation)
                    .await?);
            }
            if let Some(method) = crate::retention_records::command(method, args) {
                return crate::retention_records::submit(
                    &self.0.retention,
                    access,
                    require_project()?,
                    method,
                    args,
                    mutation,
                )
                .await
                .map_err(|error| match error {
                    checklist_store::retention_records::RetentionError::Auth(error) => {
                        ReadError::Auth(error)
                    }
                    checklist_store::retention_records::RetentionError::Store(error) => {
                        ReadError::Rule(error.code(), json!({}))
                    }
                });
            }
            if is_communication(method) {
                let parsed = crate::communication::decode_command_args(
                    method,
                    input.communication.as_deref().ok_or(Error::InvalidInput)?,
                )?;
                if method == "message_ack" && !access.starts_with("owner.access.") {
                    if mutation.signature.is_some() {
                        return Err(Error::InvalidInput.into());
                    }
                    let project = require_project()?;
                    let actions = agent_actions("message_ack");
                    return Ok(match identity.agent_project_action(access, project, &actions).await {
                        Ok(action) => identity.submit_worker_communication(access, AgentCommand {
                            project, action, mutation, args: parsed.normalized(),
                        }, None).await,
                        Err(AuthError::Store(Error::Unauthorized)) => {
                            crate::communication::worker_write_composed(identity, access, project, &parsed, mutation, None)
                                .await
                        }
                        Err(error) => Err(error),
                    }?);
                }
                return Ok(if access.starts_with("owner.access.") {
                    let inspection = if method == "human_request_answer"
                        && mutation.signature.is_some()
                        && matches!(
                            args["response"]
                                .as_str()
                                .or_else(|| args["action"].as_str()),
                            None | Some("answered" | "send")
                        )
                        && let (Some(project), Some(request), Some(revision), Some(objects)) = (
                            project,
                            args["request_id"].as_str(),
                            args["expected_revision"].as_i64(),
                            self.0.config.objects.as_ref(),
                        )
                        && let Some(attachment) = match identity
                            .approval_attachment(access, project, request, revision).await
                        {
                            Err(AuthError::Store(Error::Unauthorized)) => None,
                            result => result?,
                        }
                        && checklist_domain::identity::Digest::from_slice(&attachment.digest)
                            .is_ok_and(|digest| args["target_sha256"] == digest.to_string())
                        && objects.media.verify_approval(&attachment).await
                    {
                        Some(attachment)
                    } else {
                        None
                    };
                    crate::communication::owner_write_composed(
                        identity,
                        access,
                        project,
                        &parsed,
                        mutation,
                        Some(crate::communication::OwnerReview {
                            store: self.0.config.store.clone(),
                            inspection,
                        }),
                    )
                    .await?
                } else {
                    crate::communication::worker_write_composed(
                        identity,
                        access,
                        require_project()?,
                        &parsed,
                        mutation,
                        Some(self.0.config.store.clone()),
                    )
                    .await?
                });
            }
            if let Some(command) = crate::backup_records::OWNER_COMMANDS
                .iter()
                .chain(crate::backup_records::WORKER_COMMANDS)
                .find(|entry| entry.name() == method)
            {
                return Ok(crate::backup_records::submit(
                    &self.0.backups,
                    access,
                    project,
                    *command,
                    args,
                    mutation,
                )
                .await?);
            }
            if let Some(command) = crate::project_transfer::OWNER_COMMANDS
                .iter()
                .find(|entry| entry.name() == method)
            {
                return Ok(crate::project_transfer::submit(
                    &self.0.transfer,
                    access,
                    require_project()?,
                    *command,
                    args,
                    mutation,
                )
                .await?);
            }
            if let Some(command) = checklist_store::media_authoring::METHODS
                .iter()
                .find(|m| !m.read() && m.name() == method)
            {
                return identity
                    .write_media(access, *command, require_project()?, args, mutation)
                    .await
                    .map_err(media_error);
            }
            if let Some(command) = checklist_store::media_intake::METHODS
                .iter()
                .find(|m| m.name() == method && m.name() != "media_intake_get")
            {
                return self
                    .0
                    .intake
                    .write(access, *command, require_project()?, args, mutation)
                    .await
                    .map_err(media_error);
            }
            if let Some(command) = checklist_store::media_decisions::METHODS
                .iter()
                .find(|m| !m.read() && m.name() == method)
            {
                return self
                    .0
                    .decisions
                    .write(access, *command, require_project()?, args, mutation)
                    .await
                    .map_err(media_error);
            }
            if method == "work_health_respond" {
                let task = args["task_id"].as_str().ok_or(Error::InvalidInput)?;
                return Ok(crate::activity::submit_registry_health(
                    identity,
                    access,
                    require_project()?,
                    task,
                    args,
                    mutation,
                )
                .await?);
            }
            if let Some(command) = PROJECT_COMMANDS
                .iter()
                .copied()
                .find(|name| *name == method)
                && command != "group_membership"
            {
                if (command == "project_create") == project.is_some() {
                    return Err(Error::InvalidInput.into());
                }
                return Ok(identity
                    .write_project_resource(access, command, project, args, mutation)
                    .await?);
            }
            if let Some(command) = checklist_store::production::workflow_method(method) {
                if command == "review_evidence_add" {
                    let objects = self.0.config.objects.as_ref().ok_or(Error::Fenced)?;
                    return identity
                        .write_review_report(
                            access,
                            require_project()?,
                            args,
                            mutation,
                            objects.objects.clone(),
                        )
                        .await;
                }
                return identity
                    .write_workflow(access, require_project()?, command, args, mutation)
                    .await;
            }
            Err(Error::NotFound.into())
        })
    }

    pub(super) async fn bound_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project_hint: Option<&str>,
    ) -> Result<(Receipt, Option<String>, Option<&'static str>), AuthError> {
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
            let project = project.ok_or(Error::Unauthorized)?;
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
            result?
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

    pub(super) async fn await_receipt(
        &self,
        access: &str,
        locator: ReceiptLocator,
        project: Option<&str>,
        wait: Option<Duration>,
    ) -> Result<(Receipt, Option<String>, Option<bool>, Option<&'static str>), AuthError> {
        let deadline = tokio::time::Instant::now() + wait.unwrap_or_default();
        loop {
            match self.bound_receipt(access, locator, project).await {
                Ok((receipt, raw, reason)) => {
                    let running = matches!(&receipt.outcome, ReceiptOutcome::Operation(operation)
                        if matches!(operation.state, OperationState::Queued | OperationState::Running));
                    if !running || tokio::time::Instant::now() >= deadline {
                        return Ok((receipt, raw, wait.map(|_| !running), reason));
                    }
                }
                // A wait can overlap the worker's terminal receipt write. Keep
                // observing after a rolled-back lock or serialization conflict.
                Err(AuthError::Store(error))
                    if tokio::time::Instant::now() < deadline
                        && matches!(error.sqlstate(), Some("55P03" | "40001" | "40P01")) => {}
                Err(error) => return Err(error),
            }
            tokio::time::sleep_until(
                deadline.min(tokio::time::Instant::now() + Duration::from_millis(250)),
            )
            .await;
        }
    }

    pub(super) fn receipt_response(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
    ) -> Response {
        self.receipt_with_wait(ext, receipt, admitted, waited, None)
    }

    fn receipt_with_wait(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
        waiting_reason: Option<&str>,
    ) -> Response {
        let (status, value) = wire_receipt(receipt, admitted, waited, waiting_reason);
        if is_bulk_receipt(&value) {
            let id = value["command_id"].as_str().expect("wire receipt command ID").to_owned();
            return self.raw_receipt(ext, bulk_wire(value, super::BOUNDED_RAW_BYTES), &id);
        }
        let mut response = (self.0.respond)(ext, &value);
        if !response.status().is_success() {
            return super::receipt_unavailable_response(
                value["command_id"].as_str().expect("wire receipt command ID"),
            );
        }
        *response.status_mut() = status;
        super::no_store(&mut response);
        if status == StatusCode::ACCEPTED
            && response.status() == status
            && let Some(id) = value["operation_id"].as_str()
            && let Ok(location) = HeaderValue::from_str(&format!("/v1/operations/{id}"))
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
        response
    }

    fn raw_receipt(&self, ext: &Extensions, raw: String, id: &str) -> Response {
        let response = self.raw(ext, raw);
        if response.status().is_success() {
            response
        } else {
            super::receipt_unavailable_response(id)
        }
    }
}

pub(super) fn is_bulk_receipt(value: &Value) -> bool {
    matches!(value["data"]["kind"].as_str(), Some("task_bulk_edit" | "task_bulk_undo"))
}

pub(super) fn bulk_wire(mut value: Value, budget: usize) -> String {
    let encoded = value.to_string();
    if encoded.len() <= budget {
        return encoded;
    }
    drop(encoded);
    // Undo reads the original journal payload. A wire response over the
    // transport budget still carries each applied row and its exact revision.
    if let Some(rows) = value["data"]["rows"].as_array_mut() {
        for row in rows.iter_mut().filter_map(Value::as_object_mut) {
            for field in ["before", "after", "before_triages", "after_triages", "progress"] {
                row.remove(field);
            }
        }
    }
    value.to_string()
}

pub(super) fn media_error(error: checklist_store::media_authoring::Fault) -> ReadError {
    match error {
        checklist_store::media_authoring::Fault::Auth(error) => ReadError::Auth(error),
        checklist_store::media_authoring::Fault::Rule(code, details) => {
            ReadError::Rule(code, details)
        }
    }
}

pub(super) fn wire_receipt(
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
        Terminal::Success(ReceiptBody::Payload(_)) => (
            StatusCode::SERVICE_UNAVAILABLE,
            unavailable_receipt(id),
        ),
    }
}

async fn command_status(
    State(registry): State<Registry>,
    Path(id): Path<String>,
    Query(scope): Query<ReceiptScope>,
    request: Request,
) -> Response {
    let parsed = id.parse().map(ReceiptLocator::Command);
    observe(registry, request, parsed, scope.project_id, None).await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ReceiptScope {
    project_id: Option<String>,
}

async fn operation(
    State(registry): State<Registry>,
    Path(id): Path<uuid::Uuid>,
    Query(scope): Query<ReceiptScope>,
    request: Request,
) -> Response {
    observe(
        registry,
        request,
        Ok(ReceiptLocator::Operation(id)),
        scope.project_id,
        None,
    )
    .await
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Wait {
    project_id: Option<String>,
    #[serde(default = "default_wait")]
    wait_seconds: f64,
}

fn default_wait() -> f64 {
    45.0
}

pub(super) fn wait_duration(seconds: f64) -> Result<Duration, Error> {
    if !seconds.is_finite() || seconds < 0.0 {
        return Err(Error::InvalidInput);
    }
    Ok(Duration::from_secs_f64(seconds.min(default_wait())))
}

async fn operation_wait(
    State(registry): State<Registry>,
    Path(id): Path<uuid::Uuid>,
    Query(input): Query<Wait>,
    request: Request,
) -> Response {
    let duration = match wait_duration(input.wait_seconds) {
        Ok(duration) => duration,
        Err(error) => return registry.reject(request.extensions(), error.into()),
    };
    observe(
        registry,
        request,
        Ok(ReceiptLocator::Operation(id)),
        input.project_id,
        Some(duration),
    )
    .await
}

async fn observe(
    registry: Registry,
    request: Request,
    locator: Result<ReceiptLocator, Error>,
    project: Option<String>,
    wait: Option<Duration>,
) -> Response {
    let (parts, _) = request.into_parts();
    let _permit = if wait.is_some() {
        match registry.0.wait_slots.try_acquire() {
            Ok(permit) => Some(permit),
            Err(_) => {
                return registry.fail(
                    &parts.extensions,
                    StatusCode::TOO_MANY_REQUESTS,
                    "OPERATION_WAIT_BUSY",
                    json!({}),
                );
            }
        }
    } else {
        None
    };
    let result = async {
        let access = bearer(&parts.headers)?;
        registry
            .await_receipt(access, locator?, project.as_deref(), wait)
            .await
    }
    .await;
    match result {
        Ok((receipt, Some(raw), _, _)) => registry.raw_receipt(&parts.extensions, raw, &receipt.command_id),
        Ok((receipt, None, finished, waiting_reason)) => {
            registry.receipt_with_wait(&parts.extensions, receipt, false, finished, waiting_reason)
        }
        Err(error) => registry.reject(&parts.extensions, error),
    }
}
