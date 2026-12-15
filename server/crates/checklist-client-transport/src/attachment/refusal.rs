use crate::{Error, mcp::tool_error_details};
use serde_json::{Value, json};

pub(super) const LEASE_MISMATCH: &str = "ATTACHMENT_LEASE_MISMATCH";
pub(super) const TRANSFER_FAILED: &str = "ATTACHMENT_TRANSFER_FAILED";
pub(super) const HOLD_RELEASE_FAILED: &str = "ATTACHMENT_HOLD_RELEASE_FAILED";

/// A broker refusal. Every lease mismatch names the check that failed, so an
/// agent can tell a malformed lease from a transient server reply.
#[derive(Debug, PartialEq)]
pub(super) struct Refusal {
    pub(super) code: &'static str,
    pub(super) details: Value,
}

impl Refusal {
    /// A lease field that differs from the request or the first lease.
    pub(super) fn mismatch(check: &str, field: &str, expected: Value, got: Value) -> Self {
        Self {
            code: LEASE_MISMATCH,
            details: json!({"check":check,"field":field,"expected":expected,"got":got}),
        }
    }

    /// A required lease part is absent or unusable. Secret values (signed URLs and
    /// grants) are never echoed; only their field names are.
    pub(super) fn malformed(check: &str, field: &str, problem: &str) -> Self {
        Self {
            code: LEASE_MISMATCH,
            details: json!({"check":check,"field":field,"problem":problem}),
        }
    }

    /// Non-secret failure classification for an object transfer failure.
    pub(super) fn transfer(
        stage: &'static str,
        transport_kind: &'static str,
        http_status: Option<u16>,
    ) -> Self {
        Self::transfer_with(stage, transport_kind, http_status, json!({}))
    }

    /// Non-secret failure classification for an object transfer failure with extra
    /// bounded diagnostic fields. Never echoes URLs, signatures, or tokens.
    pub(super) fn transfer_with(
        stage: &'static str,
        transport_kind: &'static str,
        http_status: Option<u16>,
        extra: Value,
    ) -> Self {
        let mut details = json!({"stage": stage, "transport_kind": transport_kind});
        if let Some(status) = http_status.filter(|s| (100..=599).contains(s)) {
            details["http_status"] = json!(status);
        }
        if let (Some(target), Some(fields)) = (details.as_object_mut(), extra.as_object()) {
            target.extend(fields.iter().map(|(k, v)| (k.clone(), v.clone())));
        }
        Self {
            code: TRANSFER_FAILED,
            details,
        }
    }

    /// Non-secret failure classification for a read-hold release failure.
    pub(super) fn hold_release(
        transport_kind: &'static str,
        http_status: Option<u16>,
        error_code: Option<&str>,
        command_outcome: Option<&str>,
    ) -> Self {
        let mut details = json!({"stage": "hold_release", "transport_kind": transport_kind});
        if let Some(status) = http_status.filter(|s| (100..=599).contains(s)) {
            details["http_status"] = json!(status);
        }
        if let Some(code) = error_code.filter(|code| is_safe_error_code(code)) {
            details["error_code"] = json!(code);
        }
        if let Some(outcome) = command_outcome.filter(|value| is_known_outcome(value)) {
            details["command_outcome"] = json!(outcome);
        }
        Self {
            code: HOLD_RELEASE_FAILED,
            details,
        }
    }

    /// The tool error for this refusal. Lease mismatches, transfer failures, and
    /// hold-release failures also name the lease command when known so its
    /// receipt can be inspected.
    pub(super) fn reply(self, id: Value, lease_command: Value) -> Value {
        let Self { code, mut details } = self;
        let attach_lease = code == LEASE_MISMATCH
            || (matches!(code, TRANSFER_FAILED | HOLD_RELEASE_FAILED)
                && !lease_command.is_null()
                && details.get("lease_command_id").is_none());
        if attach_lease {
            details["lease_command_id"] = lease_command;
        }
        tool_error_details(id, code, code, details, None)
    }
}

