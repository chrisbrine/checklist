//! Object command refusals and their wire details.

use super::{Error, Failure, MAX_PENDING_BYTES};
use crate::base::receipt::{ReceiptFault, ReceiptKind, explain_details, receipt_details};
use axum::{http::StatusCode, response::Response};
use checklist_store_core::AuthError;
use serde_json::{Value, json};

#[derive(Debug)]
pub struct AttachmentCommandFailure {
    pub status: StatusCode,
    pub code: String,
    pub details: Value,
    pub command: Option<(String, &'static str)>,
}

impl Failure {
    pub(super) fn new(status: StatusCode, code: impl Into<String>) -> Self {
        Self {
            status,
            code: code.into(),
            details: json!({}),
            command: None,
        }
    }

    pub(super) fn invalid() -> Self {
        Self::new(StatusCode::BAD_REQUEST, "INVALID_INPUT")
    }

    pub(super) fn with_command(mut self, id: String, outcome: &'static str) -> Self {
        self.command = Some((id, outcome));
        self
    }

    /// Explain a `RECEIPT_UNAVAILABLE` refusal that has no reason yet. Its
    /// other details, such as attachment_read's `replayable`, `receipt_stored`,
    /// `cause` and `read_hold_id`, stay. A failed live projection (a fresh
    /// transfer signature) is temporary exactly when its status is 503, 429,
    /// 408 or 504, so `retryable` equals attachment_read's `replayable`.
    pub fn explained(mut self) -> Self {
        if self.code == "RECEIPT_UNAVAILABLE" && self.details.get("reason").is_none() {
            let fault = match ReceiptFault::from_status(self.status) {
                ReceiptFault::Busy => ReceiptFault::ReadFailed,
                fault => fault,
            };
            explain_details(&mut self.details, fault, ReceiptKind::Attachment);
        }
        self
    }

    /// The bounded, explained HTTP refusal for an unavailable receipt of a
    /// known command; any other failure is returned unchanged.
    pub(super) fn receipt_response(self) -> Result<Response, Self> {
        let fault = self.explained();
        match &fault.command {
            Some((id, _)) if fault.code == "RECEIPT_UNAVAILABLE" => {
                Ok(crate::base::receipt_refusal_response(id, fault.details))
            }
            _ => Err(fault),
        }
    }
}

impl From<Error> for Failure {
    fn from(error: Error) -> Self {
        let mut fault = Self::new(object_status(&error), error.code());
        fault.details = match error {
            Error::TooLarge { size, limit } => json!({ "size_bytes": size, "limit_bytes": limit }),
            Error::UploadQuota(pending, bytes, requested) => json!({
                "pending_uploads": pending, "pending_bytes": bytes,
                "limit_bytes": MAX_PENDING_BYTES, "requested_bytes": requested
            }),
            Error::OriginalUnavailable(availability) => json!({ "availability": availability }),
            _ => fault.details,
        };
        fault
    }
}

fn object_status(error: &Error) -> StatusCode {
    match error {
        Error::InvalidInput => StatusCode::BAD_REQUEST,
        Error::Forbidden | Error::ReferenceRequired => StatusCode::FORBIDDEN,
        Error::Missing => StatusCode::NOT_FOUND,
        Error::Unavailable | Error::OriginalUnavailable(_) => StatusCode::GONE,
        Error::TooLarge { .. } => StatusCode::PAYLOAD_TOO_LARGE,
        Error::Conflict => StatusCode::PRECONDITION_FAILED,
        Error::Rule("OBJECT_WORK_BUSY") => StatusCode::SERVICE_UNAVAILABLE,
        Error::Rule("HUMAN_CHANNEL_REQUIRED") => StatusCode::FORBIDDEN,
        Error::Rule(_)
        | Error::InFlight
        | Error::SourceChanged
        | Error::AdmissionRequired
        | Error::UploadQuota(..) => StatusCode::CONFLICT,
        Error::Store(_) | Error::Backend(_) => StatusCode::SERVICE_UNAVAILABLE,
    }
}

impl From<checklist_store_core::Error> for Failure {
    fn from(error: checklist_store_core::Error) -> Self {
        use checklist_store_core::Error;
        if matches!(error, Error::LeaseLost) {
            return Self::new(StatusCode::CONFLICT, "OBJECT_TRANSFER_IN_FLIGHT");
        }
        if let Error::ReceiptUnavailable { command_id, cause } = error {
            let mut fault = Self::new(StatusCode::CONFLICT, "RECEIPT_UNAVAILABLE");
            let cause = ReceiptFault::from_cause(cause.code(), cause.sqlstate());
            fault.details = receipt_details(cause, ReceiptKind::Attachment);
            return fault.with_command(command_id, "unknown");
        }
        let status = match error {
            Error::InvalidInput => StatusCode::BAD_REQUEST,
            Error::Unauthorized | Error::OwnerProofRefused => StatusCode::FORBIDDEN,
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::ResultExpired => StatusCode::GONE,
            Error::Conflict | Error::IdempotencyConflict | Error::AdmissionRequired => {
                StatusCode::CONFLICT
            }
            _ => StatusCode::SERVICE_UNAVAILABLE,
        };
        Self::new(status, error.code())
    }
}

impl From<AuthError> for Failure {
    fn from(error: AuthError) -> Self {
        match error {
            AuthError::Unauthenticated => Self::new(StatusCode::UNAUTHORIZED, "UNAUTHENTICATED"),
            AuthError::Store(error) => error.into(),
        }
    }
}

#[cfg(test)]
mod tests;
