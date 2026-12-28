use crate::{
    Error,
    mcp::{tool_error, unknown_outcome},
};
use checklist_domain::{
    evidence_wire::{self, AssetWireError},
    source_capture::{SourceLimitDetails, extract_limit_details},
};
use reqwest::StatusCode;
use serde_json::{Value, json};
use std::io;
use uuid::Uuid;

pub const RESTART_REQUIRED: &str = "SOURCE_CAPTURE_RESTART_REQUIRED";

pub enum CaptureFailure {
    Refused(String),
    RefusedDetailed {
        code: String,
        message: String,
        details: Value,
    },
    ReservationReceiptUnavailable(Uuid, Value),
    PutRefused(&'static str, StatusCode),
    InFlight(Uuid),
    Upstream(Error),
}

impl From<Error> for CaptureFailure {
    fn from(error: Error) -> Self {
        Self::Upstream(error)
    }
}

impl From<AssetWireError> for CaptureFailure {
    fn from(error: AssetWireError) -> Self {
        match error {
            AssetWireError::Code(code) => refusal(code),
            AssetWireError::Detailed {
                code,
                message,
                details,
            } => refusal_with_details(code, message, details),
        }
    }
}

/// An `INVALID_INPUT` refusal that names the argument and what it takes.
pub fn invalid_field(field: &str, expected: &str) -> CaptureFailure {
    evidence_wire::invalid_field(field, expected).into()
}

pub fn refusal(code: &str) -> CaptureFailure {
    CaptureFailure::Refused(code.into())
}

fn refusal_with_details(code: &str, message: impl Into<String>, details: Value) -> CaptureFailure {
    CaptureFailure::RefusedDetailed { code: code.into(), message: message.into(), details }
}

pub fn limit_exceeded(details: SourceLimitDetails) -> CaptureFailure {
    refusal_with_details("SOURCE_LIMIT_EXCEEDED", details.message(), details.to_json())
}

pub(super) fn check_source_attempt(
    ticket: &Value,
    attempt_id: &str,
    project_id: &str,
    workspace_id: &str,
) -> Result<(), CaptureFailure> {
    let Some(attempt) = ticket.get("source_attempt") else {
        // Older servers before Wave 5 do not project `source_attempt` on GET ticket;
        // fall through to the server's upload-scope and registration checks.
        return Ok(());
    };
    let (reason, message, extra) = if attempt.is_null() {
        (
            "attempt_not_eligible",
            "Source attestation refused: active attempt is not an eligible implementation attempt with an active workspace grant.",
            json!({"attempt_id": attempt_id}),
        )
    } else if attempt["id"] != attempt_id {
        (
            "attempt_id_mismatch",
            "Source attestation refused: active source attempt does not match the requested attempt_id.",
            json!({"expected_attempt_id": attempt_id}),
        )
    } else if attempt["project_id"] != project_id {
        (
            "project_mismatch",
            "Source attestation refused: attempt project does not match the requested project_id.",
            json!({}),
        )
    } else if attempt["workspace_project_id"] != project_id {
        (
            "workspace_project_mismatch",
            "Source attestation refused: bound workspace belongs to a different project than the ticket.",
            json!({}),
        )
    } else if attempt["workspace_id"] != workspace_id {
        (
            "workspace_mismatch",
            "Source attestation refused: attempt workspace does not match the caller's bound workspace.",
            json!({"caller_workspace_id": workspace_id}),
        )
    } else {
        return Ok(());
    };
    Err(attestation_refused(reason, message, extra))
}

fn attestation_refused(reason: &str, message: &str, extra: Value) -> CaptureFailure {
    let mut details = json!({"reason": reason});
    if let (Some(target), Some(fields)) = (details.as_object_mut(), extra.as_object()) {
        target.extend(fields.iter().map(|(k, v)| (k.clone(), v.clone())));
    }
    refusal_with_details("SOURCE_ATTESTATION_REFUSED", message, details)
}

/// The codes of a channel whose provider thread or workspace could not be proved again.
pub(crate) fn lost_binding(code: &str) -> bool {
    "CODEX_WORKSPACE_MISMATCH CODEX_ROLLOUT_MISSING CODEX_ROLLOUT_UNPROVEN AMBIGUOUS_SESSION TRANSCRIPT_LIMIT UNKNOWN_PROCESS"
        .split(' ')
        .any(|known| known == code)
}

pub fn sign_refusal(error: io::Error) -> CaptureFailure {
    let (reason, message) = match error.to_string().as_str() {
        "SOURCE_SIGNER_ROTATING" => (
            "machine_credential_rotation_in_flight",
            "Source attestation refused: machine credential rotation is in progress; retry the capture.",
        ),
        "SOURCE_SIGNER_CREDENTIALS_MISSING" => (
            "machine_credentials_missing",
            "Source attestation refused: container host machine credentials are incomplete.",
        ),
        code if lost_binding(code) => (
            "provider_thread_binding_changed",
            "Source attestation refused: provider thread or workspace binding could not be re-verified.",
        ),
        "FILE_ACCESS_REQUIRED" => (
            "signing_unavailable",
            "Source attestation refused: source signing is unavailable for this channel.",
        ),
        _ => (
            "attestation_signing_failed",
            "Source attestation refused: broker could not sign the source capture registration.",
        ),
    };
    attestation_refused(reason, message, json!({}))
}

pub fn failure_reply(id: Value, failure: CaptureFailure) -> Value {
    match failure {
        CaptureFailure::ReservationReceiptUnavailable(reservation, receipt) => {
            crate::mcp::tool_error_details(
                id,
                "RECEIPT_UNAVAILABLE",
                &format!("The upload reservation receipt is unavailable for {reservation}."),
                json!({"reservation_receipt":receipt}),
                None,
            )
        }
        CaptureFailure::RefusedDetailed {
            code,
            message,
            details,
        } => crate::mcp::tool_error_details(id, &code, &message, details, None),
        CaptureFailure::Refused(code) => {
            tool_error(id, &code, default_refusal_message(&code), None)
        }
        CaptureFailure::PutRefused(code, status) => {
            let status = status.as_u16();
            let message = format!("{code}. The object transfer returned HTTP {status}.");
            let mut reply = tool_error(id, code, &message, None);
            reply["result"]["structuredContent"]["error"]["http_status"] = json!(status);
            reply
        }
        CaptureFailure::InFlight(command) => tool_error(
            id,
            crate::transfer_commit::IN_FLIGHT,
            "The object transfer is still active. Replay this command ID with the original source selection.",
            Some(command),
        ),
        CaptureFailure::Upstream(Error::Unknown(command)) => unknown_outcome(id, command),
        CaptureFailure::Upstream(Error::Http(StatusCode::UNAUTHORIZED | StatusCode::FORBIDDEN)) => {
            tool_error(id, "NOT_AUTHORIZED", "NOT_AUTHORIZED", None)
        }
        CaptureFailure::Upstream(_) => {
            tool_error(id, "CHECKLIST_UNAVAILABLE", "CHECKLIST_UNAVAILABLE", None)
        }
    }
}

pub fn stage_failure(error: io::Error) -> CaptureFailure {
    if let Some(details) = extract_limit_details(&error) {
        return limit_exceeded(details.clone());
    }
    let code = error.to_string();
    match code.as_str() {
        "SOURCE_ADDITIONAL_FILE_REQUIRED" => refusal_with_details(
            "INVALID_INPUT",
            "Use existing individual workspace-relative files for additional_paths. Check for missing files, folders or unsupported entries.",
            json!({"field":"additional_paths","expected":"existing individual files under the workspace root"}),
        ),
        "SOURCE_SCOPE_PATH_NOT_FOUND" => refusal_with_details(
            "INVALID_INPUT",
            "Use existing tracked, deleted-tracked, or nonignored untracked files or directories for include_paths.",
            json!({"field":"include_paths","expected":"existing tracked, deleted-tracked, or nonignored untracked files or directories under the workspace root"}),
        ),
        _ => refusal(if short_code(&code) { &code } else { "SOURCE_CAPTURE_FAILED" }),
    }
}

pub fn receipt_failure(reply: &Value, fallback: &str) -> CaptureFailure {
    let error = &reply["error"];
    let Some(code) = error["code"]
        .as_str()
        .filter(|code| !code.is_empty() && short_code(code))
    else {
        return refusal(fallback);
    };
    let details = error
        .get("details")
        .and_then(Value::as_object)
        .filter(|map| !map.is_empty())
        .cloned();
    let message = error["message"]
        .as_str()
        .filter(|text| !text.is_empty() && *text != code);
    if details.is_some() || message.is_some() {
        return refusal_with_details(
            code,
            message.unwrap_or_else(|| default_refusal_message(code)),
            details.map(Value::Object).unwrap_or_else(|| json!({})),
        );
    }
    refusal(code)
}

fn default_refusal_message(code: &str) -> &str {
    match code {
        "ICON_DIMENSIONS" => "Choose an image with 1 to 4,096 pixels per edge.",
        "ICON_ANIMATED" => "Choose a still image.",
        "ICON_FORMAT_UNSUPPORTED" => "Choose a PNG, JPEG or WebP image.",
        "ICON_INVALID_IMAGE" => "The image is incomplete or cannot be decoded.",
        RESTART_REQUIRED => {
            "The server refused the source proof. Run a fresh capture without the old command ID."
        }
        _ => code,
    }
}

fn short_code(code: &str) -> bool {
    let valid = |byte: u8| byte.is_ascii_uppercase() || byte == b'_';
    code.len() <= 64 && code.bytes().all(valid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sign_refusals_map_each_safe_reason() {
        for (input, expected) in [
            (
                "SOURCE_SIGNER_ROTATING",
                "machine_credential_rotation_in_flight",
            ),
            (
                "SOURCE_SIGNER_CREDENTIALS_MISSING",
                "machine_credentials_missing",
            ),
            (
                "CODEX_WORKSPACE_MISMATCH",
                "provider_thread_binding_changed",
            ),
            ("CODEX_ROLLOUT_UNPROVEN", "provider_thread_binding_changed"),
            ("TRANSCRIPT_LIMIT", "provider_thread_binding_changed"),
            ("FILE_ACCESS_REQUIRED", "signing_unavailable"),
            ("unexpected-io-error", "attestation_signing_failed"),
        ] {
            let reply = failure_reply(json!(1), sign_refusal(io::Error::other(input)));
            let error = &reply["result"]["structuredContent"]["error"];
            assert_eq!(error["code"], "SOURCE_ATTESTATION_REFUSED");
            assert_eq!(error["details"]["reason"], expected);
        }
    }

    #[test]
    fn receipt_failure_preserves_valid_details_and_discards_untrusted_fallback() {
        let valid = failure_reply(
            json!(1),
            receipt_failure(
                &json!({"error":{"code":"SOURCE_ATTESTATION_REFUSED","message":"Proof expired","details":{"reason":"proof_expired"}}}),
                "SOURCE_REGISTRATION_REFUSED",
            ),
        );
        let error = &valid["result"]["structuredContent"]["error"];
        assert_eq!(error["message"], "Proof expired");
        assert_eq!(error["details"]["reason"], "proof_expired");

        let friendly = failure_reply(
            json!(2),
            receipt_failure(
                &json!({"error":{"code":"ICON_DIMENSIONS","message":"ICON_DIMENSIONS","details":{"width":5000}}}),
                "SOURCE_REGISTRATION_REFUSED",
            ),
        );
        let error = &friendly["result"]["structuredContent"]["error"];
        assert_eq!(
            error["message"],
            "Choose an image with 1 to 4,096 pixels per edge."
        );
        assert_eq!(error["details"]["width"], 5000);

        let untrusted = failure_reply(
            json!(3),
            receipt_failure(
                &json!({"error":{"code":"bad code","message":"spoofed","details":{"leak":true}}}),
                "SOURCE_REGISTRATION_REFUSED",
            ),
        );
        let error = &untrusted["result"]["structuredContent"]["error"];
        assert_eq!(error["code"], "SOURCE_REGISTRATION_REFUSED");
        assert_eq!(error["message"], "SOURCE_REGISTRATION_REFUSED");
        assert_eq!(error["details"], json!({}));
    }
}
