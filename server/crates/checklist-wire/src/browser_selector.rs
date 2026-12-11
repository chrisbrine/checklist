//! Canonical route-safe project selectors for browser URLs.

const PREFIX: &str = "p1_";
const MAX_IDENTIFIER_BYTES: usize = 512;

pub fn identifier_valid(value: &str) -> bool {
    !value.is_empty() && value.len() <= MAX_IDENTIFIER_BYTES && !value.chars().any(char::is_control)
}

pub fn encode(project_id: &str) -> Option<String> {
    if !identifier_valid(project_id) {
        return None;
    }
    let mut out = String::with_capacity(PREFIX.len() + project_id.len() * 2);
    out.push_str(PREFIX);
    for byte in project_id.as_bytes() {
        out.push(hex_nibble(byte >> 4));
        out.push(hex_nibble(byte & 0x0f));
    }
    Some(out)
}

pub fn decode(selector: &str) -> Option<String> {
    let hex = selector.strip_prefix(PREFIX)?;
    if hex.is_empty() || hex.len() > MAX_IDENTIFIER_BYTES * 2 || !hex.len().is_multiple_of(2) {
        return None;
    }
    let mut bytes = Vec::with_capacity(hex.len() / 2);
    for pair in hex.as_bytes().chunks_exact(2) {
        bytes.push((nibble_value(pair[0])? << 4) | nibble_value(pair[1])?);
    }
    let decoded = String::from_utf8(bytes).ok()?;
    identifier_valid(&decoded).then_some(decoded)
}

pub fn valid(selector: &str) -> bool {
    decode(selector).is_some()
}

fn hex_nibble(value: u8) -> char {
    match value {
        0..=9 => (b'0' + value) as char,
        10..=15 => (b'a' + (value - 10)) as char,
        _ => unreachable!("nibble is always 0..16"),
    }
}

fn nibble_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_trips_valid_identifiers_and_rejects_non_canonical_selectors() {
        for id in [
            "project-identity",
            "project.dotted",
            "org.team/alpha beta",
            "..",
            "proj-β",
        ] {
            let selector = encode(id).expect("valid identifier");
            assert!(selector.starts_with(PREFIX));
            assert!(
                selector[PREFIX.len()..]
                    .bytes()
                    .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            );
            assert!(valid(&selector));
            assert_eq!(decode(&selector).as_deref(), Some(id));
        }
        assert!(encode("").is_none());
        assert!(encode("bad\nid").is_none());
        assert!(encode(&"a".repeat(MAX_IDENTIFIER_BYTES + 1)).is_none());
        for bad in [
            "",
            "project-identity",
            "p1_",
            "p1_a",
            "p1_41",
            "p1_4A",
            "p1_ff",
            "p1_0a",
        ] {
            let expected = bad == "p1_41";
            assert_eq!(valid(bad), expected, "{bad}");
        }
    }
}
