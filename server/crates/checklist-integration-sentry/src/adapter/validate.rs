//! Credential validation, permission verification, and regional API host discovery.

use checklist_integration_core::{
    EdgeRequestContext, ResolvedCredential, SourceError, ValidatedAccount,
};

use crate::adapter::SentryIssueSource;
use crate::api::{SentryAuthIndex, SentryProject};
use crate::http::errors::ErrorContext;
use crate::manifest::SENTRY_DEFAULT_HOST;

const PERM_ORG_READ: &str = "Organization: read";
const PERM_PROJECT_READ: &str = "Project: read";
const PERM_ISSUE_EVENT_RW: &str = "Issue & Event: read & write";

pub(super) async fn validate_credential(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<ValidatedAccount, SourceError> {
    if credential.secret().trim().is_empty() {
        return Err(SourceError::CredentialRejected {
            message: "Sentry authentication token is empty".to_owned(),
        });
    }
    if credential
        .expires_at
        .is_some_and(|exp| exp <= ctx.observed_at)
    {
        return Err(SourceError::CredentialExpired {
            expired_at: credential.expires_at,
            message: "Sentry internal integration token has expired".to_owned(),
        });
    }
    let scopes = fetch_granted_scopes(source, ctx, credential).await?;
    check_declared_scopes(&scopes)?;
    let (org, region_host) = source
        .discover_org(ctx, credential, credential.account_hint.as_deref())
        .await?;
    if scopes.is_empty() {
        probe_regional_project_access(source, ctx, credential, &region_host, &org.slug).await?;
    }
    let account_display = format_org_display(&org.name, &org.slug);
    let granted_scopes = if scopes.is_empty() {
        default_inferred_scopes()
    } else {
        scopes
    };
    Ok(ValidatedAccount {
        account_display,
        host: SENTRY_DEFAULT_HOST.to_owned(),
        resolved_api_host: Some(region_host),
        granted_scopes,
        missing_permissions: Vec::new(),
        permission_summary: format!("{PERM_ISSUE_EVENT_RW}, {PERM_PROJECT_READ}, {PERM_ORG_READ}"),
        expires_at: credential.expires_at,
    })
}

async fn fetch_granted_scopes(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
) -> Result<Vec<String>, SourceError> {
    let control = source.control_host(ctx)?;
    match source
        .http
        .get_json::<SentryAuthIndex>(
            ctx,
            credential,
            &control,
            "/api/0/",
            ErrorContext::Credential {
                required_permission: PERM_ORG_READ,
            },
        )
        .await
    {
        Ok(resp) => {
            let mut scopes = resp.value.auth.map(|a| a.scopes).unwrap_or_default();
            scopes.sort();
            scopes.dedup();
            Ok(scopes)
        }
        Err(SourceError::ProviderUnreachable {
            status: Some(404), ..
        }) => Ok(Vec::new()),
        Err(err) => Err(err),
    }
}

fn check_declared_scopes(scopes: &[String]) -> Result<(), SourceError> {
    if scopes.is_empty() {
        return Ok(());
    }
    let mut missing = Vec::new();
    let has = |needed: &[&str]| {
        scopes
            .iter()
            .any(|s| needed.iter().any(|n| s.eq_ignore_ascii_case(n)))
    };
    if !has(&["org:read", "org:write", "org:admin"]) {
        missing.push(PERM_ORG_READ.to_owned());
    }
    if !has(&["project:read", "project:write", "project:admin"]) {
        missing.push(PERM_PROJECT_READ.to_owned());
    }
    let has_event_read = has(&["event:read", "event:write", "event:admin"]);
    let has_event_write = has(&["event:write", "event:admin"]);
    if !(has_event_read && has_event_write) {
        missing.push(PERM_ISSUE_EVENT_RW.to_owned());
    }
    if missing.is_empty() {
        return Ok(());
    }
    Err(SourceError::PermissionMissing {
        message: format!(
            "Sentry token is missing required permissions: {}",
            missing.join(", ")
        ),
        missing_permissions: missing,
    })
}

async fn probe_regional_project_access(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    region_host: &str,
    org_slug: &str,
) -> Result<(), SourceError> {
    let path = format!("/api/0/organizations/{org_slug}/projects/?per_page=1");
    let _ = source
        .http
        .get_json::<Vec<SentryProject>>(
            ctx,
            credential,
            region_host,
            &path,
            ErrorContext::Credential {
                required_permission: PERM_PROJECT_READ,
            },
        )
        .await?;
    Ok(())
}

fn format_org_display(name: &str, slug: &str) -> String {
    let clean_name = name.trim();
    if clean_name.is_empty() || clean_name.eq_ignore_ascii_case(slug) {
        slug.to_owned()
    } else {
        format!("{clean_name} ({slug})")
    }
}

fn default_inferred_scopes() -> Vec<String> {
    vec![
        "event:read".to_owned(),
        "event:write".to_owned(),
        "org:read".to_owned(),
        "project:read".to_owned(),
    ]
}
