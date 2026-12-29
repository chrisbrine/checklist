//! Shared event constructors, input validators, write-back config checks, and setup command policy.
use std::sync::Arc;

use checklist_domain::identity::{Audience as A, Permission, identifier_valid};
use checklist_integration_core::{
    IntegrationProviderManifest as Manifest, IntegrationRefusalCode as R,
};
use checklist_integration_writeback::config::bool_option_allowed;
use checklist_store_admission::{
    Access, AddressLocator, Authorize, Caller, CommandDigest, CommandId, CommandOutcome,
    ReceiptBody, Scope, Terminal, TransactionWork, find_command_address,
};
use checklist_store_core::Error as StoreError;
use checklist_store_events::EventDraft;
use checklist_store_integrations::ConnectionRecord;
pub(crate) use checklist_store_integrations::connections::create_connection_with_id;
use checklist_store_routing::designation;
use checklist_store_runtime::identity::{IdentityService, Subject};
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{agent_rule_allowed_projects, parse_client_audience};
use crate::commands::CommandInput;
use crate::error::{ApiError, ApiRes, bad};
use crate::types::connection_json;
pub(crate) enum HandleCommandPrecheck {
    Proceed,
    SkipHandleAndSubmit,
}
pub(crate) async fn precheck_handle_command(
    svc: &Svc,
    input: &CommandInput<'_>,
    method: &'static str,
    principal: &str,
) -> ApiRes<HandleCommandPrecheck> {
    if input.project_id.is_some() {
        return Err(bad(
            "project_id",
            "installation-wide commands forbid project_id",
        ));
    }
    let aud = parse_client_audience(input.access)?;
    if matches!(aud, A::Machine | A::Browser) {
        return Err(ApiError::browser_forbidden());
    }
    if aud == A::Agent && input.mutation.signature.is_some() {
        return Err(ApiError::forbidden("agents cannot sign owner"));
    }
    CommandDigest::from_normalized(method, None, input.args)?;
    let unsigned = aud == A::Owner && input.mutation.signature.is_none();
    precheck_command_replay(svc, input, principal, unsigned).await
}
async fn precheck_command_replay(
    svc: &Svc,
    input: &CommandInput<'_>,
    principal: &str,
    unsigned: bool,
) -> ApiRes<HandleCommandPrecheck> {
    let cmd_id: CommandId = input.mutation.command_id.parse().map_err(ApiError::from)?;
    let mut c = svc
        .store
        .integrations()
        .pool()
        .acquire()
        .await
        .map_err(StoreError::from)?;
    match find_command_address(&mut c, principal, AddressLocator::Command(cmd_id)).await {
        Ok(_) => Ok(HandleCommandPrecheck::SkipHandleAndSubmit),
        Err(StoreError::NotFound) if input.mutation.admission.is_none() || unsigned => {
            Ok(HandleCommandPrecheck::SkipHandleAndSubmit)
        }
        Err(StoreError::NotFound) => Ok(HandleCommandPrecheck::Proceed),
        Err(err) => Err(ApiError::from(err)),
    }
}
pub(crate) fn mk_event(
    (project_id, entity_id): (Option<&str>, Option<&str>),
    (actor, owner_proof_id): (&str, Option<Uuid>),
    kind: &str,
    entity_revision: Option<i64>,
    payload: Value,
) -> EventDraft {
    EventDraft {
        id: Uuid::new_v4(),
        project_id: project_id.map(str::to_owned),
        entity_id: entity_id.map(str::to_owned),
        actor: actor.to_owned(),
        kind: kind.to_owned(),
        entity_kind: Some("integration".into()),
        entity_revision,
        visibility: if project_id.is_some() {
            "project"
        } else {
            "owner"
        }
        .into(),
        visibility_key: None,
        owner_proof_id,
        payload,
    }
}
pub(crate) fn connection_event_reply(
    conn: ConnectionRecord,
    kind: &str,
    actor: &str,
    proof: Option<Uuid>,
) -> (Value, Vec<EventDraft>) {
    let p = json!({ "connection_id": conn.id, "provider_id": conn.provider_id, "state": conn.state, "revision": conn.revision });
    let ev = mk_event(
        (None, Some(&conn.id)),
        (actor, proof),
        kind,
        Some(conn.revision),
        p,
    );
    (
        json!({ "connection": connection_json(conn, true, 0) }),
        vec![ev],
    )
}
pub(crate) fn validate_scope_and_cap(conn_id: &str, scope: &str, cap: i32) -> Result<(), ApiError> {
    if !identifier_valid(conn_id) {
        return Err(bad("connection_id", "invalid connection_id"));
    }
    let s = scope.trim();
    if s.is_empty() || s.len() > 512 {
        return Err(bad("external_scope", "1..=512 bytes"));
    }
    (1..=100)
        .contains(&cap)
        .then_some(())
        .ok_or_else(|| bad("per_run_cap", "1..=100"))
}
pub(crate) fn work_from_result(
    res: Result<(Value, Vec<EventDraft>), ApiError>,
) -> TransactionWork<CommandOutcome> {
    match res {
        Ok((data, events)) => {
            let mut w = TransactionWork::new(CommandOutcome::Complete(Terminal::Success(
                ReceiptBody::Inline(data),
            )));
            w.events = events;
            w
        }
        Err(err) => TransactionWork::new(CommandOutcome::Complete(Terminal::Failure {
            code: err.code,
            body: Some(ReceiptBody::Inline(err.details)),
        })),
    }
}
pub(crate) fn validate_write_back_config(m: &Manifest, cfg: &Value) -> Result<(), ApiError> {
    let obj = cfg
        .as_object()
        .ok_or_else(|| bad("write_back_config", "must be object"))?;
    for (k, v) in obj {
        validate_wb_entry(m, k, v)?;
    }
    Ok(())
}
fn validate_wb_entry(m: &Manifest, k: &str, v: &Value) -> Result<(), ApiError> {
    if let Some(ok) = bool_option_allowed(m.capabilities, k) {
        let on = v
            .as_bool()
            .ok_or_else(|| bad("write_back_config", format!("{k} must be bool")))?;
        if on && !ok {
            let d = json!({ "option": k });
            return Err(ApiError::refusal(
                R::IntegrationActionUnsupported,
                format!("unsupported '{k}'"),
                d,
            ));
        }
        return Ok(());
    }
    if k == "comment_style" {
        let ok = v
            .as_str()
            .is_some_and(|s| matches!(s, "agent_note_or_fixed" | "fixed_only"));
        return ok
            .then_some(())
            .ok_or_else(|| bad("write_back_config.comment_style", "invalid"));
    }
    if k == "resolve_preference" {
        return check_resolve_pref(m, v);
    }
    Err(bad("write_back_config", format!("unknown option '{k}'")))
}
fn check_resolve_pref(m: &Manifest, v: &Value) -> Result<(), ApiError> {
    let p = v
        .as_str()
        .ok_or_else(|| bad("write_back_config.resolve_preference", "must be str"))?;
    let ok = match p {
        "in_commit" => m.capabilities.resolve_in_commit,
        "in_next_release" => m.capabilities.resolve_in_next_release,
        "plain" => m.capabilities.resolve,
        _ => return Err(bad("write_back_config.resolve_preference", "invalid")),
    };
    ok.then_some(()).ok_or_else(|| {
        let d = json!({ "option": "resolve_preference", "value": p });
        ApiError::refusal(
            R::IntegrationActionUnsupported,
            "unsupported resolve_preference",
            d,
        )
    })
}
pub struct OrchestratorCommandPolicy {
    pub identity: Arc<IdentityService>,
    pub access: String,
    pub method: &'static str,
}
impl Authorize for OrchestratorCommandPolicy {
    async fn authorize(
        &self,
        db: &mut PgConnection,
        caller: Caller<'_>,
        scope: Scope<'_>,
        access: Access<'_>,
    ) -> Result<(), StoreError> {
        let Caller::Issuer {
            id,
            principal,
            generation,
            authority_epoch,
            ..
        } = caller
        else {
            return Err(StoreError::Unauthorized);
        };
        if scope != Scope::Installation {
            return Err(StoreError::Unauthorized);
        }
        let s = self
            .identity
            .check_access(db, &self.access, A::Agent, authority_epoch)
            .await
            .map_err(|_| StoreError::Unauthorized)?;
        if s.issuer_id() != id || s.principal() != principal || s.generation() != generation {
            return Err(StoreError::Unauthorized);
        }
        match access {
            Access::Command { method } | Access::Receipt { method } if method == self.method => {}
            _ => return Err(StoreError::Unauthorized),
        }
        verify_agent_setup_or_orch(db, &s, id, generation, self.method).await
    }
}
async fn verify_agent_setup_or_orch(
    db: &mut PgConnection,
    s: &Subject,
    id: &str,
    generation: i64,
    method: &'static str,
) -> Result<(), StoreError> {
    if designation::current(db, id, Some(generation), None)
        .await
        .map_err(|_| StoreError::Unauthorized)?
        .is_some()
    {
        return Ok(());
    }
    if agent_rule_allowed_projects(db, s, &[method], Permission::Write)
        .await?
        .is_empty()
    {
        return Err(StoreError::Unauthorized);
    }
    Ok(())
}
