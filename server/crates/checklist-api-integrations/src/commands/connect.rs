//! `integration_connect` command handler (§7.1–§7.3).
use checklist_integration_core::{
    CredentialKind as Ck, HostMode, IntegrationProviderManifest as Manifest,
    IntegrationReasonCode as Rc, IntegrationRefusalCode as R, SetupMethodKind as Sm,
    ValidatedAccount,
};
use checklist_integration_edge::{EdgeCredentialInput as Eci, validate_vault_secret_name};
use checklist_store_admission::Receipt;
use checklist_store_integrations::{
    ConnectionState as Cs, CreateConnectionInput, CredentialStorage, connections,
};
use checklist_store_projects::new_id;
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::PgConnection;
use uuid::Uuid;

use crate::IntegrationApiService as Svc;
use crate::auth::require_integration_setup_authority;
use crate::commands::edge_validate::{
    ConsumedMaterial, EdgeValidationOutcome as Evo, consume_staged_handle, validate_via_edge,
};
use crate::commands::helpers::{HandleCommandPrecheck, precheck_handle_command};
use crate::commands::{
    CommandInput, connection_event_reply, create_connection_with_id, submit_event,
};
use crate::error::{ApiError, ApiRes, bad, bad_req};
use crate::queries::parse_args;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct ConnectArgs {
    provider_id: String,
    setup_method: Sm,
    credential_handle: Option<String>,
    vault_secret_name: Option<String>,
    host: Option<String>,
    account_display: Option<String>,
}
pub(crate) async fn integration_connect(svc: &Svc, input: CommandInput<'_>) -> ApiRes<Receipt> {
    let args: ConnectArgs = parse_args(input.args)?;
    let caller =
        require_integration_setup_authority(&svc.identity, input.access, &["integration_connect"])
            .await?
            .caller;
    let m = svc.registry.require_enabled(&args.provider_id)?;
    let principal = caller.subject.principal();
    let pre = precheck_handle_command(svc, &input, "integration_connect", principal).await?;
    let cid = new_id();
    let res = match pre {
        HandleCommandPrecheck::SkipHandleAndSubmit => Err(bad_req("command admission required")),
        HandleCommandPrecheck::Proceed => {
            match resolve_connect(svc, m, &args, principal, &cid).await {
                Ok(c) => Ok(c),
                Err(e) if e.code == R::IntegrationCredentialHandleInvalid.as_str() => Err(e),
                Err(e) => return Err(e),
            }
        }
    };
    submit_event(svc, input, "integration_connect", None, move |db, a, p| {
        let (id, r) = (cid.clone(), res.clone());
        Box::pin(async move { apply_connect(db, &id, r, &a, p).await })
    })
    .await
}
async fn apply_connect(
    db: &mut PgConnection,
    cid: &str,
    res: ApiRes<(CreateConnectionInput, Option<String>)>,
    actor: &str,
    proof: Option<Uuid>,
) -> ApiRes<(Value, Vec<checklist_store_events::EventDraft>)> {
    let (mut create, oauth_client_id) = res?;
    create.created_by = actor.to_owned();
    let conn = create_connection_with_id(db, cid, &create).await?;
    if conn.credential_kind == Ck::OauthToken
        && let Some(client_id) = oauth_client_id.as_deref()
    {
        connections::upsert_oauth_client_id(db, &conn.provider_id, client_id, actor).await?;
    }
    Ok(connection_event_reply(
        conn,
        "integration_connection_created",
        actor,
        proof,
    ))
}
async fn resolve_connect(
    svc: &Svc,
    m: &Manifest,
    a: &ConnectArgs,
    principal: &str,
    cid: &str,
) -> ApiRes<(CreateConnectionInput, Option<String>)> {
    if !m.setup_methods.iter().any(|s| s.kind == a.setup_method) {
        let d = json!({ "provider_id": m.id });
        return Err(ApiError::refusal(
            R::IntegrationActionUnsupported,
            "unsupported setup_method",
            d,
        ));
    }
    let mat = match a.setup_method {
        Sm::VaultReference => resolve_vault_material(m, a)?,
        Sm::Token | Sm::AppFlow => resolve_handle_material(svc, m, a, principal, cid).await?,
    };
    let oauth_client_id = mat.oauth_client_id.clone();
    match validate_via_edge(svc, &m.id, mat.edge_cred.clone()).await {
        Ok(acct) => Ok((build_input(m, a, mat, Some(acct))?, oauth_client_id)),
        Err(Evo::InstallationMissing) => Ok((build_input(m, a, mat, None)?, oauth_client_id)),
        Err(Evo::Fatal(err)) => Err(err),
    }
}
fn resolve_vault_material(m: &Manifest, a: &ConnectArgs) -> ApiRes<ConsumedMaterial> {
    if a.credential_handle.is_some() {
        return Err(bad("credential_handle", "forbidden"));
    }
    let n = a
        .vault_secret_name
        .as_deref()
        .ok_or_else(|| bad("vault_secret_name", "required"))?;
    validate_vault_secret_name(n).map_err(|_| bad("vault_secret_name", "invalid"))?;
    let (vault, host) = (n.trim().to_owned(), resolve_host(m, a.host.as_deref())?);
    Ok(ConsumedMaterial {
        storage: CredentialStorage::VaultSecret {
            vault_secret_name: vault.clone(),
        },
        edge_cred: Eci::VaultReference {
            vault_secret_name: vault,
            host: host.clone(),
            account_hint: a.account_display.clone(),
        },
        kind: Ck::VaultReference,
        host,
        expires_at: None,
        oauth_client_id: None,
    })
}
async fn resolve_handle_material(
    svc: &Svc,
    m: &Manifest,
    a: &ConnectArgs,
    principal: &str,
    cid: &str,
) -> ApiRes<ConsumedMaterial> {
    if a.vault_secret_name.is_some() {
        return Err(bad("vault_secret_name", "forbidden"));
    }
    if let Some(explicit) = a.host.as_deref() {
        let _ = resolve_host(m, Some(explicit))?;
    }
    let h = a
        .credential_handle
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .ok_or_else(|| bad("credential_handle", "required"))?;
    consume_staged_handle(svc, &m.id, cid, h, principal).await
}
fn resolve_host(m: &Manifest, explicit: Option<&str>) -> ApiRes<String> {
    let clean = explicit
        .map(|h| h.trim().to_ascii_lowercase())
        .filter(|h| !h.is_empty());
    let chosen = match m.host.mode {
        HostMode::Configurable => clean.ok_or_else(|| bad("host", "host required"))?,
        HostMode::Fixed => clean
            .or_else(|| m.host.default_host.clone())
            .ok_or_else(|| bad("host", "missing"))?,
    };
    if !m.host_allowed(&chosen, Some(&chosen)) {
        return Err(bad("host", "host not allowlisted"));
    }
    Ok(chosen)
}
fn build_input(
    m: &Manifest,
    a: &ConnectArgs,
    mat: ConsumedMaterial,
    acct_opt: Option<ValidatedAccount>,
) -> ApiRes<CreateConnectionInput> {
    let custom = a
        .account_display
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);
    let (host, display, scopes, summary, state, reason, exp) = match acct_opt {
        Some(ac) => {
            if !ac.missing_permissions.is_empty() {
                return Err(ApiError::validation_failed(
                    Some(Rc::PermissionMissing),
                    ac.missing_permissions,
                    "missing perms",
                ));
            }
            (
                ac.resolved_api_host.unwrap_or(ac.host),
                custom.unwrap_or(ac.account_display),
                ac.granted_scopes,
                ac.permission_summary,
                Cs::Active,
                None,
                ac.expires_at.or(mat.expires_at),
            )
        }
        None => (
            mat.host,
            custom.unwrap_or_else(|| format!("{} App", m.display_name)),
            Vec::new(),
            "Install the app on at least one repository to finish setup.".into(),
            Cs::NeedsAttention,
            Some(Rc::InstallationMissing),
            mat.expires_at,
        ),
    };
    Ok(CreateConnectionInput {
        provider_id: m.id.clone(),
        host,
        account_display: display,
        setup_method: a.setup_method,
        credential_kind: mat.kind,
        credential: mat.storage,
        granted_scopes: scopes,
        missing_permissions: Vec::new(),
        permission_summary: summary,
        initial_state: state,
        reason_code: reason,
        expires_at: exp,
        created_by: String::new(),
    })
}
