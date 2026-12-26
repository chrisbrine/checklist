//! Credential validation conformance checks (§1.6 #1).

use crate::conformance::{ConformanceFailure, ConformanceScenario, ensure};
use crate::error::{IntegrationReasonCode, IntegrationRefusalCode, SourceError};
use crate::source::{IssueSource, ResolvedCredential};

const CHECK: &str = "credential_validation";

pub(super) async fn check_credentials(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let account = source
        .validate_credential(&scenario.ctx, &scenario.valid_credential)
        .await
        .map_err(ConformanceFailure::wrap(CHECK, "valid credential failed"))?;
    ensure(
        !account.account_display.trim().is_empty() && account.missing_permissions.is_empty(),
        CHECK,
        "valid account missing display name or reported missing permissions",
    )?;
    for (cred, expected) in [
        (
            Some(&scenario.rejected_credential),
            IntegrationReasonCode::CredentialRejected,
        ),
        (
            Some(&scenario.expired_credential),
            IntegrationReasonCode::CredentialExpired,
        ),
        (
            scenario.approval_pending_credential.as_ref(),
            IntegrationReasonCode::ApprovalPending,
        ),
        (
            scenario.installation_missing_credential.as_ref(),
            IntegrationReasonCode::InstallationMissing,
        ),
    ] {
        if let Some(cred) = cred {
            expect_reason(source, scenario, cred, expected).await?;
        }
    }
    check_missing_permissions(source, scenario).await
}

async fn check_missing_permissions(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
) -> Result<(), ConformanceFailure> {
    let err = expect_reason(
        source,
        scenario,
        &scenario.missing_permissions_credential,
        IntegrationReasonCode::PermissionMissing,
    )
    .await?;
    let reported = err.missing_permissions();
    for expected in &scenario.expected_missing_permissions {
        ensure(
            reported.iter().any(|perm| perm == expected),
            CHECK,
            format!("missing permission '{expected}' not reported in {reported:?}"),
        )?;
    }
    Ok(())
}

async fn expect_reason(
    source: &dyn IssueSource,
    scenario: &ConformanceScenario,
    credential: &ResolvedCredential,
    expected: IntegrationReasonCode,
) -> Result<SourceError, ConformanceFailure> {
    let err = source
        .validate_credential(&scenario.ctx, credential)
        .await
        .err()
        .ok_or_else(|| ConformanceFailure::new(CHECK, format!("expected {expected}, got Ok")))?;
    let ok = err.reason_code() == Some(expected)
        && err.refusal_code()
            == Some(IntegrationRefusalCode::IntegrationCredentialValidationFailed)
        && expected.is_account_level();
    ensure(
        ok,
        CHECK,
        format!(
            "unexpected credential error for {expected}: reason={:?}, refusal={:?}",
            err.reason_code(),
            err.refusal_code()
        ),
    )?;
    Ok(err)
}
