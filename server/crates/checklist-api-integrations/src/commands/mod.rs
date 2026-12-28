//! Shared command dispatch and admission helpers (§7.2–§7.3).

pub(crate) mod checks;
pub(crate) mod connect;
pub(crate) mod connection_admin;
pub(crate) mod connection_edit;
pub(crate) mod edge_validate;
pub(crate) mod helpers;
pub(crate) mod link_create;
pub(crate) mod link_manage;

pub use checklist_store_integrations::CheckRunScopeKind;
pub use checks::{CheckStartOutcome, check_start_wire_json, start_check_with_observer};
pub use edge_validate::EphemeralWebhookSecret;
pub(crate) use helpers::{
    connection_event_reply, create_connection_with_id, mk_event, validate_scope_and_cap,
    work_from_result,
};

use std::future::Future;
use std::pin::Pin;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use axum::http::StatusCode;
use checklist_domain::identity::{Audience as A, Permission};
use checklist_store_admission::{
    Command, CommandDigest, CommandOutcome, Receipt, RemovalScope, Scope, TransactionWork,
};
use checklist_store_core::Error as StoreError;
use checklist_store_runtime::identity::{AgentCommand, Mutation, OwnerCommand};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{
    OrchestratorCommandPolicy, authenticate_caller, parse_client_audience,
    require_integration_setup_authority, worker_action,
};
use crate::error::{ApiError, ApiRes, bad};
use crate::sanitize::reject_raw_credentials_in_json;

pub const INTEGRATION_COMMAND_NAMES: &[&str] = &[
    "integration_connect",
    "integration_connection_edit",
    "integration_disconnect",
    "integration_link_create",
    "integration_link_edit",
    "integration_link_remove",
    "integration_links_resume",
    "integration_settings_save",
    "integration_check_start",
    "integration_writeback_done",
];

pub struct CommandInput<'a> {
    pub access: &'a str,
    pub method: &'a str,
    pub project_id: Option<&'a str>,
    pub args: &'a Value,
    pub mutation: Mutation<'a>,
}

pub(crate) type TxFuture<'db> =
    Pin<Box<dyn Future<Output = Result<TransactionWork<CommandOutcome>, StoreError>> + Send + 'db>>;
pub(crate) type EventFut<'db> = Pin<
    Box<dyn Future<Output = ApiRes<(Value, Vec<checklist_store_events::EventDraft>)>> + Send + 'db>,
>;

pub async fn dispatch_command(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    Ok(dispatch_command_with_ephemeral(svc, input).await?.0)
}

pub async fn dispatch_command_with_ephemeral(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<(Receipt, Option<EphemeralWebhookSecret>)> {
    reject_raw_credentials_in_json(input.args)?;
    match input.method {
        "integration_link_create" => link_create::integration_link_create(svc, input).await,
        "integration_link_edit" => link_manage::integration_link_edit(svc, input).await,
        _ => Ok((dispatch_standard_command(svc, input).await?, None)),
    }
}

async fn dispatch_standard_command(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    match input.method {
        "integration_connect" => connect::integration_connect(svc, input).await,
        "integration_connection_edit" => {
            connection_edit::integration_connection_edit(svc, input).await
        }
        "integration_disconnect" => connection_admin::integration_disconnect(svc, input).await,
        "integration_settings_save" => {
            connection_admin::integration_settings_save(svc, input).await
        }
        "integration_link_remove" | "integration_writeback_done" => {
            link_manage::apply_link_command(svc, input).await
        }
        "integration_links_resume" => link_manage::integration_links_resume(svc, input).await,
        "integration_check_start" => checks::integration_check_start(svc, input).await,
        _ => Err(ApiError::not_found("command")),
    }
}

pub fn attach_ephemeral_webhook(
    wire: &mut Value,
    status: StatusCode,
    secret: Option<EphemeralWebhookSecret>,
) {
    if status == StatusCode::OK
        && let Some(sec) = secret
        && let Some(data) = wire.get_mut("data").and_then(Value::as_object_mut)
    {
        data.insert("webhook_secret".into(), json!(sec.expose_secret()));
        data.insert("webhook_path".into(), json!(sec.webhook_path()));
    }
}

pub(crate) async fn submit_ephemeral_event<F>(
    svc: &Svc,
    input: CommandInput<'_>,
    method: &'static str,
    pid: Option<&str>,
    ephemeral: Option<EphemeralWebhookSecret>,
    apply: F,
) -> ApiRes<(Receipt, Option<EphemeralWebhookSecret>)>
where
    F: for<'db> Fn(&'db mut PgConnection, String, Option<Uuid>, Arc<AtomicBool>) -> EventFut<'db>
        + Send
        + Sync
        + 'static,
{
    let applied = Arc::new(AtomicBool::new(false));
    let flag = Arc::clone(&applied);
    let receipt = submit_event(svc, input, method, pid, move |db, a, p| {
        apply(db, a, p, Arc::clone(&flag))
    })
    .await?;
    Ok((
        receipt,
        applied
            .load(Ordering::SeqCst)
            .then_some(ephemeral)
            .flatten(),
    ))
}

