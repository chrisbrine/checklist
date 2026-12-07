use super::Projection;
use serde::Deserialize;
use std::sync::LazyLock;

#[derive(Deserialize)]
struct Rules {
    whitespace: String,
    controls: Vec<(char, char)>,
    locators: Vec<String>,
    absolute_private: Vec<String>,
    live_prefixes: Vec<String>,
    query_separators: Vec<char>,
    query_prefixes: Vec<String>,
    component_bytes: usize,
}

static RULES: LazyLock<Rules> = LazyLock::new(|| {
    serde_json::from_str(include_str!("../redaction.json")).expect("valid move redaction rules")
});

pub(super) fn whitespace(ch: char) -> bool {
    RULES.whitespace.contains(ch)
}

pub(super) fn control(ch: char) -> bool {
    RULES
        .controls
        .iter()
        .any(|&(first, last)| (first..=last).contains(&ch))
}

pub(super) fn normalize_key(key: &str) -> String {
    key.chars()
        .filter(char::is_ascii_alphanumeric)
        .map(|ch| ch.to_ascii_lowercase())
        .collect()
}

pub(super) fn capability(key: &str) -> bool {
    const SUFFIXES: &[&str] = &[
        "cursor",
        "cursors",
        "token",
        "tokenhash",
        "bookmark",
        "secret",
        "password",
        "privatekey",
        "signedurl",
        "capability",
        "callback",
        "handle",
        "authorizationheader",
        "apikey",
        "signingkey",
        "credentials",
        "credential",
        "secretkey",
        "bearermaterial",
    ];
    SUFFIXES.iter().any(|suffix| key.ends_with(suffix)) || sensitive_field_name(key)
}

fn sensitive_field_name(key: &str) -> bool {
    matches!(
        key,
        "accesskey"
            | "accesskeyid"
            | "sessionkey"
            | "cursorkey"
            | "cursorsealkey"
            | "verifierkey"
            | "pairingkey"
            | "credentials"
            | "credential"
            | "environment"
            | "env"
            | "headers"
            | "bearer"
            | "auth"
            | "authorization"
            | "stagingid"
            | "stagingpath"
            | "uploadurl"
            | "downloadurl"
            | "readurl"
            | "uploadheaders"
            | "localurl"
            | "securityscopedurl"
            | "fileurl"
            | "ownerkey"
            | "newtoken"
            | "base64"
            | "bytesbase64"
            | "contentbase64"
            | "inlinebytes"
            | "filebytes"
            | "objectbytesbase64"
            | "plaintext"
            | "encodedbytes"
            | "eventcursor"
            | "accesscursor"
            | "nextcursor"
            | "cursor"
            | "contentbytes"
            | "binary"
            | "ownerproof"
            | "ownersignature"
            | "bootstrapkey"
            | "socketpath"
            | "capabilities"
            | "pairing"
            | "challenge"
            | "sessioncredential"
            | "workspacebookmark"
            | "localcapabilities"
            | "bearermaterial"
            | "accesssecret"
            | "capabilitydigest"
            | "nonce"
            | "recoverykey"
            | "enrollmentsecret"
    )
}

pub(super) fn contains_swift_capability(text: &str) -> bool {
    if !text.as_bytes().contains(&b'.') {
        return false;
    }
    // SealedCursor uses a fixed 49-byte payload with a 12-byte nonce and
    // 16-byte tag. MediaQueryCursor uses ordinary base64 with variable JSON
    // of at least two bytes. The observed context/type and read version
    // tokens encode one HMAC-SHA256 with a trailing base64 pad character.
    for (prefix, width, tail) in [
        ("c1.", 103, b"-_".as_slice()),
        ("ml1.", 40, b"+/"),
        ("mc1.", 43, b"+/"),
        ("mt1.", 43, b"+/"),
        ("r2.", 43, b"+/"),
    ] {
        if text.match_indices(prefix).any(|(start, _)| {
            let payload = &text.as_bytes()[start + prefix.len()..];
            let padded = matches!(prefix, "mc1." | "mt1." | "r2.");
            (!padded || payload.get(width) == Some(&b'='))
                && payload.get(..width).is_some_and(|part| {
                    part.iter()
                        .all(|byte| byte.is_ascii_alphanumeric() || tail.contains(byte))
                })
        }) {
            return true;
        }
    }
    false
}

pub(super) fn unsafe_locator(name: &str, schema: Projection, value: &str) -> bool {
    let text = value.trim_start_matches(whitespace).to_ascii_lowercase();
    if name == "stored_path" {
        return live_locator(&text) || value.split('/').any(unsafe_component);
    }
    RULES.locators.iter().any(|field| field == name)
        && (live_locator(&text)
            || (text.starts_with('/')
                && (matches!(schema, Projection::Command | Projection::Backup)
                    || RULES.absolute_private.iter().any(|field| field == name))))
}

fn unsafe_component(part: &str) -> bool {
    matches!(part, "" | "." | "..") || part.len() > RULES.component_bytes || part.contains('\0')
}

fn live_locator(text: &str) -> bool {
    RULES
        .live_prefixes
        .iter()
        .any(|prefix| text.starts_with(prefix))
        || text
            .match_indices(|ch| RULES.query_separators.contains(&ch))
            .any(|(start, sep)| {
                RULES
                    .query_prefixes
                    .iter()
                    .any(|prefix| text[start + sep.len()..].starts_with(prefix))
            })
}

#[cfg(test)]
#[path = "redaction_tests.rs"]
mod tests;