pub(super) fn classify_client_error(error: &Error) -> (&'static str, Option<u16>) {
    match error {
        Error::Http(status) => ("http_status", Some(status.as_u16())),
        Error::Network => ("network", None),
        Error::Protocol(_) => ("protocol", None),
        Error::Invalid(_) => ("invalid_request", None),
        Error::Unknown(_) => ("unknown", None),
    }
}

pub(super) fn classify_reqwest_error(error: &reqwest::Error) -> (&'static str, Option<u16>) {
    let status = error.status().map(|status| status.as_u16());
    let kind = if error.is_timeout() {
        "timeout"
    } else if error.is_connect() {
        "connect"
    } else if error.is_body() {
        "body"
    } else if error.is_decode() {
        "decode"
    } else if error.is_status() {
        "http_status"
    } else if error.is_request() {
        "request"
    } else {
        "network"
    };
    (kind, status)
}

fn is_safe_error_code(code: &str) -> bool {
    !code.is_empty()
        && code.len() <= 64
        && code
            .bytes()
            .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
}

fn is_known_outcome(outcome: &str) -> bool {
    matches!(
        outcome,
        "succeeded" | "rejected" | "accepted" | "unknown" | "failed" | "committed"
    )
}

impl From<&'static str> for Refusal {
    fn from(code: &'static str) -> Self {
        Self {
            code,
            details: json!({}),
        }
    }
}

pub(super) fn body_refusal(
    kind: &'static str,
    status: Option<u16>,
    received: u64,
    expected: u64,
) -> Refusal {
    Refusal::transfer_with(
        "body_read",
        kind,
        status,
        json!({"received_bytes": received, "expected_bytes": expected}),
    )
}

pub(super) fn check_transfer_response(
    response: &reqwest::Response,
    ranged: bool,
    offset: u64,
    length: u64,
    size: u64,
) -> Result<(), Refusal> {
    use reqwest::{StatusCode, header};
    let status = response.status();
    let expected = if ranged {
        StatusCode::PARTIAL_CONTENT
    } else {
        StatusCode::OK
    };
    if status != expected {
        return Err(Refusal::transfer_with(
            "response_status",
            "http_status",
            Some(status.as_u16()),
            json!({"expected_http_status": expected.as_u16(), "ranged": ranged}),
        ));
    }
    if response.content_length() != Some(length) {
        return Err(Refusal::transfer_with(
            "response_headers",
            "content_length_mismatch",
            Some(status.as_u16()),
            json!({"expected_length": length, "got_length": response.content_length()}),
        ));
    }
    check_content_range(response, status.as_u16(), ranged, (offset, length, size))?;
    if response
        .headers()
        .get_all(header::CONTENT_ENCODING)
        .iter()
        .any(|value| value != "identity")
    {
        return Err(Refusal::transfer(
            "response_headers",
            "content_encoding_refused",
            Some(status.as_u16()),
        ));
    }
    Ok(())
}

fn check_content_range(
    response: &reqwest::Response,
    status: u16,
    ranged: bool,
    (offset, length, size): (u64, u64, u64),
) -> Result<(), Refusal> {
    let range_ok = if ranged {
        let expected = format!("bytes {}-{}/{size}", offset, offset + length - 1);
        response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .is_some_and(|v| v == expected.as_str())
    } else {
        response
            .headers()
            .get(reqwest::header::CONTENT_RANGE)
            .is_none()
    };
    if !range_ok {
        return Err(Refusal::transfer_with(
            "response_headers",
            "content_range_mismatch",
            Some(status),
            json!({"ranged": ranged}),
        ));
    }
    Ok(())
}

/// The first field where two values differ, with both values.
pub(super) fn first_difference(check: &str, pairs: &[(&str, Value, Value)]) -> Result<(), Refusal> {
    match pairs.iter().find(|(_, expected, got)| expected != got) {
        Some((field, expected, got)) => Err(Refusal::mismatch(
            check,
            field,
            expected.clone(),
            got.clone(),
        )),
        None => Ok(()),
    }
}
