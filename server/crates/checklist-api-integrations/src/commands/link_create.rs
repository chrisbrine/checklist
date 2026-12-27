//! Project-scoped `integration_link_create` and write-back config validation (§1.7, §6.1, §7.2–§7.3).

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{
    ExternalVisibility, IntegrationProviderManifest as Manifest,
    IntegrationProviderRegistry as Reg, IntegrationRefusalCode as R, LinkFilterConfig, StartMode,
};
use checklist_store_admission::Receipt;
use checklist_store_integrations::{
    ConnectionState as Cs, CreateLinkInput, EpicMode, connections, links,
};
use checklist_store_projects::{epics, new_id, project as load_project};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{
    authorized_read_projects, precheck_project_link_access, require_project_rule_changes,
};
use crate::commands::edge_validate::{EphemeralWebhookSecret, provision_link_webhook};
use crate::commands::helpers::{default_write_back_config, validate_write_back_config};
use crate::commands::{CommandInput, mk_event, submit_ephemeral_event, validate_scope_and_cap};
use crate::error::{ApiError, ApiRes, bad, conflict};
use crate::queries::parse_args;
use crate::types::link_json;

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkCreateArgs {
    connection_id: String,
    external_scope: String,
    scope_display: Option<String>,
    visibility: Option<ExternalVisibility>,
    epic_mode: Option<EpicMode>,
    epic_id: Option<String>,
    epic_name_template: Option<String>,
    #[serde(default)]
    filters: LinkFilterConfig,
    #[serde(default)]
    start_mode: StartMode,
    write_back_config: Option<Value>,
    activity_notes_enabled: Option<bool>,
    per_run_cap: Option<i32>,
    #[serde(default)]
    enable_webhook: bool,
}

