//! Sanitized HTTP status, wire code, reason code and message mappings for `EdgeError`.

use checklist_integration_core::{IntegrationRefusalCode as R, SourceError as S};

use crate::error::EdgeError as E;

pub(crate) struct EdgeErrorMeta {
    pub(crate) status: u16,
    pub(crate) wire_code: &'static str,
    pub(crate) log_reason: &'static str,
    pub(crate) message: &'static str,
}

type RawMeta = (u16, &'static str, &'static str, &'static str);

pub(crate) fn edge_meta(err: &E) -> EdgeErrorMeta {
    let (status, wire_code, log_reason, message) = edge_raw(err);
    EdgeErrorMeta {
        status,
        wire_code,
        log_reason,
        message,
    }
}

fn edge_raw(err: &E) -> RawMeta {
    if let Some(hit) = auth_cred_raw(err) {
        return hit;
    }
    match err {
        E::HandleCapacityExceeded => (
            429,
            "EDGE_CAPACITY_EXCEEDED",
            "handle_capacity_exceeded",
            "staging full",
        ),
        E::Refusal(c) => (c.http_status(), c.as_str(), c.as_str(), refusal_msg(*c)),
        E::Source(src) => src_raw(src),
        E::AttachmentUploadFailed(s) => (
            502,
            "ATTACHMENT_UPLOAD_FAILED",
            "attachment_upload_failed",
            s,
        ),
        E::AppFlowUnsupported => (
            400,
            R::IntegrationActionUnsupported.as_str(),
            "app_flow_unsupported",
            "app-flow unsupported",
        ),
        E::AppFlowFailed(s) => (502, "APP_FLOW_EXCHANGE_FAILED", "app_flow_failed", s),
        E::Internal(s) => (500, "EDGE_INTERNAL_ERROR", "internal_error", s),
        _ => (
            500,
            "EDGE_INTERNAL_ERROR",
            "internal_error",
            "internal edge error",
        ),
    }
}

fn auth_cred_raw(err: &E) -> Option<RawMeta> {
    Some(match err {
        E::AuthMissing => (
            401,
            "EDGE_AUTH_REQUIRED",
            "auth_missing",
            "edge auth required",
        ),
        E::AuthInvalid => (
            403,
            "EDGE_AUTH_INVALID",
            "auth_invalid",
            "edge auth refused",
        ),
        E::BadRequest(s) => (400, "INVALID_INPUT", "invalid_input", s),
        E::CredentialHandleInvalid => (
            400,
            R::IntegrationCredentialHandleInvalid.as_str(),
            "credential_handle_invalid",
            "handle invalid",
        ),
        E::CredentialDecryptFailed => (
            422,
            R::IntegrationCredentialValidationFailed.as_str(),
            "credential_decrypt_failed",
            "decrypt failed",
        ),
        E::CredentialEncryptFailed => (
            500,
            "EDGE_INTERNAL_ERROR",
            "credential_encrypt_failed",
            "encrypt failed",
        ),
        _ => return None,
    })
}

fn src_raw(err: &S) -> RawMeta {
    let (s, c, msg) = src_tuple(err);
    let status = err.refusal_code().map_or(s, R::http_status);
    let wire_code = err.refusal_code().map_or(c, R::as_str);
    let reason = err
        .reason_code()
        .map(|r| r.as_str())
        .or_else(|| err.refusal_code().map(R::as_str))
        .unwrap_or("invalid_input");
    (status, wire_code, reason, msg)
}

const fn src_tuple(err: &S) -> (u16, &'static str, &'static str) {
    if let Some(hit) = src_cred_tuple(err) {
        return hit;
    }
    match err {
        S::ScopeNotFound { .. } => (404, "SCOPE_NOT_FOUND", "external scope not found"),
        S::RateLimited { .. } => (429, "RATE_LIMITED", "provider rate limited request"),
        S::ProviderUnreachable { .. } => (503, "PROVIDER_UNREACHABLE", "provider unreachable"),
        S::ItemDeletedOrTransferred { .. } => (404, "ITEM_DELETED_OR_TRANSFERRED", "item gone"),
        S::AttachmentAccessDenied { .. } => (403, "ATTACHMENT_ACCESS_DENIED", "attachment denied"),
        S::AttachmentTooLarge { .. } => (413, "ATTACHMENT_TOO_LARGE", "attachment too large"),
        S::AttachmentHostDisallowed { .. } => (403, "ATTACHMENT_HOST_DISALLOWED", "host blocked"),
        S::ActionUnsupported(_) => (400, "INVALID_INPUT", "action unsupported by provider"),
        S::WebhookSignatureInvalid => (400, "INVALID_INPUT", "invalid webhook signature"),
        _ => (400, "INVALID_INPUT", "invalid provider input"),
    }
}

const fn src_cred_tuple(err: &S) -> Option<(u16, &'static str, &'static str)> {
    Some(match err {
        S::CredentialRejected { .. } => (400, "INVALID_INPUT", "provider rejected credential"),
        S::CredentialExpired { .. } => (400, "INVALID_INPUT", "provider credential expired"),
        S::PermissionMissing { .. } => (400, "INVALID_INPUT", "missing provider permissions"),
        S::ApprovalPending { .. } => (400, "INVALID_INPUT", "credential approval pending"),
        S::InstallationMissing { .. } => (400, "INVALID_INPUT", "app installation missing"),
        S::VaultUnavailable { .. } => (503, "VAULT_UNAVAILABLE", "vault secret unavailable"),
        _ => return None,
    })
}

const fn refusal_msg(code: R) -> &'static str {
    match code {
        R::IntegrationProviderUnknown => "unknown integration provider",
        R::IntegrationProviderDisabled => "integration provider disabled",
        R::IntegrationCredentialInMcpArg => "raw credential refused",
        R::IntegrationCredentialHandleInvalid => "credential handle invalid",
        R::IntegrationCredentialValidationFailed => "credential validation failed",
        R::IntegrationActionUnsupported => "integration action unsupported",
        R::IntegrationEdgeUnavailable => "integration edge unavailable",
        _ => "integration request refused",
    }
}
