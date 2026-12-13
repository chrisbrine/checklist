use axum::http::{HeaderMap, HeaderValue};
use checklist_domain::identity::Signature;
use checklist_store_core::{AuthError, Error};
use checklist_store_runtime::identity::OwnerHeaders;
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
