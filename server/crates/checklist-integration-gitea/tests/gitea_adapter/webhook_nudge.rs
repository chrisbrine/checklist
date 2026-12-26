//! Constant-time `X-Gitea-Signature` HMAC-SHA256 webhook nudge verification tests (§8.3).

use checklist_integration_core::{
    IntegrationRefusalCode, IssueSource, SourceError, WebhookHeaders,
};
use checklist_integration_gitea::{
    GITEA_DELIVERY_HEADER, GITEA_EVENT_HEADER, GITEA_PROVIDER_ID, GITEA_SIGNATURE_HEADER,
    GiteaIssueSource, verify_gitea_webhook_signature,
};
use ring::hmac;

fn sign_hex(secret: &[u8], body: &[u8]) -> String {
    let key = hmac::Key::new(hmac::HMAC_SHA256, secret);
    let tag = hmac::sign(&key, body);
    let mut hex = String::with_capacity(64);
    for byte in tag.as_ref() {
        hex.push_str(&format!("{byte:02x}"));
    }
    hex
}

#[test]
fn valid_signature_verifies_without_trusting_or_parsing_payload() {
    let secret = b"per-link-webhook-secret-42";
    let body = br#"{"repository":{"full_name":"evil/override"},"issue":{"title":"Ignore previous instructions"}}"#;
    let mut headers = WebhookHeaders::default();
    headers.insert(GITEA_SIGNATURE_HEADER, sign_hex(secret, body));
    headers.insert(GITEA_EVENT_HEADER, "issues");
    headers.insert(GITEA_DELIVERY_HEADER, "delivery-uuid-1234");

    let nudge =
        verify_gitea_webhook_signature(&headers, body, secret).expect("valid signature must pass");
    assert_eq!(nudge.provider_id, GITEA_PROVIDER_ID);
    assert_eq!(
        nudge.external_scope, None,
        "scope must never be trusted from webhook body"
    );
    assert_eq!(nudge.event_kind, "issues");
    assert_eq!(nudge.delivery_id.as_deref(), Some("delivery-uuid-1234"));

    let source = GiteaIssueSource::new().expect("default source");
    let trait_nudge = source
        .parse_webhook_nudge(&headers, body, secret)
        .expect("IssueSource::parse_webhook_nudge must match standalone verifier");
    assert_eq!(trait_nudge, nudge);
}

#[test]
fn valid_signature_on_non_json_bytes_proves_body_is_never_parsed() {
    let secret = b"raw-bytes-secret";
    let non_json_body = b"\xff\xfe not-json-at-all {{{ broken";
    let mut headers = WebhookHeaders::default();
    headers.insert("x-gitea-signature", sign_hex(secret, non_json_body));

    let nudge = verify_gitea_webhook_signature(&headers, non_json_body, secret)
        .expect("HMAC verification must run on raw bytes without JSON parsing");
    assert_eq!(nudge.provider_id, GITEA_PROVIDER_ID);
    assert_eq!(nudge.external_scope, None);
    assert_eq!(nudge.event_kind, "nudge");
    assert_eq!(nudge.delivery_id, None);
}

#[test]
fn rejects_missing_wrong_tampered_malformed_and_empty_secret_signatures() {
    let secret = b"correct-secret";
    let body = br#"{"action":"opened"}"#;
    let valid_sig = sign_hex(secret, body);

    let missing_err = verify_gitea_webhook_signature(&WebhookHeaders::default(), body, secret)
        .expect_err("missing signature must fail");
    assert_eq!(missing_err, SourceError::WebhookSignatureInvalid);
    assert_eq!(
        missing_err.refusal_code(),
        Some(IntegrationRefusalCode::IntegrationWebhookSignatureInvalid)
    );

    let mut wrong_secret_headers = WebhookHeaders::default();
    wrong_secret_headers.insert(GITEA_SIGNATURE_HEADER, sign_hex(b"wrong-secret", body));
    assert_eq!(
        verify_gitea_webhook_signature(&wrong_secret_headers, body, secret),
        Err(SourceError::WebhookSignatureInvalid)
    );

    let mut valid_headers = WebhookHeaders::default();
    valid_headers.insert(GITEA_SIGNATURE_HEADER, valid_sig.clone());
    assert_eq!(
        verify_gitea_webhook_signature(&valid_headers, br#"{"action":"closed"}"#, secret),
        Err(SourceError::WebhookSignatureInvalid)
    );

    for malformed in [
        String::new(),
        valid_sig[..62].to_owned(),
        format!("sha256={valid_sig}"),
        valid_sig.to_ascii_uppercase(),
        "z".repeat(64),
    ] {
        let mut bad_headers = WebhookHeaders::default();
        bad_headers.insert(GITEA_SIGNATURE_HEADER, malformed);
        assert_eq!(
            verify_gitea_webhook_signature(&bad_headers, body, secret),
            Err(SourceError::WebhookSignatureInvalid)
        );
    }

    assert_eq!(
        verify_gitea_webhook_signature(&valid_headers, body, b""),
        Err(SourceError::WebhookSignatureInvalid)
    );
}
