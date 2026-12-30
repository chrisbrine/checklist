//! Command dispatch for `external_item_link` and `external_item_unlink` (`CL-755`, §7.2–§7.3).
//!
//! Enforces raw-credential scanning and off-transaction edge preparation BEFORE entering
//! command admission, then runs SQL writes and history events atomically inside the
//! admission transaction's `&mut PgConnection` (`f-tx-atomicity`, `f-task-key-resolution`).

use std::sync::{Arc, Once};

use super::Command;
use checklist_api_integrations::registry::{edge_client_for_store, shared_provider_registry};
use checklist_api_registry_core::RegistryCore;
use checklist_domain::identity::{Audience, Permission};
use checklist_integration_intake::external_items::{
    PreparedExternalItemLink, reject_raw_credentials_in_json, sync_provider_meta_registry,
};
use checklist_integration_intake::{
    EdgeClientFetcher, ExternalItemLinkRequest, ExternalItemUnlinkRequest, IntakeError,
    IntegrationIntakeService, MemoryAttachmentStager,
};
use checklist_store_admission::{
    CommandOutcome, Receipt, ReceiptBody, RemovalScope, Terminal, TransactionWork,
};
use checklist_store_core::{AuthError, Error};
use checklist_store_integrations::IntegrationStoreError;
use checklist_store_projects::ReadError;
use checklist_store_runtime::events::EventDraft;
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
    reject_raw_credentials_in_json(&command.input.args).map_err(map_intake_read_error)?;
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

#[derive(Clone)]
enum PreparedPayload {
    Link(Box<(PreparedExternalItemLink, ExternalItemLinkRequest)>),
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
    static SYNC: Once = Once::new();
    let registry = shared_provider_registry();
    SYNC.call_once(|| sync_provider_meta_registry(&registry));
    IntegrationIntakeService::new(
        core.config().store.primary(),
        registry,
        Arc::new(EdgeClientFetcher::new(edge_client_for_store(
            &core.config().store,
        ))),
        Arc::new(MemoryAttachmentStager::new()),
    )
}

async fn prepare_outside_tx(
    intake: &IntegrationIntakeService,
    payload: ExternalPayload,
    actor: &str,
) -> Result<PreparedPayload, ReadError> {
    match payload {
        ExternalPayload::Link(mut req) => {
            req.actor = actor.to_owned();
            let prepared = intake
                .prepare_external_item_link(&req)
                .await
                .map_err(map_intake_read_error)?;
            Ok(PreparedPayload::Link(Box::new((prepared, *req))))
        }
        ExternalPayload::Unlink(mut req) => {
            req.actor = actor.to_owned();
            Ok(PreparedPayload::Unlink(req))
        }
    }
}

macro_rules! run_prepared_in_tx {
    ($db:expr, $intake:expr, $prepared:expr) => {{
        let outcome = match $prepared {
            PreparedPayload::Link(boxed) => {
                let (p, req) = boxed.as_ref();
                $intake
                    .external_item_link_in_tx($db, p, req)
                    .await
                    .and_then(|(res, ev)| encode_json_result(serde_json::to_value(res), ev))
            }
            PreparedPayload::Unlink(req) => $intake
                .external_item_unlink_in_tx($db, req)
                .await
                .and_then(|(res, ev)| encode_json_result(serde_json::to_value(res), ev)),
        };
        Ok(finish_external_work(outcome))
    }};
}

fn encode_json_result(
    encoded: Result<Value, serde_json::Error>,
    events: Vec<EventDraft>,
) -> Result<(Value, Vec<EventDraft>), IntakeError> {
    encoded
        .map(|val| (val, events))
        .map_err(|err| IntakeError::invalid(err.to_string()))
}

async fn submit_external(
    core: &RegistryCore,
    command: Command<'_>,
    method: &'static str,
    project: &str,
    intake: IntegrationIntakeService,
    payload: ExternalPayload,
) -> Result<Receipt, ReadError> {
    if checklist_store_core::is_owner_token(command.access) {
        return submit_owner_external(core, command, method, project, intake, payload).await;
    }
    if !command.access.starts_with("agent.access.") {
        return Err(AuthError::Unauthenticated.into());
    }
    let identity = &core.config().identity;
    let mutation = command.mutation();
    let (tx, subject) = identity
        .scoped_snapshot(command.access, Audience::Agent)
        .await?;
    tx.commit().await.map_err(Error::from)?;
    let actor = subject.principal().to_owned();
    let prepared = prepare_outside_tx(&intake, payload, &actor).await?;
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
            (intake, prepared),
            |db, (intake, prepared)| {
                let (intake, prepared) = (intake.clone(), prepared.clone());
                Box::pin(async move { run_prepared_in_tx!(db, &intake, &prepared) })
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
    let identity = &core.config().identity;
    let (tx, subject) = identity
        .scoped_snapshot(command.access, Audience::Owner)
        .await?;
    tx.commit().await.map_err(Error::from)?;
    let actor = subject.principal().to_owned();
    let prepared = prepare_outside_tx(&intake, payload, &actor).await?;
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
    let prepared = Arc::new(prepared);
    Ok(identity
        .submit_owner_with_work_fence(command.access, cmd, true, move |db, _| {
            let (intake, prepared) = (Arc::clone(&intake), Arc::clone(&prepared));
            Box::pin(async move { run_prepared_in_tx!(db, &intake, prepared.as_ref()) })
        })
        .await?)
}

fn finish_external_work(
    outcome: Result<(Value, Vec<EventDraft>), IntakeError>,
) -> TransactionWork<CommandOutcome> {
    match outcome {
        Ok((data, events)) => {
            let mut work = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
                ReceiptBody::Inline(data),
            )));
            work.events = events;
            work
        }
        Err(err) => {
            let (code, details) = intake_failure_code(err);
            TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
                code: code.to_owned(),
                body: Some(ReceiptBody::Inline(details)),
            }))
        }
    }
}

fn map_intake_read_error(err: IntakeError) -> ReadError {
    if let Some(code) = err.refusal_code() {
        return ReadError::Rule(code.as_str(), json!({ "detail": err.to_string() }));
    }
    match err {
        IntakeError::Store(IntegrationStoreError::NotFound) => Error::NotFound.into(),
        IntakeError::Store(IntegrationStoreError::Store(e)) | IntakeError::Database(e) => e.into(),
        other => {
            let (code, details) = intake_failure_code(other);
            ReadError::Rule(code, details)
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
