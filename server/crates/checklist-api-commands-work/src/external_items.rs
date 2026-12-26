//! Command dispatch for `external_item_link` and `external_item_unlink` (`CL-755`, §7.2–§7.3).

use std::sync::Arc;

use crate::Command;
use checklist_api_catalog::{edge_client_from_env, shared_provider_registry};
use checklist_api_registry_core::RegistryCore;
use checklist_domain::identity::{Audience, Permission};
use checklist_integration_intake::{
    EdgeClientFetcher, ExternalItemLinkRequest, ExternalItemUnlinkRequest, IntakeError,
    IntegrationIntakeService, MemoryAttachmentStager,
};
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::Error;
use checklist_store_integrations::IntegrationStoreError;
use checklist_store_projects::ReadError;
use checklist_store_runtime::identity::{AgentAction, AgentCommand, OwnerCommand};
use serde_json::{Value, json};

pub(crate) async fn dispatch(
    core: &RegistryCore,
    command: Command<'_>,
) -> Result<Option<Receipt>, ReadError> {
    if !matches!(
        command.method,
        "external_item_link" | "external_item_unlink"
    ) {
        return Ok(None);
    }
    let project = command
        .input
        .project
        .as_deref()
        .ok_or(Error::InvalidInput)?;
    if command.access.starts_with("browser.") {
        return Err(Error::Unauthorized.into());
    }
    let method: &'static str = if command.method == "external_item_link" {
        "external_item_link"
    } else {
        "external_item_unlink"
    };
    let parsed = parse_external_payload(method, project, &command.input.args)?;
    let intake = build_intake(core);
    let receipt = submit_external(core, command, method, project, intake, parsed).await?;
    Ok(Some(receipt))
}

#[derive(Clone)]
enum ExternalPayload {
    Link(Box<ExternalItemLinkRequest>),
    Unlink(ExternalItemUnlinkRequest),
}

fn parse_external_payload(
    method: &str,
    project_id: &str,
    args: &Value,
) -> Result<ExternalPayload, ReadError> {
    let mut obj = args.as_object().cloned().ok_or(Error::InvalidInput)?;
    if obj.contains_key("actor") {
        return Err(ReadError::Rule(
            "INVALID_INPUT",
            json!({ "field": "actor", "expected": "derived from authenticated caller" }),
        ));
    }
    obj.insert("project_id".into(), json!(project_id));
    obj.insert("actor".into(), json!("pending"));
    let val = Value::Object(obj);
    if method == "external_item_link" {
        let req: ExternalItemLinkRequest =
            serde_json::from_value(val).map_err(|_| Error::InvalidInput)?;
        Ok(ExternalPayload::Link(Box::new(req)))
    } else {
        let req: ExternalItemUnlinkRequest =
            serde_json::from_value(val).map_err(|_| Error::InvalidInput)?;
        Ok(ExternalPayload::Unlink(req))
    }
}

fn build_intake(core: &RegistryCore) -> IntegrationIntakeService {
    IntegrationIntakeService::new(
        core.config().store.primary(),
        shared_provider_registry(),
        Arc::new(EdgeClientFetcher::new(edge_client_from_env())),
        Arc::new(MemoryAttachmentStager::new()),
    )
}

async fn submit_external(
    core: &RegistryCore,
    command: Command<'_>,
    method: &'static str,
    project: &str,
    intake: IntegrationIntakeService,
    payload: ExternalPayload,
) -> Result<Receipt, ReadError> {
    if command.access.starts_with("owner.access.") {
        return submit_owner_external(core, command, method, project, intake, payload).await;
    }
    if !command.access.starts_with("agent.access.") {
        return Err(checklist_store_core::AuthError::Unauthenticated.into());
    }
    let identity = &core.config().identity;
    let mutation = command.mutation();
    let (tx, subject) = identity
        .scoped_snapshot(command.access, Audience::Agent)
        .await?;
    tx.commit().await.map_err(Error::from)?;
    let actor = subject.principal().to_owned();
    let cmd = AgentCommand {
        project,
        action: AgentAction {
            method,
            capability: method,
            role: "worker",
            permission: Permission::Write,
        },
        mutation,
        args: &command.input.args,
    };
    Ok(identity
        .submit_agent_boxed(
            command.access,
            cmd,
            (intake, payload, actor),
            |_, (intake, payload, actor)| {
                let (intake, payload, actor) = (intake.clone(), payload.clone(), actor.clone());
                Box::pin(async move { Ok(execute_external(&intake, &payload, actor).await) })
            },
        )
        .await?)
}

async fn submit_owner_external(
    core: &RegistryCore,
    command: Command<'_>,
    method: &'static str,
    project: &str,
    intake: IntegrationIntakeService,
    payload: ExternalPayload,
) -> Result<Receipt, ReadError> {
    let mutation = command.mutation();
    let cmd = OwnerCommand {
        method,
        project: Some(project),
        command_id: mutation.command_id,
        admission: mutation.admission,
        signature: mutation.signature,
        args: &command.input.args,
        legacy_digest: None,
        removal_scope: RemovalScope::Project,
        removes_content: false,
    };
    let intake = Arc::new(intake);
    let payload = Arc::new(payload);
    Ok(core
        .config()
        .identity
        .submit_owner_with_work_fence(command.access, cmd, false, move |_, owner| {
            let (intake, payload) = (Arc::clone(&intake), Arc::clone(&payload));
            let actor = owner.principal().to_owned();
            Box::pin(async move { Ok(execute_external(&intake, &payload, actor).await) })
        })
        .await?)
}

async fn execute_external(
    intake: &IntegrationIntakeService,
    payload: &ExternalPayload,
    actor: String,
) -> TransactionWork<CommandOutcome> {
    let outcome = match payload {
        ExternalPayload::Link(req) => {
            let mut req = (**req).clone();
            req.actor = actor;
            intake.external_item_link(&req).await.and_then(|res| {
                serde_json::to_value(res).map_err(|e| IntakeError::invalid(e.to_string()))
            })
        }
        ExternalPayload::Unlink(req) => {
            let mut req = req.clone();
            req.actor = actor;
            intake.external_item_unlink(&req).await.and_then(|res| {
                serde_json::to_value(res).map_err(|e| IntakeError::invalid(e.to_string()))
            })
        }
    };
    match outcome {
        Ok(data) => TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
            ReceiptBody::Inline(data),
        ))),
        Err(err) => {
            let (code, details) = intake_failure_code(err);
            TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
                code: code.to_owned(),
                body: Some(ReceiptBody::Inline(details)),
            }))
        }
    }
}

fn intake_failure_code(err: IntakeError) -> (&'static str, Value) {
    if let Some(code) = err.refusal_code() {
        return (code.as_str(), json!({ "detail": err.to_string() }));
    }
    match err {
        IntakeError::InvalidInput(msg)
        | IntakeError::Store(IntegrationStoreError::InvalidInput(msg)) => {
            ("INVALID_INPUT", json!({ "detail": msg }))
        }
        IntakeError::Store(IntegrationStoreError::NotFound) => ("NOT_FOUND", json!({})),
        IntakeError::Store(IntegrationStoreError::RevisionConflict { current_revision }) => (
            "REVISION_CONFLICT",
            json!({ "current_revision": current_revision }),
        ),
        IntakeError::Edge {
            reason_code,
            message,
            ..
        } => (
            "INTEGRATION_PROVIDER_UNAVAILABLE",
            match reason_code {
                Some(r) => json!({ "detail": message, "reason_code": r.as_str() }),
                None => json!({ "detail": message }),
            },
        ),
        other => ("CONFLICT", json!({ "detail": other.to_string() })),
    }
}
