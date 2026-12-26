//! Project-scoped `integration_link_create` and write-back config validation (§1.7, §6.1, §7.2–§7.3).

use std::sync::Arc;

use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{
    ExternalVisibility, IntegrationProviderManifest as Manifest,
    IntegrationProviderRegistry as Reg, IntegrationRefusalCode as R, LinkFilterConfig,
    ProviderCapabilities, StartMode,
};
use checklist_store_admission::Receipt;
use checklist_store_integrations::{
    ConnectionState as Cs, CreateLinkInput, EpicMode, connections, links,
};
use checklist_store_projects::epics;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::require_project_rule_changes;
use crate::commands::{CommandInput, mk_event, submit_event, validate_scope_and_cap};
use crate::error::{ApiError, ApiRes, bad, conflict};
use crate::queries::parse_args;
use crate::types::link_json;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkCreateArgs {
    connection_id: String,
    external_scope: String,
    scope_display: Option<String>,
    #[serde(default = "def_vis")]
    visibility: ExternalVisibility,
    #[serde(default = "def_epic")]
    epic_mode: EpicMode,
    epic_id: Option<String>,
    epic_name_template: Option<String>,
    #[serde(default)]
    filters: LinkFilterConfig,
    #[serde(default)]
    start_mode: StartMode,
    write_back_config: Option<Value>,
    #[serde(default = "def_true")]
    activity_notes_enabled: bool,
    #[serde(default = "def_cap")]
    per_run_cap: i32,
}
const fn def_vis() -> ExternalVisibility {
    ExternalVisibility::Unknown
}
const fn def_epic() -> EpicMode {
    EpicMode::CreateOnFirstItem
}
const fn def_true() -> bool {
    true
}
const fn def_cap() -> i32 {
    25
}

pub(crate) async fn integration_link_create(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    let pid = require_project_id(input.project_id)?;
    let args: LinkCreateArgs = parse_args(input.args)?;
    validate_scope_and_cap(&args.connection_id, &args.external_scope, args.per_run_cap)?;
    if args.epic_mode == EpicMode::Existing && args.epic_id.is_none() {
        return Err(bad("epic_id", "epic_id required for epic_mode=existing"));
    }
    let (reg, pid_owned) = (svc.registry.clone(), pid.to_owned());
    submit_event(
        svc,
        input,
        "integration_link_create",
        Some(pid),
        move |db, a, p| {
            let (pid, args, reg) = (pid_owned.clone(), args.clone(), reg.clone());
            Box::pin(async move { apply_create(db, &reg, &pid, &args, &a, p).await })
        },
    )
    .await
}

async fn apply_create(
    db: &mut PgConnection,
    reg: &Arc<Reg>,
    pid: &str,
    a: &LinkCreateArgs,
    actor: &str,
    proof: Option<Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let _ = require_project_rule_changes(db, pid, proof.is_some()).await?;
    let conn = connections::get_connection(db, &a.connection_id).await?;
    if conn.state == Cs::Revoked {
        return Err(conflict(
            "revoked connection",
            json!({ "connection_id": conn.id }),
        ));
    }
    let m = reg.require_enabled(&conn.provider_id)?;
    let wb = match &a.write_back_config {
        Some(cfg) => {
            validate_write_back_config(m, cfg)?;
            cfg.clone()
        }
        None => default_write_back_config(m),
    };
    if let Some(eid) = a.epic_id.as_deref() {
        let _ = epics::get(db, pid, eid).await?;
    }
    let inp = build_input(pid, a, (conn.provider_id, conn.host, m), wb, actor);
    let c = links::create_link(db, &inp).await?;
    let p = json!({ "link_id": c.id, "connection_id": c.connection_id, "provider_id": c.provider_id, "external_scope": c.external_scope });
    let ev = mk_event(
        (Some(&c.project_id), Some(&c.id)),
        (actor, proof),
        "integration_link_created",
        Some(c.revision),
        p,
    );
    Ok((json!({ "link": link_json(c) }), vec![ev]))
}

fn build_input(
    pid: &str,
    a: &LinkCreateArgs,
    (provider_id, host, m): (String, String, &Manifest),
    wb: Value,
    actor: &str,
) -> CreateLinkInput {
    let sd = a
        .scope_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(a.external_scope.trim())
        .to_owned();
    let tmpl = a.epic_name_template.clone().or_else(|| {
        (a.epic_mode == EpicMode::CreateOnFirstItem).then(|| m.default_triage_name.clone())
    });
    CreateLinkInput {
        project_id: pid.to_owned(),
        connection_id: a.connection_id.clone(),
        provider_id,
        host,
        external_scope: a.external_scope.trim().to_ascii_lowercase(),
        scope_display: sd,
        visibility: a.visibility,
        created_by: actor.to_owned(),
        epic_mode: a.epic_mode,
        epic_id: a.epic_id.clone(),
        epic_name_template: tmpl,
        triage_id: None,
        filters: a.filters.clone(),
        start_mode: a.start_mode,
        per_run_cap: a.per_run_cap,
        activity_notes_enabled: a.activity_notes_enabled,
        write_back_config: wb,
        webhook_secret_ciphertext: None,
    }
}

pub(crate) fn require_project_id(pid: Option<&str>) -> ApiRes<&str> {
    pid.filter(|p| identifier_valid(p))
        .ok_or_else(|| bad("project_id", "valid project_id required"))
}

pub(crate) fn validate_write_back_config(m: &Manifest, cfg: &Value) -> Result<(), ApiError> {
    let obj = cfg
        .as_object()
        .ok_or_else(|| bad("write_back_config", "must be object"))?;
    for (k, v) in obj {
        if let Some(ok) = bool_option_allowed(m.capabilities, k) {
            bool_cap(k, v, ok)?;
        } else if k == "comment_style" {
            check_comment_style(v)?;
        } else if k == "resolve_preference" {
            check_resolve_pref(m, v)?;
        } else {
            return Err(bad("write_back_config", format!("unknown option '{k}'")));
        }
    }
    Ok(())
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

fn default_write_back_config(m: &Manifest) -> Value {
    let mut map: serde_json::Map<String, Value> = m
        .actions
        .iter()
        .map(|a| (a.id.clone(), Value::Bool(a.default_enabled)))
        .collect();
    map.insert(
        "comment_style".to_owned(),
        Value::String("agent_note_or_fixed".to_owned()),
    );
    Value::Object(map)
}

fn bool_cap(k: &str, v: &Value, ok: bool) -> Result<(), ApiError> {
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
    Ok(())
}

fn check_comment_style(v: &Value) -> Result<(), ApiError> {
    if !v
        .as_str()
        .is_some_and(|s| matches!(s, "agent_note_or_fixed" | "fixed_only"))
    {
        return Err(bad(
            "write_back_config.comment_style",
            "invalid comment_style",
        ));
    }
    Ok(())
}

fn check_resolve_pref(m: &Manifest, v: &Value) -> Result<(), ApiError> {
    let p = v
        .as_str()
        .ok_or_else(|| bad("write_back_config.resolve_preference", "must be str"))?;
    let ok = match p {
        "in_commit" => m.capabilities.resolve_in_commit,
        "in_next_release" => m.capabilities.resolve_in_next_release,
        "plain" => m.capabilities.resolve,
        _ => {
            return Err(bad(
                "write_back_config.resolve_preference",
                "invalid resolve_preference",
            ));
        }
    };
    if !ok {
        let d = json!({ "option": "resolve_preference", "value": p });
        return Err(ApiError::refusal(
            R::IntegrationActionUnsupported,
            "unsupported resolve_preference",
            d,
        ));
    }
    Ok(())
}
