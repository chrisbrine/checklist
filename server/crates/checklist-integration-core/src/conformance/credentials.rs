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
        .map_err(|err| ConformanceFailure::new(CHECK, format!("valid credential failed: {err}")))?;
    ensure(
        !account.account_display.trim().is_empty(),
        CHECK,
        "valid account display name is empty",
    )?;
    ensure(
        account.missing_permissions.is_empty(),
        CHECK,
        "valid credential reported missing permissions",
    )?;
    expect_reason(
        source,
        scenario,
        &scenario.rejected_credential,
        IntegrationReasonCode::CredentialRejected,
    )
    .await?;
    expect_reason(
        source,
        scenario,
        &scenario.expired_credential,
        IntegrationReasonCode::CredentialExpired,
    )
    .await?;
    check_missing_permissions(source, scenario).await?;
    if let Some(cred) = &scenario.approval_pending_credential {
        expect_reason(
            source,
            scenario,
            cred,
            IntegrationReasonCode::ApprovalPending,
        )
        .await?;
    }
    if let Some(cred) = &scenario.installation_missing_credential {
        expect_reason(
            source,
            scenario,
            cred,
            IntegrationReasonCode::InstallationMissing,
        )
        .await?;
    }
    Ok(())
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
    ensure(
        err.reason_code() == Some(expected),
        CHECK,
        format!(
            "expected reason_code {expected}, got {:?}",
            err.reason_code()
        ),
    )?;
    ensure(
        err.refusal_code() == Some(IntegrationRefusalCode::IntegrationCredentialValidationFailed),
        CHECK,
        format!(
            "expected credential validation refusal, got {:?}",
            err.refusal_code()
        ),
    )?;
    ensure(
        expected.is_account_level(),
        CHECK,
        format!("expected {expected} to be account-level"),
    )?;
    Ok(err)
}
