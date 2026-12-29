use checklist_client_transport::{
    encode_hex,
    health::{Endpoint, Trust},
};

#[test]
fn encodes_lowercase_hex_and_validates_health_pem_roots() {
    assert_eq!(encode_hex(&[]), "");
    assert_eq!(encode_hex(&[0x00, 0x0a, 0x7f, 0xff]), "000a7fff");
    assert!(Endpoint::new("https://example.test", Trust::PemRoots(b"not a pem")).is_err());
    assert!(Endpoint::new("http://127.0.0.1:8080", Trust::PemRoots(b"anything")).is_err());
    assert!(Endpoint::new("http://127.0.0.1:8080", Trust::Platform).is_ok());
}
