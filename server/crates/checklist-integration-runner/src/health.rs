//! Account-vs-link failure classification and edge credential encoding
//! (`docs/external-integrations.md` §1.7, §2.1 #1–#2, §3.3 #5).

use std::collections::BTreeMap;

use checklist_integration_core::{ExternalScope, IntegrationReasonCode};
use checklist_integration_edge::{EdgeClientError, EdgeCredentialInput, encode_ciphertext_b64};
use checklist_store_integrations::{
    CheckRunState, ConnectionRecord, ConnectionState, CredentialStorage, IntegrationLinkRecord,
    IntegrationStore, LinkHealthState,
};

/// True when a check run is still active (`queued`, `waiting`, or `running`).
pub(crate) const fn is_active_run_state(state: CheckRunState) -> bool {
    matches!(
        state,
        CheckRunState::Queued | CheckRunState::Waiting | CheckRunState::Running
    )
}

/// Classified edge failure carrying the structured §1.7 reason code and any missing permissions.
#[derive(Clone, Debug, Eq, PartialEq)]
pub(crate) struct ClassifiedFailure {
    pub(crate) reason_code: IntegrationReasonCode,
    pub(crate) missing_permissions: Vec<String>,
}

/// Map an `EdgeClientError` to its structured §1.7 `IntegrationReasonCode`.
pub fn classify_edge_error(err: &EdgeClientError) -> IntegrationReasonCode {
    classify_edge_failure(err).reason_code
}

pub(crate) fn classify_edge_failure(err: &EdgeClientError) -> ClassifiedFailure {
    match err {
        EdgeClientError::EdgeRefused {
            status,
            reason_code,
            missing_permissions,
            ..
        } => {
            let reason = reason_code.unwrap_or_else(|| fallback_reason_for_status(*status));
            ClassifiedFailure {
                reason_code: reason,
                missing_permissions: missing_permissions.clone(),
            }
        }
        EdgeClientError::InvalidConfig(_)
        | EdgeClientError::TransportUnavailable
        | EdgeClientError::ResponseTooLarge
        | EdgeClientError::InvalidResponse => ClassifiedFailure {
            reason_code: IntegrationReasonCode::ProviderUnreachable,
            missing_permissions: Vec::new(),
        },
    }
}

const fn fallback_reason_for_status(status: u16) -> IntegrationReasonCode {
    match status {
        401 => IntegrationReasonCode::CredentialRejected,
        404 => IntegrationReasonCode::ScopeNotFound,
        429 => IntegrationReasonCode::RateLimited,
        _ => IntegrationReasonCode::ProviderUnreachable,
    }
}

/// Persist account-level vs per-link health strictly according to §2.1 #1–#2:
/// - Account-level failures (`credential_rejected`, `credential_expired`, `permission_missing`,
///   `approval_pending`, `installation_missing`, `vault_unavailable`) mark ONLY
///   `integration_connections.state = 'needs_attention'`.
/// - Scope/link/transient failures (`scope_not_found`, `rate_limited`, `provider_unreachable`)
///   mark ONLY `integration_links.health_state = 'needs_attention'`, leaving the connection active.
pub(crate) async fn apply_link_failure_health(
    store: &IntegrationStore,
    link: &IntegrationLinkRecord,
    failure: &ClassifiedFailure,
) {
    if failure.reason_code.is_account_level() {
        mark_connection_attention(store, &link.connection_id, failure).await;
    } else {
        mark_link_attention(store, &link.id, failure.reason_code).await;
    }
}

async fn mark_connection_attention(
    store: &IntegrationStore,
    connection_id: &str,
    failure: &ClassifiedFailure,
) {
    let result = store
        .set_connection_health(
            connection_id,
            ConnectionState::NeedsAttention,
            Some(failure.reason_code),
            &failure.missing_permissions,
        )
        .await;
    if let Err(err) = result {
        tracing::warn!(
            connection_id = %connection_id,
            reason = failure.reason_code.as_str(),
            code = err.code(),
            "failed to persist account needs_attention state"
        );
    }
}

async fn mark_link_attention(
    store: &IntegrationStore,
    link_id: &str,
    reason: IntegrationReasonCode,
) {
    let result = store
        .set_link_health(link_id, LinkHealthState::NeedsAttention, Some(reason))
        .await;
    if let Err(err) = result {
        tracing::warn!(
            link_id = %link_id,
            reason = reason.as_str(),
            code = err.code(),
            "failed to persist link needs_attention state"
        );
    }
}

/// Project an `IntegrationLinkRecord` into the provider-neutral `ExternalScope` descriptor.
pub(crate) fn link_to_scope(link: &IntegrationLinkRecord) -> ExternalScope {
    let metadata = BTreeMap::new();
    ExternalScope {
        host: link.host.clone(),
        visibility: link.visibility,
        display_name: link.scope_display.clone(),
        canonical_id: link.external_scope.clone(),
        metadata,
    }
}

/// Encode a stored connection credential into the typed edge bridge input.
pub(crate) fn build_edge_credential(
    conn: &ConnectionRecord,
    storage: CredentialStorage,
) -> EdgeCredentialInput {
    match storage {
        CredentialStorage::Ciphertext {
            ciphertext,
            key_version,
        } => EdgeCredentialInput::Ciphertext {
            connection_id: conn.id.clone(),
            credential_kind: conn.credential_kind,
            ciphertext_b64: encode_ciphertext_b64(&ciphertext),
            key_version,
            host: conn.host.clone(),
            account_hint: Some(conn.account_display.clone()),
            expires_at: conn.expires_at,
        },
        CredentialStorage::VaultSecret { vault_secret_name } => {
            EdgeCredentialInput::VaultReference {
                vault_secret_name,
                host: conn.host.clone(),
                account_hint: Some(conn.account_display.clone()),
            }
        }
    }
}