pub(crate) async fn submit_event<F>(
    svc: &Svc,
    input: CommandInput<'_>,
    method: &'static str,
    pid: Option<&str>,
    apply: F,
) -> ApiRes<Receipt>
where
    F: for<'db> Fn(&'db mut PgConnection, String, Option<Uuid>) -> EventFut<'db>
        + Send
        + Sync
        + 'static,
{
    submit_command(svc, input, method, pid, move |db, actor, proof| {
        let fut = apply(db, actor, proof);
        Box::pin(async move { Ok(work_from_result(fut.await)) })
    })
    .await
}

pub(crate) fn submit_command<'a, F>(
    svc: &'a Svc,
    input: CommandInput<'a>,
    method: &'static str,
    project_id: Option<&'a str>,
    apply: F,
) -> Pin<Box<dyn Future<Output = ApiRes<Receipt>> + Send + 'a>>
where
    F: for<'db> Fn(&'db mut PgConnection, String, Option<Uuid>) -> TxFuture<'db>
        + Send
        + Sync
        + 'static,
{
    Box::pin(run_scoped(svc, input, method, project_id, apply))
}

async fn run_scoped<F>(
    svc: &Svc,
    input: CommandInput<'_>,
    method: &'static str,
    project_id: Option<&str>,
    apply: F,
) -> ApiRes<Receipt>
where
    F: for<'db> Fn(&'db mut PgConnection, String, Option<Uuid>) -> TxFuture<'db>
        + Send
        + Sync
        + 'static,
{
    if project_id.is_none() && input.project_id.is_some() {
        return Err(bad(
            "project_id",
            "installation-wide commands forbid project_id",
        ));
    }
    match (parse_client_audience(input.access)?, project_id) {
        (A::Owner, proj) => {
            let cb = Arc::new(apply);
            let cmd = build_owner_command(method, proj, &input);
            svc.identity
                .submit_owner_with_work_fence(input.access, cmd, false, move |db, o| {
                    cb(db, o.principal().to_owned(), Some(o.proof_id()))
                })
                .await
                .map_err(ApiError::from)
        }
        (A::Agent, None) => submit_orchestrator(svc, input, method, apply).await,
        (A::Agent, Some(project)) => {
            let p = authenticate_caller(&svc.identity, input.access)
                .await?
                .subject
                .principal()
                .to_owned();
            let cmd = AgentCommand {
                project,
                action: worker_action(method, Permission::Write),
                mutation: input.mutation,
                args: input.args,
            };
            svc.identity
                .submit_agent_boxed(input.access, cmd, (p, apply), |db, (pr, cb)| {
                    cb(db, pr.clone(), None)
                })
                .await
                .map_err(ApiError::from)
        }
        (A::Machine | A::Browser, _) => Err(ApiError::browser_forbidden()),
    }
}

fn build_owner_command<'a>(
    method: &'static str,
    project: Option<&'a str>,
    input: &CommandInput<'a>,
) -> OwnerCommand<'a> {
    let removal_scope = if project.is_some() {
        RemovalScope::Project
    } else {
        RemovalScope::Store
    };
    OwnerCommand {
        method,
        project,
        command_id: input.mutation.command_id,
        admission: input.mutation.admission,
        signature: input.mutation.signature,
        args: input.args,
        legacy_digest: None,
        removal_scope,
        removes_content: false,
    }
}

async fn submit_orchestrator<F>(
    svc: &Svc,
    input: CommandInput<'_>,
    method: &'static str,
    apply: F,
) -> ApiRes<Receipt>
where
    F: for<'db> Fn(&'db mut PgConnection, String, Option<Uuid>) -> TxFuture<'db>
        + Send
        + Sync
        + 'static,
{
    if input.mutation.signature.is_some() {
        return Err(ApiError::forbidden("agents cannot sign owner"));
    }
    let caller = require_integration_setup_authority(&svc.identity, input.access, &[method])
        .await?
        .caller;
    let digest = CommandDigest::from_normalized(method, None, input.args)?;
    let policy = OrchestratorCommandPolicy {
        identity: svc.identity.clone(),
        access: input.access.to_owned(),
        method,
    };
    let principal = caller.subject.principal().to_owned();
    let stored = Command {
        caller: caller.subject.caller(),
        scope: Scope::Installation,
        method,
        wire_id: input.mutation.command_id,
        proof: input.mutation.admission,
        digest,
        legacy_digest: None,
        removal_scope: RemovalScope::Store,
        removes_content: false,
    };
    svc.store
        .submit(&stored, &policy, async move |db| {
            apply(db, principal.clone(), None).await
        })
        .await
        .map_err(ApiError::from)
}
