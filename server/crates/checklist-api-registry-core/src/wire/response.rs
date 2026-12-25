use super::{
    address_ctx, addressed_error_json, bound_receipt, bulk_wire, decorate_receipt_wire,
    explained_receipt_response_with_reconciliation, is_bulk_receipt, projected_receipt_response,
    wire_receipt,
};
use crate::{BOUNDED_RAW_BYTES, RegistryCore, auth_status_code, no_store};
use axum::{
    http::{Extensions, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_api::base::mcp::reconciliation::{
    ReconciliationContext, is_lock_contention, store_receipt_refusal_response,
};
use checklist_api::base::receipt::{ReceiptFault, ReceiptKind};
use checklist_store_admission::Receipt;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::ReceiptAddress;
use serde_json::Value;

impl RegistryCore {
    pub fn receipt_response(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        waited: Option<bool>,
    ) -> Response {
        self.receipt_with_ctx(
            ext,
            receipt,
            admitted,
            (waited, None),
            (&ReconciliationContext::default(), None),
        )
    }

    pub fn receipt_with_ctx(
        &self,
        ext: &Extensions,
        receipt: Receipt,
        admitted: bool,
        (waited, waiting_reason): (Option<bool>, Option<&str>),
        (ctx, ar): (&ReconciliationContext<'_>, Option<Value>),
    ) -> Response {
        let (status, mut value) = wire_receipt(receipt, admitted, waited, waiting_reason);
        if !admitted || value.get("error").is_some() {
            decorate_receipt_wire(&mut value, ctx, ar);
        }
        let id = value["command_id"]
            .as_str()
            .expect("wire receipt command ID")
            .to_owned();
        let kind = ReceiptKind::of_receipt(&value);
        if is_bulk_receipt(&value) {
            return self.raw_receipt(ext, bulk_wire(value, BOUNDED_RAW_BYTES), (&id, kind));
        }
        if !bound_receipt(&mut value) {
            return explained_receipt_response_with_reconciliation(
                &id,
                ReceiptFault::TooLarge,
                kind,
                ctx,
            );
        }
        let mut response = (self.respond())(ext, &value);
        if !response.status().is_success() {
            return explained_receipt_response_with_reconciliation(
                &id,
                ReceiptFault::from_status(response.status()),
                kind,
                ctx,
            );
        }
        *response.status_mut() = status;
        no_store(&mut response);
        if status == StatusCode::ACCEPTED
            && response.status() == status
            && let Some(op_id) = value["operation_id"].as_str()
            && let Ok(location) = HeaderValue::from_str(&format!("/v1/operations/{op_id}"))
        {
            response.headers_mut().insert(header::LOCATION, location);
        }
        response
    }

    pub fn reject_receipt(
        &self,
        ext: &Extensions,
        error: AuthError,
        address: Option<&ReceiptAddress>,
        audience: Option<&str>,
    ) -> Response {
        let op = address
            .and_then(|a| a.operation_id)
            .map(|id| id.to_string());
        let ctx = address_ctx(address, op.as_deref(), audience);
        if let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = &error {
            return store_receipt_refusal_response(
                command_id,
                (cause.code(), cause.sqlstate()),
                &ctx,
            );
        }
        let sqlstate = match &error {
            AuthError::Store(e) => e.sqlstate(),
            _ => None,
        };
        let body = addressed_error_json(error.code(), sqlstate, &ctx);
        let mut res = self.json(ext, &body, auth_status_code(&error));
        if is_lock_contention(sqlstate) {
            res.headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        res
    }

    pub fn raw_receipt(&self, ext: &Extensions, raw: String, to: (&str, ReceiptKind)) -> Response {
        let response = self.raw(ext, raw);
        if response.status().is_success() {
            response
        } else {
            projected_receipt_response(to.0, response.status(), to.1)
        }
    }
}
