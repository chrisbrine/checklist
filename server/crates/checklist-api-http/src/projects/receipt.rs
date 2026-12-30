//! Thin wrapper delegating project/ticket receipt projection to shared `command_http`.

pub(super) use crate::base::command_http::Reply;
use axum::response::Response;
use checklist_store_admission::Receipt;
use checklist_store_core::AuthError;

#[cfg(test)]
use axum::http::{Extensions, StatusCode};
#[cfg(test)]
use checklist_store_admission::{Operation, ReceiptBody, ReceiptOutcome, Terminal};
#[cfg(test)]
use checklist_store_core::Error;
#[cfg(test)]
use serde_json::json;

#[cfg(test)]
use crate::base::receipt::ReceiptKind;

pub(super) fn project_receipt(
    reply: &Reply<'_>,
    receipt: Receipt,
    admission: bool,
) -> Result<Response, AuthError> {
    reply.project_receipt(receipt, admission, None)
}

pub(super) fn rule_status(code: &str) -> axum::http::StatusCode {
    checklist_api_base::headers::rule_status_code(code)
}

#[cfg(test)]
mod tests;
