//! Link mutations: `integration_link_edit`, `integration_link_remove`, owner-only `integration_links_resume`.

use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use crate::IntegrationApiService as Svc;
use crate::auth::{
    precheck_project_link_access, require_owner_audience, require_project_rule_changes,
};
use crate::commands::edge_validate::{EphemeralWebhookSecret, provision_link_webhook};
use crate::commands::helpers::validate_write_back_config;
use crate::commands::link_create::require_project_id;
use crate::commands::{CommandInput, mk_event, submit_ephemeral_event, submit_event};
use crate::error::{ApiError, ApiRes, bad};
use crate::queries::parse_args;
use crate::types::link_json;
use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{IntegrationProviderRegistry as Reg, LinkFilterConfig, StartMode};
use checklist_integration_writeback::planner::MissedDone;
use checklist_store_admission::Receipt;
use checklist_store_integrations as store;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkEditArgs {
    link_id: String,
    expected_revision: i64,
    epic_mode: Option<store::EpicMode>,
    #[serde(default)]
    epic_id: Option<Option<String>>,
    #[serde(default)]
    epic_name_template: Option<Option<String>>,
    filters: Option<LinkFilterConfig>,
    start_mode: Option<StartMode>,
    write_back_config: Option<Value>,
    activity_notes_enabled: Option<bool>,
    per_run_cap: Option<i32>,
    enable_webhook: Option<bool>,
    #[serde(default)]
    rotate_webhook_secret: bool,
}
#[derive(Clone, serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkRemoveArgs {
    link_id: String,
    expected_revision: i64,
}
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct LinksResumeArgs {
    confirm_no_competing_instance: bool,
    link_id: Option<String>,
}

