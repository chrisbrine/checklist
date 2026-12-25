use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_domain::identity::Signature;
use checklist_store_core::{AuthError, Error, OwnerHeaders};
use uuid::Uuid;

/// Extract a usable proof, leaving absent or invalid proof for admission to
/// classify after it distinguishes a fresh command from receipt recovery.
pub fn owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
    parse_owner_headers(headers).or(Ok(None))
}

fn parse_owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
    match (
        field(headers, "checklist-device-id")?,
        field(headers, "checklist-challenge-id")?,
        field(headers, "checklist-signature")?,
    ) {
        (None, None, None) => Ok(None),
        (Some(device_id), Some(challenge), Some(signature)) => Ok(Some(OwnerHeaders {
            device_id: device_id.to_owned(),
            challenge_id: Uuid::parse_str(challenge).map_err(|_| Error::InvalidInput)?,
            signature: Signature::parse(signature)?,
        })),
        _ => Err(Error::InvalidInput),
    }
}

pub fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    field(headers, "authorization")?
        .and_then(|value| value.split_once(' '))
        .filter(|(scheme, value)| {
            scheme.eq_ignore_ascii_case("bearer") && !value.is_empty() && value.len() <= 128
        })
        .map(|(_, value)| value)
        .ok_or(AuthError::Unauthenticated)
}

pub fn field<'a>(headers: &'a HeaderMap, name: &'static str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Error::InvalidInput)?;
    if values.next().is_some() {
        return Err(Error::InvalidInput);
    }
    Ok(value)
}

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
