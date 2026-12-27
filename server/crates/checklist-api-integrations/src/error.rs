//! Sanitized HTTP and MCP error mapping for `checklist-api-integrations` (§1.7, §8.4).

use axum::Json;
use axum::http::{Extensions, HeaderValue, StatusCode as S, header};
use axum::response::{IntoResponse, Response};
use checklist_api_base::ProjectResponse;
use checklist_integration_core::{IntegrationReasonCode as Rc, IntegrationRefusalCode as R};
use checklist_integration_edge::EdgeClientError as Ece;
use checklist_store_core::{AuthError, Error as StoreError};
use checklist_store_integrations::IntegrationStoreError as Ise;
use checklist_store_projects::Fault;
use serde_json::{Value, json};
use time::format_description::well_known::Rfc3339;

pub(crate) type ApiRes<T = Value> = Result<T, ApiError>;

#[derive(Clone, Debug, PartialEq)]
pub struct ApiError {
    pub status: S,
    pub code: String,
    pub message: String,
    pub details: Value,
    pub retry_after_secs: Option<u64>,
}

fn plain(st: S, c: &str, m: &str) -> ApiError {
    ApiError::new(st, c, m, json!({}))
}
pub(crate) fn bad(f: &str, m: impl Into<String>) -> ApiError {
    ApiError::invalid_input(Some(f), m)
}
pub(crate) fn bad_req(m: impl Into<String>) -> ApiError {
    ApiError::invalid_input(None, m)
}
pub(crate) fn conflict(m: impl Into<String>, d: Value) -> ApiError {
    ApiError::new(S::CONFLICT, "CONFLICT", m, d)
}
pub(crate) fn bad_edge_reply() -> ApiError {
    plain(S::BAD_GATEWAY, "INTEGRATION_EDGE_UNAVAILABLE", "bad reply")
}
fn has_code(list: &str, code: &str) -> bool {
    list.split_ascii_whitespace().any(|c| c == code)
}

