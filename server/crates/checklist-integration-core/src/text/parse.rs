//! Public-safety validation, raw-credential detection and Markdown issue-form parsing (§4.2, §6.2, §7.1).

use std::collections::BTreeMap;

use crate::text::EXTERNAL_NOTE_MAX_BYTES;

/// Reasons a candidate outbound `external_note` or comment fails public-safety validation (§6.2).
#[derive(Clone, Debug, Eq, PartialEq)]
pub enum PublicSafetyViolation {
    Empty,
    TooLong { bytes: usize, max_bytes: usize },
    InternalHostOrPath(&'static str),
    RawCredentialDetected,
}

/// Validate that an outbound comment or `external_note` is public-safe (§6.2).
pub fn validate_public_safe_comment(text: &str) -> Result<(), PublicSafetyViolation> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err(PublicSafetyViolation::Empty);
    }
    if text.len() > EXTERNAL_NOTE_MAX_BYTES {
        return Err(PublicSafetyViolation::TooLong {
            bytes: text.len(),
            max_bytes: EXTERNAL_NOTE_MAX_BYTES,
        });
    }
    if contains_raw_credential(text) {
        return Err(PublicSafetyViolation::RawCredentialDetected);
    }
    let lower = text.to_ascii_lowercase();
    for forbidden in [
        ".home.arpa",
        "http://localhost",
        "https://localhost",
        "127.0.0.1",
        "/workspaces/",
        "/users/",
        "/srv/ai/",
    ] {
        if lower.contains(forbidden) {
            return Err(PublicSafetyViolation::InternalHostOrPath(forbidden));
        }
    }
    if has_boundary_prefix(&lower, "localhost:", u8::is_ascii_digit) {
        return Err(PublicSafetyViolation::InternalHostOrPath("localhost:"));
    }
    Ok(())
}

/// Detect raw external token or private-key shapes in MCP arguments or notes (§7.1 #3).
pub fn contains_raw_credential(text: &str) -> bool {
    let lower = text.to_ascii_lowercase();
    if has_known_secret_prefix(text)
        || has_boundary_prefix(&lower, "bearer", u8::is_ascii_whitespace)
        || has_private_key_header(text)
    {
        return true;
    }
    text.split(|ch: char| !ch.is_ascii_alphanumeric() && ch != '_')
        .any(is_long_hex_token)
}

fn has_known_secret_prefix(text: &str) -> bool {
    ["ghp_", "github_pat_", "gho_", "ghs_", "sntrys_", "sntryu_"]
        .iter()
        .any(|prefix| text.contains(prefix))
}

fn has_boundary_prefix(lower: &str, needle: &str, next_ok: fn(&u8) -> bool) -> bool {
    let bytes = lower.as_bytes();
    let mut offset = 0;
    while let Some(pos) = lower[offset..].find(needle) {
        let start = offset + pos;
        let boundary_ok = start == 0 || !bytes[start - 1].is_ascii_alphanumeric();
        let after = start + needle.len();
        if boundary_ok && bytes.get(after).is_some_and(next_ok) {
            return true;
        }
        offset = after;
    }
    false
}

fn has_private_key_header(text: &str) -> bool {
    let Some((_, after_begin)) = text.split_once("-----BEGIN ") else {
        return false;
    };
    after_begin.contains("PRIVATE KEY-----")
}

fn is_long_hex_token(token: &str) -> bool {
    token.len() >= 40 && token.bytes().all(|b| b.is_ascii_hexdigit())
}

/// Parse GitHub/Gitea Markdown issue-form sections (`### Heading` / `## Heading`) into lowercase keys (§4.2).
pub fn parse_issue_form_sections(markdown: &str) -> BTreeMap<String, String> {
    let mut sections: BTreeMap<String, String> = BTreeMap::new();
    let mut current_key: Option<String> = None;
    let mut current_lines: Vec<&str> = Vec::new();
    let mut in_fence = false;
    for line in markdown.lines() {
        let trimmed = line.trim();
        if trimmed.starts_with("```") || trimmed.starts_with("~~~") {
            in_fence = !in_fence;
            current_lines.push(line);
            continue;
        }
        if !in_fence && let Some(heading) = parse_section_heading(trimmed) {
            flush_section(&mut sections, current_key.take(), &mut current_lines);
            current_key = Some(heading);
            continue;
        }
        current_lines.push(line);
    }
    flush_section(&mut sections, current_key, &mut current_lines);
    sections
}

fn parse_section_heading(trimmed: &str) -> Option<String> {
    let rest = trimmed
        .strip_prefix("### ")
        .or_else(|| trimmed.strip_prefix("## "))?;
    let normalized = rest.trim().trim_end_matches(':').to_ascii_lowercase();
    (!normalized.is_empty()).then_some(normalized)
}

fn flush_section(
    sections: &mut BTreeMap<String, String>,
    key: Option<String>,
    lines: &mut Vec<&str>,
) {
    let body = lines.join("\n").trim().to_owned();
    lines.clear();
    if let Some(key) = key
        && !body.is_empty()
        && !body.eq_ignore_ascii_case("_No response_")
    {
        sections.entry(key).or_insert(body);
    }
}
