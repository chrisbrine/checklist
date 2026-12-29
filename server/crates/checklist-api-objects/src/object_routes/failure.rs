//! Object command refusals and their wire details.

use super::{Error, Failure, MAX_PENDING_BYTES};
use crate::base::{
    read_errors::{self, ReadSelector as BaseReadSelector},
    receipt::{ReceiptFault, ReceiptKind, receipt_details},
};
use axum::{http::StatusCode, response::Response};
use checklist_object_operations::reads::{Lease, Read, Representation};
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

    /// Explain a `RECEIPT_UNAVAILABLE` refusal that has no reason yet.
    pub fn explained(mut self) -> Self {
        read_errors::explain_attachment_receipt(&self.code, self.status, &mut self.details);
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

    /// Enrich an `attachment_read` refusal with the affected selector and a
    /// valid next step, without altering stored-receipt projection refusals or
    /// substituting preview bytes.
    pub(super) fn with_read_context(mut self, project: &str, selector: &ReadSelector<'_>) -> Self {
        read_errors::enrich_read_failure(&self.code, &mut self.details, project, &selector.base());
        self
    }
}

pub(super) struct ReadSelector<'a> {
    pub(super) attachment_id: &'a str,
    pub(super) representation: Representation,
    pub(super) object_version: Option<i64>,
    pub(super) expected_revision: Option<i64>,
    pub(super) offset: Option<u64>,
    pub(super) length: Option<u64>,
}

impl<'a> ReadSelector<'a> {
    pub(super) fn from_read(read: &'a Read) -> Self {
        Self {
            attachment_id: &read.attachment_id,
            representation: read.representation,
            object_version: read.object_version,
            expected_revision: read.expected_revision,
            offset: read.offset,
            length: read.length,
        }
    }

    fn base(&self) -> BaseReadSelector<'a> {
        BaseReadSelector {
            attachment_id: self.attachment_id,
            representation: representation_name(self.representation),
            object_version: self.object_version,
            expected_revision: self.expected_revision,
            offset: self.offset,
            length: self.length,
        }
    }
}

fn representation_name(representation: Representation) -> &'static str {
    match representation {
        Representation::Metadata => "metadata",
        Representation::Original => "original",
        Representation::Preview => "preview",
    }
}

pub(super) fn transfer_unavailable_details(project: &str, lease: &Lease, reason: &str) -> Value {
    let selector = BaseReadSelector {
        attachment_id: &lease.attachment.id,
        representation: representation_name(lease.representation),
        object_version: Some(lease.object_version),
        expected_revision: None,
        offset: Some(lease.offset),
        length: Some(lease.length),
    };
    read_errors::transfer_unavailable_details(project, &selector, reason)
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
            Error::Unauthorized | Error::CapabilityForbidden | Error::OwnerProofRefused => {
                StatusCode::FORBIDDEN
            }
            Error::NotFound => StatusCode::NOT_FOUND,
            Error::ResultExpired => StatusCode::GONE,
            Error::ResultTooLarge => StatusCode::PAYLOAD_TOO_LARGE,
            Error::Database(_)
            | Error::Migration(_)
            | Error::Fenced
            | Error::ContinuityUnproved => StatusCode::SERVICE_UNAVAILABLE,
            _ => StatusCode::CONFLICT,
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

#[cfg(test)]
mod read_enrichment_tests;
