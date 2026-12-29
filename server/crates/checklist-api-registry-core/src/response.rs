use crate::{BOUNDED_RAW_BYTES, RegistryCore, receipt_refusal};
use axum::{
    body::{Body, Bytes},
    http::{Extensions, HeaderMap, HeaderValue, StatusCode, header},
    response::{IntoResponse, Response},
};
use checklist_api::base::BoundedRawOutput;
use checklist_store_core::{AuthError, Error};
use checklist_store_projects::{ReadError, ResourceView};
use checklist_store_runtime::identity::{CommunicationProjection, CommunicationRead, Mutation};
use serde_json::{Value, json};
use tokio::sync::OwnedSemaphorePermit;

struct HeldBytes {
    bytes: Vec<u8>,
    // The response holds its reservation until its last byte drops.
    _permit: OwnedSemaphorePermit,
}

impl AsRef<[u8]> for HeldBytes {
    fn as_ref(&self) -> &[u8] {
        &self.bytes
    }
}

pub fn held_response(
    bytes: Vec<u8>,
    permit: OwnedSemaphorePermit,
    content_type: &'static str,
) -> Response {
    let mut response = Response::new(Body::from(Bytes::from_owner(HeldBytes {
        bytes,
        _permit: permit,
    })));
    response.extensions_mut().insert(BoundedRawOutput);
    response
        .headers_mut()
        .insert(header::CONTENT_TYPE, HeaderValue::from_static(content_type));
    no_store(&mut response);
    response
}

fn next_raw_page(mut remaining: Bytes) -> Option<(Result<Bytes, std::convert::Infallible>, Bytes)> {
    use checklist_api::base::limits::PART_BYTES;
    if remaining.is_empty() {
        return None;
    }
    let page = remaining.split_to(remaining.len().min(PART_BYTES));
    Some((Ok(page), remaining))
}

