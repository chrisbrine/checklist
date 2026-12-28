//! Installation-wide `integration_disconnect` and `integration_settings_save` handlers (§7.2).

use checklist_domain::identity::identifier_valid;
use checklist_integration_core::IntegrationRefusalCode as R;
use checklist_store_admission::Receipt;
use checklist_store_integrations::{connections, runs};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{
    SetupAuthority, check_connection_manage_access, precheck_connection_manage,
    require_integration_setup_authority,
};
use crate::commands::{CommandInput, mk_event, submit_event};
use crate::error::{ApiError, ApiRes, bad};
use crate::queries::parse_args;
use crate::types::connection_json;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct DisconnectArgs {
    connection_id: String,
    expected_revision: i64,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SettingsArgs {
    integration_check_interval_hours: Option<f64>,
    expected_revision: i64,
}

pub(crate) async fn integration_disconnect(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    let a: DisconnectArgs = parse_args(input.args)?;
    if !identifier_valid(&a.connection_id) {
        return Err(bad("connection_id", "invalid"));
    }
    let auth = require_integration_setup_authority(
        &svc.identity,
        input.access,
        &["integration_disconnect"],
    )
    .await?;
    if let Ok(conn) = svc
        .store
        .integrations()
        .get_connection(&a.connection_id)
        .await
    {
        precheck_connection_manage(svc, &auth, &conn).await?;
    }
    let (cid, rev) = (a.connection_id, a.expected_revision);
    submit_event(
        svc,
        input,
        "integration_disconnect",
        None,
        move |db, a, p| {
            let (cid, auth) = (cid.clone(), auth.clone());
            Box::pin(async move { apply_disconnect(db, &auth, &cid, rev, &a, p).await })
        },
    )
    .await
}

pub(crate) async fn integration_settings_save(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<Receipt> {
    let a: SettingsArgs = parse_args(input.args)?;
    if a.integration_check_interval_hours.is_some_and(|h| {
        !checklist_store_integrations::InstallationIntegrationSettings::HOURS.contains(&h)
    }) {
        let d = json!({ "field": "integration_check_interval_hours" });
        return Err(ApiError::refusal(
            R::IntegrationCheckIntervalInvalid,
            "0.1..=720 or null",
            d,
        ));
    }
    let (iv, rev) = (a.integration_check_interval_hours, a.expected_revision);
    submit_event(
        svc,
        input,
        "integration_settings_save",
        None,
        move |db, a, p| Box::pin(async move { apply_settings(db, iv, rev, &a, p).await }),
    )
    .await
}

async fn apply_disconnect(
    db: &mut PgConnection,
    auth: &SetupAuthority,
    cid: &str,
    rev: i64,
    actor: &str,
    proof: Option<Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let cur = connections::get_connection(db, cid).await?;
    check_connection_manage_access(db, auth, &cur).await?;
    let o = connections::revoke_connection(db, cid, rev).await?;
    let p = json!({ "connection_id": o.connection.id, "links_marked_no_account": o.links_marked_no_account, "actions_canceled": o.actions_canceled });
    let ev = mk_event(
        (None, Some(&o.connection.id)),
        (actor, proof),
        "integration_connection_disconnected",
        Some(o.connection.revision),
        p,
    );
    let reply = json!({ "connection": connection_json(o.connection, true, 0), "links_marked_no_account": o.links_marked_no_account, "actions_canceled": o.actions_canceled });
    Ok((reply, vec![ev]))
}

async fn apply_settings(
    db: &mut PgConnection,
    iv: Option<f64>,
    rev: i64,
    actor: &str,
    proof: Option<Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let s = runs::save_installation_settings(db, iv, rev).await?;
    let p = json!({ "integration_check_interval_hours": crate::queries::wire_hours(s.check_interval_hours), "settings_revision": s.settings_revision });
    let ev = mk_event(
        (None, None),
        (actor, proof),
        "integration_settings_saved",
        Some(s.settings_revision),
        p.clone(),
    );
    Ok((p, vec![ev]))
}
