//! Public-safe `external_note` validator and outbound comment builder (`CL-749`, §6.2).
//!
//! Reuses `checklist_integration_core::validate_public_safe_comment` and adds strict checks
//! for internal ticket/epic/triage keys (`[A-Z]{2,10}-[0-9]+`) and extra internal host/path shapes.

use std::fmt;

use checklist_integration_core::{
    ExternalActionKind, PublicSafetyViolation, validate_public_safe_comment,
};
use checklist_store_integrations::ActionTriggerEvent;

use crate::config::{CommentStyle, WriteBackConfig};

const EXTRA_FORBIDDEN_SUBSTRINGS: [&str; 8] = [
    ".ts.net",
    "file://",
    "/home/",
    "/var/",
    "/etc/",
    "c:\\users\\",
    "[::1]",
    "0.0.0.0",
];

/// Structured reason an `external_note` or outbound comment failed §6.2 public-safety checks.
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum ExternalNoteError {
    Empty,
    TooLong { bytes: usize, max_bytes: usize },
    ContainsNulByte,
    InternalTicketKey(String),
    InternalHostOrPath(&'static str),
    RawCredentialDetected,
}

impl fmt::Display for ExternalNoteError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Empty => f.write_str("external_note must not be empty"),
            Self::TooLong { bytes, max_bytes } => {
                write!(f, "external_note is {bytes} bytes (max {max_bytes})")
            }
            Self::ContainsNulByte => f.write_str("external_note must not contain NUL bytes"),
            Self::InternalTicketKey(key) => {
                write!(f, "external_note must not reference internal key {key}")
            }
            Self::InternalHostOrPath(pattern) => {
                write!(
                    f,
                    "external_note must not include internal host or path ({pattern})"
                )
            }
            Self::RawCredentialDetected => {
                f.write_str("external_note appears to contain a raw credential or secret")
            }
        }
    }
}

impl std::error::Error for ExternalNoteError {}

/// Validate an `external_note` against §6.2 public-safety rules, returning trimmed text.
pub fn validate_external_note(text: &str) -> Result<String, ExternalNoteError> {
    if text.contains('\0') {
        return Err(ExternalNoteError::ContainsNulByte);
    }
    if let Err(violation) = validate_public_safe_comment(text) {
        return Err(map_core_violation(violation));
    }
    check_extra_internal_patterns(text)?;
    if let Some(key) = find_internal_ticket_key(text) {
        return Err(ExternalNoteError::InternalTicketKey(key));
    }
    Ok(text.trim().to_owned())
}

/// Validate an optional `external_note`, returning `Ok(None)` when absent.
pub fn validate_optional_external_note(
    note: Option<&str>,
) -> Result<Option<String>, ExternalNoteError> {
    note.map(validate_external_note).transpose()
}

/// Build the safe fixed fallback comment containing ZERO internal metadata (§6.2).
pub fn fixed_fallback_comment(
    trigger: ActionTriggerEvent,
    action_kind: ExternalActionKind,
    commit_sha: Option<&str>,
) -> String {
    match trigger {
        ActionTriggerEvent::Done => {
            if let Some(short) = sanitize_short_sha(commit_sha) {
                return format!("Fixed in {short}.");
            }
            match action_kind {
                ExternalActionKind::Resolve => "Resolved.".to_owned(),
                _ => "Closed.".to_owned(),
            }
        }
        ActionTriggerEvent::Cancel => match action_kind {
            ExternalActionKind::CloseNotPlanned | ExternalActionKind::CloseCompleted => {
                "Closed.".to_owned()
            }
            _ => "Canceled.".to_owned(),
        },
        ActionTriggerEvent::Reopen => "Reopened.".to_owned(),
    }
}

/// Select and validate the outbound comment per link `comment_style` (§6.2).
pub fn build_outbound_comment(
    config: &WriteBackConfig,
    trigger: ActionTriggerEvent,
    action_kind: ExternalActionKind,
    external_note: Option<&str>,
    commit_sha: Option<&str>,
) -> Result<String, ExternalNoteError> {
    if config.comment_style == CommentStyle::AgentNoteOrFixed
        && let Some(raw_note) = external_note
    {
        return validate_external_note(raw_note);
    }
    let fallback = fixed_fallback_comment(trigger, action_kind, commit_sha);
    validate_external_note(&fallback)
}

