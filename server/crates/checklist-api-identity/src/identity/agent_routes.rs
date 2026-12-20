//! Shared helpers of the agent roster and T3 machine host routes (CL-801).
use super::field;
use axum::http::{HeaderMap, HeaderValue, StatusCode, header};
use axum::response::Response;
use checklist_store_core::{AuthError, Error};

/// The machine and agent roster bearer: up to 256 bytes with no inner space. An unreadable
/// header counts as absent.
pub fn agent_bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")
        .ok()
        .flatten()
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, token)| {
            scheme.eq_ignore_ascii_case("bearer")
                && !token.is_empty()
                && token.len() <= 256
                && !token.contains(' ')
        })
        .map(|(_, token)| token)
        .ok_or(AuthError::Unauthenticated)
}

pub fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

/// The status of a refused agent roster or machine host request.
pub fn agent_error_status(error: &AuthError) -> StatusCode {
    match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(Error::Unauthorized) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(
            Error::Database(_) | Error::Migration(_) | Error::Fenced | Error::ContinuityUnproved,
        ) => StatusCode::SERVICE_UNAVAILABLE,
        AuthError::Store(_) => StatusCode::CONFLICT,
    }
}
