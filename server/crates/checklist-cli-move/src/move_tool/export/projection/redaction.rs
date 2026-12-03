use super::Projection;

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

fn live_locator(s: &str) -> bool {
    let text = s.trim_start();
    let lower = text.to_ascii_lowercase();
    lower.starts_with("file://")
        || lower.starts_with("data:")
        || lower.starts_with("bearer ")
        || lower.contains("?x-amz-")
        || lower.contains("&x-amz-")
        || lower.contains("?x-goog-")
        || lower.contains("&x-goog-")
        || lower.contains("?signature=")
        || lower.contains("&signature=")
        || lower.contains("?access_token=")
        || lower.contains("&access_token=")
}

pub(super) fn unsafe_locator(name: &str, schema: Projection, text: &str) -> bool {
    if name == "stored_path" {
        // This Swift deletion field is historical provenance. A safe relative
        // spelling can stay; absolute or traversal spellings confer no authority.
        return text.is_empty() || super::super::paths::parts(text).is_err() || live_locator(text);
    }
    let locator = matches!(
        name,
        "path"
            | "relative_path"
            | "relativePath"
            | "source_locator"
            | "locator"
            | "file_path"
            | "local_path"
            | "root_path"
            | "output_path"
            | "source_root"
            | "snapshot_path"
            | "icon_path"
            | "preview_path"
            | "url"
            | "href"
    );
    locator
        && (live_locator(text)
            || (text.trim_start().starts_with('/')
                && (matches!(schema, Projection::Command | Projection::Backup)
                    || matches!(
                        name,
                        "relative_path"
                            | "relativePath"
                            | "local_path"
                            | "root_path"
                            | "source_root"
                    ))))
}