pub(crate) async fn integration_link_create(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<(Receipt, Option<EphemeralWebhookSecret>)> {
    let pid = require_project_id(input.project_id)?;
    let args: LinkCreateArgs = parse_args(input.args)?;
    let cap = args.per_run_cap.unwrap_or(25);
    validate_scope_and_cap(&args.connection_id, &args.external_scope, cap)?;
    if args.epic_mode == Some(EpicMode::Existing) && args.epic_id.is_none() {
        return Err(bad("epic_id", "epic_id required for epic_mode=existing"));
    }
    let link_id = new_id();
    let (webhook_ct, ephemeral) =
        maybe_provision_webhook(svc, input.access, pid, &args, &link_id).await?;
    let (all_vis, readable) =
        authorized_read_projects(&svc.identity, input.access, None, "integration_list")
            .await
            .map(|(c, p)| (c.is_privileged(), p))
            .unwrap_or_else(|_| (false, vec![pid.to_owned()]));
    let (visible, reg, pid_owned) = (
        (!all_vis).then_some(readable),
        svc.registry.clone(),
        pid.to_owned(),
    );
    submit_ephemeral_event(
        svc,
        input,
        "integration_link_create",
        Some(pid),
        ephemeral,
        move |db, a, p, flag| {
            let (pid, args, reg, vis, lid, ct) = (
                pid_owned.clone(),
                args.clone(),
                reg.clone(),
                visible.clone(),
                link_id.clone(),
                webhook_ct.clone(),
            );
            Box::pin(async move {
                apply_create(
                    db,
                    (&reg, &pid, vis.as_deref()),
                    &args,
                    (&lid, ct),
                    (&a, p),
                    &flag,
                )
                .await
            })
        },
    )
    .await
}

async fn maybe_provision_webhook(
    svc: &Svc,
    access: &str,
    pid: &str,
    args: &LinkCreateArgs,
    link_id: &str,
) -> ApiRes<(Option<Vec<u8>>, Option<EphemeralWebhookSecret>)> {
    if !args.enable_webhook {
        return Ok((None, None));
    }
    precheck_project_link_access(&svc.identity, access, pid, "integration_link_create").await?;
    let conn = svc
        .store
        .integrations()
        .get_connection(&args.connection_id)
        .await?;
    let (ct, sec) = provision_link_webhook(svc, &conn.provider_id, link_id).await?;
    Ok((Some(ct), Some(sec)))
}

async fn apply_create(
    db: &mut PgConnection,
    (reg, pid, visible): (&Arc<Reg>, &str, Option<&[String]>),
    a: &LinkCreateArgs,
    (link_id, webhook_ct): (&str, Option<Vec<u8>>),
    (actor, proof): (&str, Option<Uuid>),
    applied: &AtomicBool,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let _ = require_project_rule_changes(db, pid, proof.is_some()).await?;
    let conn = connections::get_connection(db, &a.connection_id).await?;
    if conn.state == Cs::Revoked {
        return Err(conflict("revoked", json!({ "connection_id": conn.id })));
    }
    let m = reg.require_enabled(&conn.provider_id)?;
    let wb = resolve_create_write_back(m, a)?;
    if let Some(eid) = a.epic_id.as_deref() {
        let _ = epics::get(db, pid, eid).await?;
    }
    let mut inp = build_input(pid, a, (conn.provider_id, conn.host, m), wb, actor);
    inp.webhook_secret_ciphertext = webhook_ct;
    check_scope_available(db, &inp, visible).await?;
    let c = links::create_link_with_id(db, link_id, &inp).await?;
    applied.store(true, Ordering::SeqCst);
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

fn resolve_create_write_back(m: &Manifest, a: &LinkCreateArgs) -> ApiRes {
    if a.enable_webhook && !m.capabilities.webhook_nudge {
        return Err(ApiError::refusal(
            R::IntegrationActionUnsupported,
            "provider does not support webhook_nudge",
            json!({ "provider_id": m.id }),
        ));
    }
    match &a.write_back_config {
        Some(cfg) => {
            validate_write_back_config(m, cfg)?;
            Ok(cfg.clone())
        }
        None => Ok(default_write_back_config(m)),
    }
}

async fn check_scope_available(
    db: &mut PgConnection,
    inp: &CreateLinkInput,
    visible: Option<&[String]>,
) -> ApiRes<()> {
    let existing = links::list_all_non_removed_links(db)
        .await?
        .into_iter()
        .find(|l| {
            l.provider_id == inp.provider_id
                && l.host.eq_ignore_ascii_case(&inp.host)
                && l.external_scope.eq_ignore_ascii_case(&inp.external_scope)
        });
    let Some(link) = existing else {
        return Ok(());
    };
    let can_see = visible.is_none_or(|ps| ps.iter().any(|p| p == &link.project_id))
        || link.project_id == inp.project_id;
    let mut details = json!({});
    if can_see
        && let Ok(proj) = load_project(db, &link.project_id).await
        && let Some(name) = proj["name"].as_str()
    {
        details["existing_project_name"] = json!(name);
    }
    Err(ApiError::refusal(
        R::IntegrationScopeAlreadyLinked,
        "scope is already linked to a project",
        details,
    ))
}

fn build_input(
    pid: &str,
    a: &LinkCreateArgs,
    (provider_id, host, m): (String, String, &Manifest),
    wb: Value,
    actor: &str,
) -> CreateLinkInput {
    let epic_mode = a.epic_mode.unwrap_or(EpicMode::CreateOnFirstItem);
    let sd = a
        .scope_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or(a.external_scope.trim())
        .to_owned();
    let tmpl = a.epic_name_template.clone().or_else(|| {
        (epic_mode == EpicMode::CreateOnFirstItem).then(|| m.default_triage_name.clone())
    });
    CreateLinkInput {
        project_id: pid.to_owned(),
        connection_id: a.connection_id.clone(),
        provider_id,
        host,
        external_scope: a.external_scope.trim().to_ascii_lowercase(),
        scope_display: sd,
        visibility: a.visibility.unwrap_or(ExternalVisibility::Unknown),
        created_by: actor.to_owned(),
        epic_mode,
        epic_id: a.epic_id.clone(),
        epic_name_template: tmpl,
        triage_id: None,
        filters: a.filters.clone(),
        start_mode: a.start_mode,
        per_run_cap: a.per_run_cap.unwrap_or(25),
        activity_notes_enabled: a.activity_notes_enabled.unwrap_or(true),
        write_back_config: wb,
        webhook_secret_ciphertext: None,
    }
}

pub(crate) fn require_project_id(pid: Option<&str>) -> ApiRes<&str> {
    pid.filter(|p| identifier_valid(p))
        .ok_or_else(|| bad("project_id", "valid project_id required"))
}