impl ApiError {
    pub fn new(status: S, code: impl Into<String>, m: impl Into<String>, d: Value) -> Self {
        Self {
            status,
            code: code.into(),
            message: m.into(),
            details: d,
            retry_after_secs: None,
        }
    }
    pub fn refusal(c: R, m: impl Into<String>, d: Value) -> Self {
        let st = S::from_u16(c.http_status()).unwrap_or(S::CONFLICT);
        Self::new(st, c.as_str(), m, d)
    }
    pub fn invalid_input(f: Option<&str>, m: impl Into<String>) -> Self {
        let d = f.map_or_else(|| json!({}), |k| json!({ "field": k }));
        Self::new(S::BAD_REQUEST, "INVALID_INPUT", m, d)
    }
    pub fn browser_forbidden() -> Self {
        let d = json!({ "reason": "browser_route_forbidden" });
        Self::new(S::FORBIDDEN, "FORBIDDEN", "browser tokens forbidden", d)
    }
    pub fn forbidden(m: impl Into<String>) -> Self {
        Self::new(S::FORBIDDEN, "FORBIDDEN", m, json!({}))
    }
    pub fn not_found(f: &str) -> Self {
        let d = json!({ "field": f });
        Self::new(S::NOT_FOUND, "NOT_FOUND", "not found", d)
    }
    pub fn revision_conflict(cur: i64) -> Self {
        let d = json!({ "current_revision": cur });
        Self::new(S::PRECONDITION_FAILED, "REVISION_CONFLICT", "mismatch", d)
    }
    pub fn validation_failed(r: Option<Rc>, missing: Vec<String>, m: impl Into<String>) -> Self {
        let mut d = json!({});
        if let Some(rc) = r {
            d["reason_code"] = json!(rc.as_str());
        }
        if !missing.is_empty() {
            d["missing_permissions"] = json!(missing);
        }
        Self::refusal(R::IntegrationCredentialValidationFailed, m, d)
    }
    pub fn to_error_json(&self) -> Value {
        json!({ "error": { "code": self.code, "message": self.message, "details": self.details } })
    }
    pub fn into_http_response_with(
        self,
        r: Option<ProjectResponse>,
        e: Option<&Extensions>,
    ) -> Response {
        let body = self.to_error_json();
        self.finish_response(body, r, e)
    }
    pub fn into_command_response_with(
        self,
        command_id: Option<&str>,
        r: Option<ProjectResponse>,
        e: Option<&Extensions>,
    ) -> Response {
        let Some(cid) = command_id else {
            return self.into_http_response_with(r, e);
        };
        const UNCERTAIN: &str = "STORE_UNAVAILABLE STORE_FENCED STORE_CONTINUITY_UNPROVED \
            RECEIPT_UNAVAILABLE COMMAND_OUTCOME_UNKNOWN COMMAND_RESULT_EXPIRED \
            EFFECT_REQUIRES_RECONCILIATION LEASE_LOST";
        let outcome = if has_code(UNCERTAIN, &self.code) {
            "unknown"
        } else {
            "rejected"
        };
        let err = json!({ "code": self.code, "message": self.message, "details": self.details });
        self.finish_response(
            json!({ "command_id": cid, "command_outcome": outcome, "error": err }),
            r,
            e,
        )
    }
    fn finish_response(
        self,
        body: Value,
        r: Option<ProjectResponse>,
        e: Option<&Extensions>,
    ) -> Response {
        let mut resp = encode_json_response(r, e, self.status, body);
        if let Some(secs) = self.retry_after_secs
            && let Ok(v) = HeaderValue::from_str(&secs.to_string())
        {
            resp.headers_mut().insert(header::RETRY_AFTER, v);
        }
        resp
    }
    fn static_wire_code(&self) -> &'static str {
        const CODES: &str = "UNAUTHENTICATED INVALID_INPUT FORBIDDEN NOT_FOUND REVISION_REQUIRED \
            REVISION_CONFLICT PAYLOAD_TOO_LARGE HUMAN_CHANNEL_REQUIRED OWNER_PROOF_REFUSED \
            POLICY_DENIED PROJECT_ARCHIVED STORE_UNAVAILABLE INTEGRATION_PROVIDER_UNKNOWN \
            INTEGRATION_PROVIDER_DISABLED INTEGRATION_CREDENTIAL_IN_MCP_ARG \
            INTEGRATION_CREDENTIAL_HANDLE_INVALID INTEGRATION_CREDENTIAL_VALIDATION_FAILED \
            INTEGRATION_SCOPE_ALREADY_LINKED INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED \
            INTEGRATION_CHECK_INTERVAL_INVALID INTEGRATION_ACTION_UNSUPPORTED \
            INTEGRATION_EDGE_UNAVAILABLE INTEGRATION_WEBHOOK_SIGNATURE_INVALID \
            INTEGRATION_ITEM_ALREADY_LINKED INTEGRATION_LINK_PAUSED_RESTORE \
            INTEGRATION_LINK_NO_ACCOUNT INTEGRATION_PROVIDER_RATE_LIMITED \
            INTEGRATION_PROVIDER_UNAVAILABLE";
        CODES
            .split_ascii_whitespace()
            .find(|&c| c == self.code.as_str())
            .unwrap_or("CONFLICT")
    }
    pub fn into_read_error(self) -> checklist_store_projects::ReadError {
        if self.code == "UNAUTHENTICATED" {
            return checklist_store_projects::ReadError::Auth(AuthError::Unauthenticated);
        }
        checklist_store_projects::ReadError::Rule(self.static_wire_code(), self.details)
    }
}

pub(crate) fn encode_json_response(
    respond: Option<ProjectResponse>,
    ext: Option<&Extensions>,
    status: S,
    body: Value,
) -> Response {
    let mut resp = match (respond, ext) {
        (Some(f), Some(e)) => {
            let mut r = f(e, &body);
            if r.status().is_success() {
                *r.status_mut() = status;
            }
            r
        }
        _ => (status, Json(body)).into_response(),
    };
    let h = resp.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(
        header::X_CONTENT_TYPE_OPTIONS,
        HeaderValue::from_static("nosniff"),
    );
    resp
}

