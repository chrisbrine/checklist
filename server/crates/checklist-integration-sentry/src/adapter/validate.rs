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
            message: "Sentry access token has expired".to_owned(),
        });
    }
    let scopes = fetch_granted_scopes(source, ctx, credential).await?;
    check_declared_scopes(&scopes)?;
    verify_access(source, ctx, credential, scopes.is_empty()).await?;
    let granted_scopes = if scopes.is_empty() {
        default_inferred_scopes()
    } else {
        scopes
    };
    Ok(ValidatedAccount {
        account_display: "Sentry account".into(),
        host: SENTRY_DEFAULT_HOST.to_owned(),
        resolved_api_host: None,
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
    match source
        .http
        .get_json::<SentryAuthIndex>(
            ctx,
            credential,
            SENTRY_DEFAULT_HOST,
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

// Continue past local denials while preserving errors from the control plane.
// Bound both the control-plane walk and the number of regional probes.
async fn verify_access(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    probe_projects: bool,
) -> Result<(), SourceError> {
    let mut cursor = None;
    let mut missing = PERM_ORG_READ;
    for _ in 0..32 {
        let page =
            super::organizations::page(source, ctx, credential, cursor.as_deref(), 2).await?;
        if !page.scopes.is_empty() {
            missing = PERM_PROJECT_READ;
        }
        if (!probe_projects && !page.scopes.is_empty())
            || can_read_projects(source, ctx, credential, page.scopes).await?
        {
            return Ok(());
        }
        cursor = page.next_cursor;
        if cursor.is_none() {
            return Err(SourceError::PermissionMissing {
                missing_permissions: vec![missing.into()],
                message: "Sentry token cannot read any organization projects".into(),
            });
        }
    }
    Err(super::organizations::invalid_cursor())
}

async fn can_read_projects(
    source: &SentryIssueSource,
    ctx: &EdgeRequestContext,
    credential: &ResolvedCredential,
    orgs: Vec<checklist_integration_core::ExternalScope>,
) -> Result<bool, SourceError> {
    for org in orgs {
        match probe_regional_project_access(source, ctx, credential, &org.host, &org.canonical_id)
            .await
        {
            Ok(()) => return Ok(true),
            Err(SourceError::ScopeNotFound { .. }) => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(false)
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
            ErrorContext::Scope { scope: org_slug },
        )
        .await?;
    Ok(())
}

fn default_inferred_scopes() -> Vec<String> {
    vec![
        "event:read".to_owned(),
        "event:write".to_owned(),
        "org:read".to_owned(),
        "project:read".to_owned(),
    ]
}
