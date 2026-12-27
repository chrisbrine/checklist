//! Shared event constructors, input validators, write-back config checks, and setup command policy.

use std::sync::Arc;

use checklist_domain::identity::{Audience as A, Permission, identifier_valid};
use checklist_integration_core::{
    IntegrationProviderManifest as Manifest, IntegrationRefusalCode as R, ProviderCapabilities,
};
use checklist_store_admission::{
    Access, Authorize, Caller, CommandOutcome, ReceiptBody, Scope, Terminal, TransactionWork,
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

use crate::auth::agent_rule_allowed_projects;
use crate::error::{ApiError, bad};
use crate::types::connection_json;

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
    if !(1..=100).contains(&cap) {
        return Err(bad("per_run_cap", "1..=100"));
    }
    Ok(())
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
            return Err(ApiError::refusal(
                R::IntegrationActionUnsupported,
                format!("unsupported '{k}'"),
                json!({ "option": k }),
            ));
        }
        return Ok(());
    }
    if k == "comment_style" {
        return v
            .as_str()
            .is_some_and(|s| matches!(s, "agent_note_or_fixed" | "fixed_only"))
            .then_some(())
            .ok_or_else(|| bad("write_back_config.comment_style", "invalid"));
    }
    if k == "resolve_preference" {
        return check_resolve_pref(m, v);
    }
    Err(bad("write_back_config", format!("unknown option '{k}'")))
}

fn bool_option_allowed(c: ProviderCapabilities, k: &str) -> Option<bool> {
    Some(match k {
        "close_on_done" => c.close || c.resolve,
        "resolve_on_done" => c.resolve,
        "comment_on_cancel" => c.comment,
        "close_on_cancel" => c.close_not_planned || c.close,
        "reopen_on_reopen" => c.reopen || c.unresolve,
        "unresolve_on_reopen" => c.unresolve,
        _ => return None,
    })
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
    if !ok {
        return Err(ApiError::refusal(
            R::IntegrationActionUnsupported,
            "unsupported resolve_preference",
            json!({ "option": "resolve_preference", "value": p }),
        ));
    }
    Ok(())
}

pub(crate) fn default_write_back_config(m: &Manifest) -> Value {
    let mut map: serde_json::Map<String, Value> = m
        .actions
        .iter()
        .map(|a| (a.id.clone(), Value::Bool(a.default_enabled)))
        .collect();
    map.insert("comment_style".to_owned(), json!("agent_note_or_fixed"));
    Value::Object(map)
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
