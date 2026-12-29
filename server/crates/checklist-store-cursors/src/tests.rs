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

#[test]
fn cached_cipher_key_matches_stateless_wire_format() {
    let now = 1_797_800_000_i64;
    let bucket = now - (now % 3600);
    let cached = CipherKey::new(&TEST_KEY);
    let alt = CipherKey::new(&ALT_KEY);

    let stable_page = cached.seal_stable_page(99, "stream-a", bucket).unwrap();
    assert_eq!(
        stable_page,
        seal_stable_page(99, "stream-a", bucket, &TEST_KEY).unwrap()
    );
    assert_eq!(cached.open_page(&stable_page, "stream-a", now).unwrap(), 99);
    assert_eq!(
        open_page(&stable_page, "stream-a", now, &TEST_KEY).unwrap(),
        99
    );
    assert!(alt.open_page(&stable_page, "stream-a", now).is_err());

    let page = cached.seal_page(200, "stream-a", now).unwrap();
    assert_eq!(page.len(), 59);
    assert_eq!(cached.open_page(&page, "stream-a", now).unwrap(), 200);
    assert_eq!(open_page(&page, "stream-a", now, &TEST_KEY).unwrap(), 200);

    let stable_payload = cached
        .seal_stable_payload(b"keyset-v1", "scope-a", bucket)
        .unwrap();
    assert_eq!(
        stable_payload,
        seal_stable_payload(b"keyset-v1", "scope-a", bucket, &TEST_KEY).unwrap()
    );
    assert_eq!(
        cached
            .open_payload(&stable_payload, "scope-a", now)
            .unwrap(),
        b"keyset-v1"
    );

    let payload = cached.seal_payload(b"cursor-v2", "scope-b", now).unwrap();
    assert_eq!(
        open_payload(&payload, "scope-b", now, &TEST_KEY).unwrap(),
        b"cursor-v2"
    );
    assert_eq!(
        cached.open_payload(&payload, "scope-b", now).unwrap(),
        b"cursor-v2"
    );
}