fn map_core_violation(violation: PublicSafetyViolation) -> ExternalNoteError {
    match violation {
        PublicSafetyViolation::Empty => ExternalNoteError::Empty,
        PublicSafetyViolation::TooLong { bytes, max_bytes } => {
            ExternalNoteError::TooLong { bytes, max_bytes }
        }
        PublicSafetyViolation::InternalHostOrPath(pat) => {
            ExternalNoteError::InternalHostOrPath(pat)
        }
        PublicSafetyViolation::RawCredentialDetected => ExternalNoteError::RawCredentialDetected,
    }
}

fn check_extra_internal_patterns(text: &str) -> Result<(), ExternalNoteError> {
    let lower = text.to_ascii_lowercase();
    for forbidden in EXTRA_FORBIDDEN_SUBSTRINGS {
        if lower.contains(forbidden) {
            return Err(ExternalNoteError::InternalHostOrPath(forbidden));
        }
    }
    if contains_word_boundary(&lower, "localhost") {
        return Err(ExternalNoteError::InternalHostOrPath("localhost"));
    }
    Ok(())
}

fn contains_word_boundary(haystack: &str, needle: &str) -> bool {
    haystack
        .split(|ch: char| !ch.is_ascii_alphanumeric())
        .any(|token| token == needle)
}

const EXEMPT_EXACT_KEYS: [&str; 18] = [
    "UTF-8", "UTF-16", "UTF-32", "SHA-1", "SHA-256", "SHA-384", "SHA-512", "HTTP-2", "HTTP-3",
    "TLS-1", "ISO-8601", "AES-128", "AES-256", "ED-25519", "HTML-5", "CSS-3", "SQL-92", "BCP-47",
];

const EXEMPT_NUMERIC_PREFIXES: [&str; 5] = ["RFC-", "CVE-", "POSIX-", "IEEE-", "PKCS-"];

/// Detect internal Checklist keys matching `[A-Z]{2,10}-([ET])?[0-9]+` at word boundaries,
/// exempting standard public technical acronyms (`UTF-8`, `SHA-256`, `RFC-*`, `CVE-*`, etc.).
fn find_internal_ticket_key(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    for idx in 0..bytes.len() {
        let before_ok = idx == 0 || !bytes[idx - 1].is_ascii_alphanumeric();
        if before_ok
            && bytes[idx].is_ascii_uppercase()
            && let Some(candidate) = parse_key_at(text, idx)
            && !is_exempt_technical_key(candidate)
        {
            return Some(candidate.to_owned());
        }
    }
    None
}

fn is_exempt_technical_key(candidate: &str) -> bool {
    if EXEMPT_EXACT_KEYS.contains(&candidate) {
        return true;
    }
    EXEMPT_NUMERIC_PREFIXES.iter().any(|prefix| {
        candidate
            .strip_prefix(prefix)
            .is_some_and(|rest| !rest.is_empty() && rest.bytes().all(|b| b.is_ascii_digit()))
    })
}

fn parse_key_at(text: &str, start: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut pos = start;
    while pos < bytes.len() && bytes[pos].is_ascii_uppercase() {
        pos += 1;
    }
    let prefix_len = pos - start;
    if !(2..=10).contains(&prefix_len) || bytes.get(pos) != Some(&b'-') {
        return None;
    }
    pos += 1;
    if matches!(bytes.get(pos), Some(b'E' | b'T')) {
        pos += 1;
    }
    let digits_start = pos;
    while pos < bytes.len() && bytes[pos].is_ascii_digit() {
        pos += 1;
    }
    let has_digits = pos > digits_start;
    let after_ok = pos == bytes.len() || !bytes[pos].is_ascii_alphanumeric();
    (has_digits && after_ok).then_some(&text[start..pos])
}

fn sanitize_short_sha(commit_sha: Option<&str>) -> Option<String> {
    let raw = commit_sha?.trim();
    if raw.len() < 7 || raw.len() > 64 || !raw.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    Some(raw[..7].to_ascii_lowercase())
}