fn raw_stream(value: String, permit: OwnedSemaphorePermit) -> Response {
    let bytes = Bytes::from_owner(HeldBytes {
        bytes: value.into_bytes(),
        _permit: permit,
    });
    let pages = futures_util::stream::unfold(bytes, |remaining| {
        std::future::ready(next_raw_page(remaining))
    });
    let mut response = Response::new(Body::from_stream(pages));
    response.extensions_mut().insert(BoundedRawOutput);
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

fn raw_kind(value: &str) -> Result<bool, Response> {
    use checklist_api::base::limits::ORDINARY_OUTPUT_BYTES;
    if value.len() > BOUNDED_RAW_BYTES {
        return Err(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    }
    Ok(value.len() <= ORDINARY_OUTPUT_BYTES)
}

fn emit_raw(response: Option<Response>) -> Response {
    let Some(mut response) = response else {
        return StatusCode::TOO_MANY_REQUESTS.into_response();
    };
    no_store(&mut response);
    response
}

impl RegistryCore {
    pub fn json(&self, extensions: &Extensions, value: &Value, status: StatusCode) -> Response {
        let mut response = (self.respond())(extensions, value);
        if response.status().is_success() {
            *response.status_mut() = status;
        }
        no_store(&mut response);
        response
    }

    pub fn raw(&self, extensions: &Extensions, value: String) -> Response {
        match raw_kind(&value) {
            Err(response) => response,
            Ok(true) => emit_raw(Some((self.respond_raw())(extensions, &value))),
            Ok(false) => {
                let permit = (self.reserve())(extensions, value.capacity());
                emit_raw(permit.map(|permit| raw_stream(value, permit)))
            }
        }
    }

    pub fn raw_held(&self, value: String, permit: OwnedSemaphorePermit) -> Response {
        match raw_kind(&value) {
            Err(response) => response,
            Ok(true) => emit_raw(Some(held_response(
                value.into_bytes(),
                permit,
                "application/json",
            ))),
            Ok(false) => emit_raw(Some(raw_stream(value, permit))),
        }
    }

    pub fn fail(
        &self,
        ext: &Extensions,
        status: StatusCode,
        code: &str,
        details: Value,
    ) -> Response {
        self.json(
            ext,
            &json!({"error":{"code":code,"details":details}}),
            status,
        )
    }

    pub fn reject(&self, extensions: &Extensions, error: AuthError) -> Response {
        if let AuthError::Store(Error::ReceiptUnavailable { command_id, cause }) = &error {
            return receipt_refusal(command_id, cause);
        }
        let contention = matches!(
            &error,
            AuthError::Store(e) if checklist_api::base::mcp::reconciliation::is_lock_contention(e.sqlstate())
        );
        let details = if contention {
            checklist_api::base::mcp::reconciliation::lock_contention_details()
        } else {
            json!({})
        };
        let mut response = self.fail(extensions, auth_status_code(&error), error.code(), details);
        if contention {
            response
                .headers_mut()
                .insert(header::RETRY_AFTER, HeaderValue::from_static("1"));
        }
        response
    }

    pub fn view(
        &self,
        extensions: &Extensions,
        headers: &HeaderMap,
        view: ResourceView,
    ) -> Response {
        let no_store = checklist_api::projects::cursor_bearing(&view.data);
        if no_store {
            let mut response = (self.respond())(extensions, &json!({"data":view.data}));
            response
                .headers_mut()
                .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
            return response;
        }
        let matches = etag_matches(headers, &view.etag);
        let mut response = if matches {
            StatusCode::NOT_MODIFIED.into_response()
        } else {
            (self.respond())(extensions, &json!({"data":view.data}))
        };
        if let Ok(etag) = HeaderValue::from_str(&view.etag) {
            response.headers_mut().insert(header::ETAG, etag);
        }
        response.headers_mut().insert(
            header::CACHE_CONTROL,
            HeaderValue::from_static("private, no-cache"),
        );
        response
    }

    pub fn refused_read(&self, extensions: &Extensions, error: ReadError) -> Response {
        match error {
            ReadError::Auth(error) => self.reject(extensions, error),
            ReadError::Rule(code, details) => {
                self.fail(extensions, read_rule_status(code), code, details)
            }
        }
    }

    pub fn read_result(
        &self,
        extensions: &Extensions,
        result: Result<Value, ReadError>,
    ) -> Response {
        match result {
            Ok(data) => self.json(extensions, &json!({"data":data}), StatusCode::OK),
            Err(error) => self.refused_read(extensions, error),
        }
    }

    pub async fn communication_json(
        &self,
        access: &str,
        query: CommunicationRead<'_>,
    ) -> Result<Value, ReadError> {
        let CommunicationProjection::Json(data) = self
            .config()
            .identity
            .communication_read(access, query)
            .await?
        else {
            return Err(Error::Conflict.into());
        };
        Ok(data)
    }

    pub fn parse_query<T>(
        &self,
        extensions: &Extensions,
        query: Result<axum::extract::Query<T>, axum::extract::rejection::QueryRejection>,
    ) -> Result<T, Response> {
        crate::typed_query(query).map_err(|error| self.reject(extensions, error.into()))
    }
}

pub fn mutation_headers(
    headers: &HeaderMap,
) -> Result<(Option<&str>, Option<checklist_store_core::OwnerHeaders>), Error> {
    let signature = checklist_api_base::headers::owner_headers(headers)?;
    let admission = single(headers, "checklist-command-admission")?;
    Ok((admission, signature))
}

pub fn build_mutation<'a>(
    command_id: &'a str,
    admission: Option<&'a str>,
    signature: Option<&'a checklist_store_core::OwnerHeaders>,
) -> Mutation<'a> {
    Mutation {
        command_id,
        admission,
        signature,
    }
}

fn read_rule_status(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "FORBIDDEN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "CURSOR_RESET" => StatusCode::CONFLICT,
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" => StatusCode::PAYLOAD_TOO_LARGE,
        _ => StatusCode::CONFLICT,
    }
}

fn etag_matches(headers: &HeaderMap, etag: &str) -> bool {
    headers
        .get_all(header::IF_NONE_MATCH)
        .iter()
        .filter_map(|field| field.to_str().ok())
        .flat_map(|value| value.split(','))
        .any(|tag| tag.trim().strip_prefix("W/").unwrap_or(tag.trim()) == etag)
}

pub fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let first = values.next();
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    first
        .map(|field| field.to_str().map_err(|_| Error::InvalidInput))
        .transpose()
}

pub fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    single(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && token.len() <= 256
                && !token.as_bytes().contains(&b' ')
        })
        .map(|(_, token)| token)
        .ok_or(AuthError::Unauthenticated)
}

pub fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

pub fn auth_status_code(error: &AuthError) -> StatusCode {
    match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized | Error::OwnerProofRefused) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        AuthError::Store(
            Error::Database(_) | Error::Migration(_) | Error::Fenced | Error::ContinuityUnproved,
        ) => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}
