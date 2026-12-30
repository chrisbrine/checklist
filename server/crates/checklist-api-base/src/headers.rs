use axum::{
    http::{HeaderMap, HeaderValue, StatusCode, header},
    response::Response,
};
use checklist_domain::identity::Signature;
use checklist_store_core::{AuthError, Error, OwnerHeaders};
use serde_json::{Map, Value, json};
use uuid::Uuid;

const MAX_BEARER_BYTES: usize = 256;

/// Extract a usable proof, leaving absent or invalid proof for admission to classify.
pub fn owner_headers(headers: &HeaderMap) -> Result<Option<OwnerHeaders>, Error> {
    let (Ok(Some(device)), Ok(Some(chal)), Ok(Some(sig))) = (
        single(headers, "checklist-device-id"),
        single(headers, "checklist-challenge-id"),
        single(headers, "checklist-signature"),
    ) else {
        return Ok(None);
    };
    let (Ok(challenge_id), Ok(signature)) = (Uuid::parse_str(chal), Signature::parse(sig)) else {
        return Ok(None);
    };
    Ok(Some(OwnerHeaders {
        device_id: device.to_owned(),
        challenge_id,
        signature,
    }))
}

fn parse_bearer_token(value: &str) -> Option<&str> {
    let (scheme, tok) = value.split_once(' ')?;
    (scheme.eq_ignore_ascii_case("bearer")
        && (1..=MAX_BEARER_BYTES).contains(&tok.len())
        && !tok.contains(char::is_whitespace))
    .then_some(tok)
}

/// Extract a single UTF-8 HTTP header value, rejecting duplicate or non-UTF-8 headers.
pub fn single<'a>(headers: &'a HeaderMap, name: &str) -> Result<Option<&'a str>, Error> {
    let mut values = headers.get_all(name).iter();
    let value = values
        .next()
        .map(HeaderValue::to_str)
        .transpose()
        .map_err(|_| Error::InvalidInput)?;
    values
        .next()
        .is_none()
        .then_some(value)
        .ok_or(Error::InvalidInput)
}

/// Extract a strict RFC 9110 `Authorization: Bearer <token>` (1..=256 bytes, no whitespace).
pub fn bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    single(headers, "authorization")?
        .and_then(parse_bearer_token)
        .ok_or(AuthError::Unauthenticated)
}

/// Machine/agent roster bearer: up to 256 bytes, unreadable/duplicate header counts as absent.
pub fn agent_bearer(headers: &HeaderMap) -> Result<&str, AuthError> {
    bearer(headers).map_err(|_| AuthError::Unauthenticated)
}

pub fn strong_if_none_match(headers: &HeaderMap) -> Option<&str> {
    single(headers, header::IF_NONE_MATCH.as_str())
        .ok()
        .flatten()
        .filter(|v| checklist_wire::protocol::strong_etag(v))
}

pub fn single_if_none_match_matches(headers: &HeaderMap, etag: &str) -> Result<bool, Error> {
    Ok(single(headers, header::IF_NONE_MATCH.as_str())?
        .is_some_and(|tags| crate::tags_match(tags, etag)))
}

/// Parse a quoted `"<rev>-<64-hex>"` revision ETag into its positive revision integer.
pub fn parse_revision_etag(tag: &str, lowercase_only: bool) -> Result<i64, Error> {
    let Some((rev, hex)) = (tag.len() <= 128)
        .then(|| tag.strip_prefix('"')?.strip_suffix('"')?.split_once('-'))
        .flatten()
    else {
        return Err(Error::InvalidInput);
    };
    let valid_hex = hex.len() == 64
        && hex
            .bytes()
            .all(|b| b.is_ascii_hexdigit() && (!lowercase_only || !b.is_ascii_uppercase()));
    valid_hex
        .then(|| rev.parse::<i64>().ok().filter(|r| *r > 0))
        .flatten()
        .ok_or(Error::InvalidInput)
}

pub fn apply_if_match_revision(
    headers: &HeaderMap,
    args: &mut Map<String, Value>,
) -> Result<(), Error> {
    if args.contains_key("if_match") {
        return Err(Error::InvalidInput);
    }
    let Some(tag) = single(headers, "if-match")? else {
        return Ok(());
    };
    let rev = parse_revision_etag(tag, false)?;
    if args
        .get("expected_revision")
        .is_some_and(|v| v.as_i64() != Some(rev))
    {
        return Err(Error::InvalidInput);
    }
    args.insert("expected_revision".into(), json!(rev));
    args.insert("if_match".into(), json!(tag));
    Ok(())
}

pub fn no_store(response: &mut Response) {
    response
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
}