pub fn status_for_wire_code(code: &str) -> S {
    const BAD_REQ: &str = "INVALID_INPUT INTEGRATION_PROVIDER_UNKNOWN \
        INTEGRATION_CREDENTIAL_IN_MCP_ARG INTEGRATION_CREDENTIAL_HANDLE_INVALID \
        INTEGRATION_CHECK_INTERVAL_INVALID INTEGRATION_ACTION_UNSUPPORTED";
    const FORBID: &str = "FORBIDDEN HUMAN_CHANNEL_REQUIRED POLICY_DENIED OWNER_PROOF_REFUSED \
        INTEGRATION_OWNER_OR_ORCHESTRATOR_REQUIRED";
    const UNAVAIL: &str = "INTEGRATION_EDGE_UNAVAILABLE STORE_UNAVAILABLE STORE_FENCED \
        STORE_CONTINUITY_UNPROVED";
    if has_code(BAD_REQ, code) {
        S::BAD_REQUEST
    } else if has_code(FORBID, code) {
        S::FORBIDDEN
    } else if has_code(UNAVAIL, code) {
        S::SERVICE_UNAVAILABLE
    } else {
        match code {
            "UNAUTHENTICATED" | "INTEGRATION_WEBHOOK_SIGNATURE_INVALID" => S::UNAUTHORIZED,
            "NOT_FOUND" => S::NOT_FOUND,
            "REVISION_REQUIRED" => S::PRECONDITION_REQUIRED,
            "REVISION_CONFLICT" => S::PRECONDITION_FAILED,
            "INTEGRATION_CREDENTIAL_VALIDATION_FAILED" => S::UNPROCESSABLE_ENTITY,
            "COMMAND_RESULT_EXPIRED" => S::GONE,
            "RESULT_TOO_LARGE" | "PAYLOAD_TOO_LARGE" => S::PAYLOAD_TOO_LARGE,
            _ => S::CONFLICT,
        }
    }
}

impl From<R> for ApiError {
    fn from(c: R) -> Self {
        Self::refusal(c, c.as_str(), json!({}))
    }
}
impl From<AuthError> for ApiError {
    fn from(e: AuthError) -> Self {
        match e {
            AuthError::Unauthenticated => plain(S::UNAUTHORIZED, "UNAUTHENTICATED", "auth"),
            AuthError::Store(s) => Self::from(s),
        }
    }
}
impl From<StoreError> for ApiError {
    fn from(e: StoreError) -> Self {
        let c = e.code();
        plain(status_for_wire_code(c), c, c)
    }
}
impl From<Fault> for ApiError {
    fn from(f: Fault) -> Self {
        match f {
            Fault::Store(e) => Self::from(e),
            Fault::Rule(c, d) => Self::new(status_for_wire_code(c), c, c, d),
        }
    }
}
impl From<Ise> for ApiError {
    fn from(e: Ise) -> Self {
        match e {
            Ise::Refusal { code, detail } => Self::refusal(code, detail, json!({})),
            Ise::RevisionConflict { current_revision } => Self::revision_conflict(current_revision),
            Ise::NotFound => Self::not_found("id"),
            Ise::InvalidInput(m) => bad_req(m),
            Ise::Conflict(m) => conflict(m, json!({})),
            Ise::Store(s) => Self::from(s),
        }
    }
}
impl From<Ece> for ApiError {
    fn from(err: Ece) -> Self {
        let Ece::EdgeRefused {
            status,
            code,
            reason_code,
            missing_permissions,
            retry_after_at,
            message,
        } = err
        else {
            return Self::refusal(R::IntegrationEdgeUnavailable, "edge unavailable", json!({}));
        };
        if code == R::IntegrationCredentialHandleInvalid.as_str() {
            return Self::refusal(
                R::IntegrationCredentialHandleInvalid,
                "bad handle",
                json!({}),
            );
        }
        let mut d = json!({});
        if let Some(r) = reason_code {
            d["reason_code"] = json!(r.as_str());
        }
        if !missing_permissions.is_empty() {
            d["missing_permissions"] = json!(missing_permissions);
        }
        let retry = retry_after_at.and_then(|ts| retry_after_secs(ts, &mut d));
        let mut out = Self::new(
            S::from_u16(status).unwrap_or(S::BAD_GATEWAY),
            code,
            message,
            d,
        );
        out.retry_after_secs = retry;
        out
    }
}

fn retry_after_secs(ts: time::OffsetDateTime, d: &mut Value) -> Option<u64> {
    if let Ok(fmt) = ts.format(&Rfc3339) {
        d["retry_after_at"] = json!(fmt);
    }
    let delta = (ts - time::OffsetDateTime::now_utc()).whole_seconds();
    (delta > 0).then_some(delta as u64)
}
