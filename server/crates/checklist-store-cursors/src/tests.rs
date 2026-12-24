use super::*;

const TEST_KEY: [u8; 32] = [73; 32];
const ALT_KEY: [u8; 32] = [74; 32];

#[test]
fn payload_round_trip_is_opaque_and_enforces_binding_key_and_ttl() {
    let now = 1_797_800_000_i64;
    let payload = b"snapshot-anchor-v1";
    let token = seal_payload(payload, "scope-a", now, &TEST_KEY).expect("seal");
    assert!(!token.contains("snapshot"));
    assert!(!token.contains("scope-a"));

    assert_eq!(
        open_payload(&token, "scope-a", now, &TEST_KEY).expect("open exact"),
        payload
    );
    assert_eq!(
        open_payload(&token, "scope-a", now + 86_400, &TEST_KEY).expect("open at ttl edge"),
        payload
    );
    assert!(matches!(
        open_payload(&token, "scope-a", now + 86_401, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_payload(&token, "scope-a", now - 1, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_payload(&token, "scope-b", now, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_payload(&token, "scope-a", now, &ALT_KEY),
        Err(Error::CursorReset)
    ));
}

#[test]
fn payload_rejects_tampering_empty_tokens_and_oversized_input() {
    let now = 1_797_800_000_i64;
    let token = seal_payload(&[1, 2, 3, 4], "scope-a", now, &TEST_KEY).expect("seal");
    let mut tampered = token.as_bytes().to_vec();
    tampered[0] = if tampered[0] == b'A' { b'B' } else { b'A' };
    let tampered = String::from_utf8(tampered).expect("ascii");

    assert!(matches!(
        open_payload(&tampered, "scope-a", now, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_payload("", "scope-a", now, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    let oversized = vec![0_u8; MAX_PAYLOAD_BYTES + 1];
    assert!(matches!(
        seal_payload(&oversized, "scope-a", now, &TEST_KEY),
        Err(Error::Conflict)
    ));
}

#[test]
fn page_round_trip_rejects_expiry_and_mismatched_binding() {
    let now = 1_797_800_000_i64;
    let token = seal_page(42, "page-a", now, &TEST_KEY).expect("seal page");
    assert_eq!(token.len(), 59);
    assert_eq!(
        open_page(&token, "page-a", now, &TEST_KEY).expect("open"),
        42
    );
    assert!(matches!(
        open_page(&token, "page-b", now, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_page(&token, "page-a", now + 86_401, &TEST_KEY),
        Err(Error::CursorReset)
    ));
    assert!(matches!(
        open_page(&token, "page-a", now - 1, &TEST_KEY),
        Err(Error::CursorReset)
    ));
}