pub(crate) async fn integration_link_edit(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<(Receipt, Option<EphemeralWebhookSecret>)> {
    let pid = require_project_id(input.project_id)?;
    let a: LinkEditArgs = parse_args(input.args)?;
    if !identifier_valid(&a.link_id) {
        return Err(bad("link_id", "invalid"));
    }
    if a.per_run_cap.is_some_and(|c| !(1..=100).contains(&c)) {
        return Err(bad("per_run_cap", "1..=100"));
    }
    if a.enable_webhook == Some(false) && a.rotate_webhook_secret {
        return Err(bad(
            "rotate_webhook_secret",
            "cannot rotate while disabling",
        ));
    }
    let (webhook_change, ephemeral) = prepare_webhook_edit(
        svc,
        input.access,
        pid,
        &a.link_id,
        a.enable_webhook,
        a.rotate_webhook_secret,
    )
    .await?;
    let (pid_owned, reg) = (pid.to_owned(), svc.registry.clone());
    let edit = store::EditLinkInput {
        id: a.link_id,
        expected_revision: a.expected_revision,
        epic_mode: a.epic_mode,
        epic_id: a.epic_id,
        epic_name_template: a.epic_name_template,
        filters: a.filters,
        start_mode: a.start_mode,
        write_back_config: a.write_back_config,
        activity_notes_enabled: a.activity_notes_enabled,
        per_run_cap: a.per_run_cap,
    };
    submit_ephemeral_event(
        svc,
        input,
        "integration_link_edit",
        Some(pid),
        ephemeral,
        move |db, a, p, flag| {
            let (pid, e, r, wh) = (
                pid_owned.clone(),
                edit.clone(),
                reg.clone(),
                webhook_change.clone(),
            );
            Box::pin(async move { apply_edit(db, (&r, &pid), &e, wh, (&a, p), &flag).await })
        },
    )
    .await
}

async fn prepare_webhook_edit(
    svc: &Svc,
    access: &str,
    pid: &str,
    link_id: &str,
    enable: Option<bool>,
    rotate: bool,
) -> ApiRes<(Option<Option<Vec<u8>>>, Option<EphemeralWebhookSecret>)> {
    if enable == Some(false) {
        return Ok((Some(None), None));
    }
    if !rotate && enable != Some(true) {
        return Ok((None, None));
    }
    precheck_project_link_access(&svc.identity, access, pid, "integration_link_edit").await?;
    let cur = svc.store.integrations().get_link(link_id).await?;
    if cur.project_id != pid || cur.removed_at.is_some() {
        return Err(ApiError::not_found("link_id"));
    }
    if !rotate && cur.has_webhook_secret {
        return Ok((None, None));
    }
    let (ct, sec) = provision_link_webhook(svc, &cur.provider_id, link_id).await?;
    Ok((Some(Some(ct)), Some(sec)))
}

#[derive(Clone)]
enum LinkCommand {
    Remove(LinkRemoveArgs),
    Writeback(MissedDone),
}

pub(crate) async fn apply_link_command(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    let pid = require_project_id(input.project_id)?;
    let (method, command) = match input.method {
        "integration_link_remove" => (
            "integration_link_remove",
            LinkCommand::Remove(parse_args(input.args)?),
        ),
        "integration_writeback_done" => (
            "integration_writeback_done",
            LinkCommand::Writeback(parse_args(input.args)?),
        ),
        _ => return Err(ApiError::not_found("command")),
    };
    let lid = match &command {
        LinkCommand::Remove(a) => &a.link_id,
        LinkCommand::Writeback(a) => &a.link_id,
    };
    if !identifier_valid(lid) {
        return Err(bad("link_id", "invalid"));
    }
    let (project, link) = (pid.to_owned(), lid.clone());
    submit_event(svc, input, method, Some(pid), move |db, actor, proof| {
        let (pid, lid, cmd) = (project.clone(), link.clone(), command.clone());
        Box::pin(async move { execute_link_command(db, &pid, &lid, cmd, &actor, proof).await })
    })
    .await
}

async fn execute_link_command(
    db: &mut PgConnection,
    pid: &str,
    lid: &str,
    cmd: LinkCommand,
    actor: &str,
    proof: Option<uuid::Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let _ = load_owned(db, pid, lid, proof.is_some()).await?;
    let (kind, revision, payload, reply) = match cmd {
        LinkCommand::Writeback(a) => {
            let data = a.enqueue(db, pid).await?;
            ("integration_writeback_queued", None, data.clone(), data)
        }
        LinkCommand::Remove(a) => {
            let o = store::links::remove_link(db, lid, a.expected_revision).await?;
            let payload = json!({"link_id":lid,"actions_canceled":o.actions_canceled});
            let revision = Some(o.link.revision);
            let reply = json!({"link":link_json(o.link),"actions_canceled":o.actions_canceled});
            ("integration_link_removed", revision, payload, reply)
        }
    };
    let event = mk_event(
        (Some(pid), Some(lid)),
        (actor, proof),
        kind,
        revision,
        payload,
    );
    Ok((reply, vec![event]))
}

pub(crate) async fn integration_links_resume(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<Receipt> {
    require_owner_audience(input.access)?;
    let a: LinksResumeArgs = parse_args(input.args)?;
    if !a.confirm_no_competing_instance {
        return Err(bad("confirm_no_competing_instance", "required"));
    }
    if a.link_id.as_deref().is_some_and(|l| !identifier_valid(l)) {
        return Err(bad("link_id", "invalid"));
    }
    let lid = a.link_id;
    submit_event(
        svc,
        input,
        "integration_links_resume",
        None,
        move |db, a, p| {
            let l = lid.clone();
            Box::pin(async move { apply_resume(db, l.as_deref(), &a, p).await })
        },
    )
    .await
}

async fn load_owned(
    db: &mut PgConnection,
    pid: &str,
    lid: &str,
    owner: bool,
) -> ApiRes<store::IntegrationLinkRecord> {
    let _ = require_project_rule_changes(db, pid, owner).await?;
    let cur = store::links::get_link(db, lid).await?;
    if cur.project_id != pid || cur.removed_at.is_some() {
        return Err(ApiError::not_found("link_id"));
    }
    Ok(cur)
}

async fn apply_edit(
    db: &mut PgConnection,
    (reg, pid): (&Arc<Reg>, &str),
    edit: &store::EditLinkInput,
    webhook_change: Option<Option<Vec<u8>>>,
    (actor, proof): (&str, Option<uuid::Uuid>),
    applied: &AtomicBool,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let cur = load_owned(db, pid, &edit.id, proof.is_some()).await?;
    let m = reg.require_enabled(&cur.provider_id)?;
    if let Some(cfg) = &edit.write_back_config {
        validate_write_back_config(m, cfg)?;
    }
    if let Some(eid) = edit.epic_id.as_ref().and_then(Option::as_deref) {
        let _ = checklist_store_projects::epics::get(db, pid, eid).await?;
    }
    let mut u = store::links::edit_link(db, edit).await?;
    if let Some(wh) = webhook_change {
        u = store::links::set_link_webhook_secret(db, &u.id, wh.as_deref()).await?;
        if wh.is_some() {
            applied.store(true, Ordering::SeqCst);
        }
    }
    let payload = json!({ "link_id": u.id, "revision": u.revision });
    let ev = mk_event(
        (Some(&u.project_id), Some(&u.id)),
        (actor, proof),
        "integration_link_edited",
        Some(u.revision),
        payload,
    );
    Ok((json!({ "link": link_json(u) }), vec![ev]))
}

async fn apply_resume(
    db: &mut PgConnection,
    lid: Option<&str>,
    actor: &str,
    proof: Option<uuid::Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let resumed = store::restore::resume_paused_links(db, lid).await?;
    let ids: Vec<String> = resumed.iter().map(|l| l.id.clone()).collect();
    let views: Vec<Value> = resumed.into_iter().map(link_json).collect();
    let p = json!({ "resumed_count": views.len(), "link_ids": ids });
    let ev = mk_event(
        (None, lid),
        (actor, proof),
        "integration_links_resumed",
        None,
        p,
    );
    Ok((
        json!({ "resumed_count": views.len(), "links": views }),
        vec![ev],
    ))
}
