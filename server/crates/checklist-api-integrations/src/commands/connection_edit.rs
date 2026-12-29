//! `integration_connection_edit` command handler (rotate credential, `validate_only`, metadata).
use checklist_domain::identity::identifier_valid;
use checklist_integration_core::{CredentialKind, IntegrationRefusalCode as R, ValidatedAccount};
use checklist_integration_edge::{EdgeCredentialInput as Eci, validate_vault_secret_name};
use checklist_store_admission::Receipt;
use checklist_store_integrations::{
    ConnectionRecord, ConnectionState as Cs, CredentialStorage, EditConnectionInput, connections,
};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::{
    SetupAuthority, check_connection_manage_access, precheck_connection_manage,
    require_integration_setup_authority,
};
use crate::commands::edge_validate::{
    consume_staged_handle, load_usable_connection_credential, require_valid_account,
};
use crate::commands::helpers::{HandleCommandPrecheck, precheck_handle_command};
use crate::commands::{CommandInput, connection_event_reply, submit_event};
use crate::error::{ApiError, ApiRes, bad, bad_req, conflict};
use crate::queries::parse_args;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct EditArgs {
    connection_id: String,
    expected_revision: i64,
    credential_handle: Option<String>,
    vault_secret_name: Option<String>,
    #[serde(default)]
    validate_only: bool,
    account_display: Option<String>,
}
pub(crate) async fn integration_connection_edit(
    svc: &Svc,
    input: CommandInput<'_>,
) -> ApiRes<Receipt> {
    let a: EditArgs = parse_args(input.args)?;
    if !identifier_valid(&a.connection_id) {
        return Err(bad("connection_id", "invalid"));
    }
    if a.credential_handle.is_some() && a.vault_secret_name.is_some() {
        return Err(bad_req(
            "give at most one of credential_handle or vault_secret_name",
        ));
    }
    let m = "integration_connection_edit";
    let auth = require_integration_setup_authority(&svc.identity, input.access, &[m]).await?;
    let cur = svc
        .store
        .integrations()
        .get_connection(&a.connection_id)
        .await?;
    precheck_connection_manage(svc, &auth, &cur).await?;
    let _ = svc.registry.require_enabled(&cur.provider_id)?;
    let principal = auth.caller.subject.principal();
    let prep = match precheck_handle_command(svc, &input, m, principal).await? {
        HandleCommandPrecheck::SkipHandleAndSubmit => Err(bad_req("command admission required")),
        HandleCommandPrecheck::Proceed => resolve_edit(svc, &cur, &a, principal).await?,
    };
    submit_event(svc, input, m, None, move |db, a, p| {
        let (prep, auth) = (prep.clone(), auth.clone());
        Box::pin(async move { apply_edit(db, &auth, prep, &a, p).await })
    })
    .await
}
async fn apply_edit(
    db: &mut PgConnection,
    auth: &SetupAuthority,
    prep: ApiRes<(EditConnectionInput, bool, Option<String>)>,
    actor: &str,
    proof: Option<Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let (edit, activate, oauth_client_id) = prep?;
    let cur = connections::get_connection(db, &edit.id).await?;
    check_connection_manage_access(db, auth, &cur).await?;
    let mut conn = connections::edit_connection(db, &edit).await?;
    if activate && (conn.state != Cs::Active || conn.reason_code.is_some()) {
        conn = connections::set_connection_health(db, &conn.id, Cs::Active, None, &[]).await?;
    }
    if conn.credential_kind == CredentialKind::OauthToken
        && let Some(client_id) = oauth_client_id.as_deref()
    {
        connections::upsert_oauth_client_id(db, &conn.provider_id, client_id, actor).await?;
    }
    Ok(connection_event_reply(
        conn,
        "integration_connection_edited",
        actor,
        proof,
    ))
}
async fn resolve_edit(
    svc: &Svc,
    cur: &ConnectionRecord,
    a: &EditArgs,
    principal: &str,
) -> ApiRes<ApiRes<(EditConnectionInput, bool, Option<String>)>> {
    if cur.state == Cs::Revoked {
        return Ok(Err(conflict("revoked", json!({ "connection_id": cur.id }))));
    }
    if cur.revision != a.expected_revision {
        return Ok(Err(ApiError::revision_conflict(cur.revision)));
    }
    match prepare_edit(svc, cur, a, principal).await {
        Ok(res) => Ok(Ok(res)),
        Err(e) if e.code == R::IntegrationCredentialHandleInvalid.as_str() => Ok(Err(e)),
        Err(e) => Err(e),
    }
}
async fn prepare_edit(
    svc: &Svc,
    cur: &ConnectionRecord,
    a: &EditArgs,
    principal: &str,
) -> ApiRes<(EditConnectionInput, bool, Option<String>)> {
    if let Some(h) = a.credential_handle.as_deref() {
        let mat = consume_staged_handle(svc, &cur.provider_id, &cur.id, h, principal).await?;
        let acct = require_valid_account(svc, &cur.provider_id, mat.edge_cred, false).await?;
        return Ok((
            build_edit(
                a,
                Some((mat.kind, mat.storage)),
                Some((acct, mat.expires_at)),
            ),
            true,
            mat.oauth_client_id,
        ));
    }
    if let Some(v) = a.vault_secret_name.as_deref() {
        validate_vault_secret_name(v).map_err(|_| bad("vault_secret_name", "invalid"))?;
        let name = v.trim().to_owned();
        let cred = Eci::VaultReference {
            vault_secret_name: name.clone(),
            host: cur.host.clone(),
            account_hint: a.account_display.clone(),
        };
        let acct = require_valid_account(svc, &cur.provider_id, cred, false).await?;
        let storage = (
            CredentialKind::VaultReference,
            CredentialStorage::VaultSecret {
                vault_secret_name: name,
            },
        );
        return Ok((build_edit(a, Some(storage), Some((acct, None))), true, None));
    }
    if a.validate_only {
        let (_, cred) = load_usable_connection_credential(svc, &cur.id).await?;
        let acct = require_valid_account(svc, &cur.provider_id, cred, true).await?;
        return Ok((build_edit(a, None, Some((acct, None))), true, None));
    }
    Ok((build_edit(a, None, None), false, None))
}
fn build_edit(
    a: &EditArgs,
    credential: Option<(CredentialKind, CredentialStorage)>,
    validated: Option<(ValidatedAccount, Option<OffsetDateTime>)>,
) -> EditConnectionInput {
    let (acct, expiry) = validated.unzip();
    let display = a
        .account_display
        .clone()
        .or_else(|| acct.as_ref().map(|v| v.account_display.clone()));
    let expires = acct.as_ref().map(|v| v.expires_at.or(expiry.flatten()));
    EditConnectionInput {
        id: a.connection_id.clone(),
        expected_revision: a.expected_revision,
        account_display: display,
        credential,
        granted_scopes: acct.as_ref().map(|v| v.granted_scopes.clone()),
        missing_permissions: acct.as_ref().map(|_| Vec::new()),
        permission_summary: acct.map(|v| v.permission_summary),
        expires_at: expires,
        last_checked_at: Some(OffsetDateTime::now_utc()),
    }
}