pub fn auth_status_code(error: &AuthError) -> StatusCode {
    match error {
        AuthError::Unauthenticated => StatusCode::UNAUTHORIZED,
        AuthError::Store(
            Error::Unauthorized | Error::OwnerProofRefused | Error::CapabilityForbidden,
        ) => StatusCode::FORBIDDEN,
        AuthError::Store(Error::InvalidInput) => StatusCode::BAD_REQUEST,
        AuthError::Store(Error::NotFound) => StatusCode::NOT_FOUND,
        AuthError::Store(Error::ResultExpired) => StatusCode::GONE,
        AuthError::Store(Error::ResultTooLarge) => StatusCode::PAYLOAD_TOO_LARGE,
        AuthError::Store(
            Error::Database(_) | Error::Migration(_) | Error::Fenced | Error::ContinuityUnproved,
        ) => StatusCode::SERVICE_UNAVAILABLE,
        AuthError::Store(_) => StatusCode::CONFLICT,
    }
}

pub fn rule_status_code(code: &str) -> StatusCode {
    match code {
        "PROJECTION_BUSY" => StatusCode::TOO_MANY_REQUESTS,
        "INVALID_INPUT" => StatusCode::BAD_REQUEST,
        "UNAUTHENTICATED" => StatusCode::UNAUTHORIZED,
        "FORBIDDEN"
        | "HUMAN_CHANNEL_REQUIRED"
        | "OWNER_PROOF_REFUSED"
        | "POLICY_DENIED"
        | "CAPABILITY_FORBIDDEN" => StatusCode::FORBIDDEN,
        "NOT_FOUND" => StatusCode::NOT_FOUND,
        "COMMAND_RESULT_EXPIRED" | "ORIGINAL_CLEANED" => StatusCode::GONE,
        "REVISION_CONFLICT" => StatusCode::PRECONDITION_FAILED,
        "REVISION_REQUIRED" => StatusCode::PRECONDITION_REQUIRED,
        "PAYLOAD_TOO_LARGE" | "RESULT_TOO_LARGE" | "CAPACITY_EXCEEDED" => {
            StatusCode::PAYLOAD_TOO_LARGE
        }
        "UNSUPPORTED_ENCODING" => StatusCode::UNSUPPORTED_MEDIA_TYPE,
        "STORE_UNAVAILABLE"
        | "STORE_FENCED"
        | "STORE_CONTINUITY_UNPROVED"
        | "OBJECT_STORE_UNAVAILABLE"
        | "CONTEXT_CHANGE_UNAVAILABLE" => StatusCode::SERVICE_UNAVAILABLE,
        _ => StatusCode::CONFLICT,
    }
}

pub fn agent_error_status(error: &AuthError) -> StatusCode {
    match error {
        AuthError::Store(Error::OwnerProofRefused) => StatusCode::CONFLICT,
        other => auth_status_code(other),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bearer_accepts_case_insensitive_scheme_up_to_256_and_rejects_bad_tokens() {
        let mut h = HeaderMap::new();
        let long_ok = format!("bEaReR {}", "a".repeat(256));
        h.insert("authorization", HeaderValue::from_str(&long_ok).unwrap());
        assert_eq!(bearer(&h).unwrap().len(), 256);

        for bad in [
            "Bearer ",
            "Bearer tok with space",
            "Bearer tok\twith\ttab",
            "Basic abc",
            &format!("Bearer {}", "a".repeat(257)),
        ] {
            h.insert("authorization", HeaderValue::from_str(bad).unwrap());
            assert!(bearer(&h).is_err(), "{bad}");
        }
    }

    #[test]
    fn single_rejects_duplicate_headers() {
        let mut h = HeaderMap::new();
        h.append("x-test", HeaderValue::from_static("one"));
        assert_eq!(single(&h, "x-test").unwrap(), Some("one"));
        h.append("x-test", HeaderValue::from_static("two"));
        assert!(matches!(single(&h, "x-test"), Err(Error::InvalidInput)));
    }

    #[test]
    fn auth_status_code_preserves_403_413_and_rule_parity() {
        assert_eq!(
            auth_status_code(&AuthError::Store(Error::CapabilityForbidden)),
            StatusCode::FORBIDDEN
        );
        assert_eq!(
            auth_status_code(&AuthError::Store(Error::CapabilityForbidden)),
            rule_status_code(Error::CapabilityForbidden.code())
        );
        assert_eq!(
            auth_status_code(&AuthError::Store(Error::ResultTooLarge)),
            StatusCode::PAYLOAD_TOO_LARGE
        );
        assert_eq!(
            auth_status_code(&AuthError::Store(Error::ResultTooLarge)),
            rule_status_code(Error::ResultTooLarge.code())
        );
        assert_eq!(
            auth_status_code(&AuthError::Unauthenticated),
            StatusCode::UNAUTHORIZED
        );
        assert_eq!(
            auth_status_code(&AuthError::Store(Error::Conflict)),
            StatusCode::CONFLICT
        );
    }
}
