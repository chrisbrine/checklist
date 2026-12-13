use super::super::rotation::rotation_fenced;

use super::*;

#[test]
fn mac_pairing_logs_only_the_failure_kind() {
    assert_eq!(
        failure(&ClientError::Invalid("Mac pairing fence failed")),
        "invalid: Mac pairing fence failed"
    );
    assert_eq!(
        failure(&ClientError::Network),
        "network (connect or TLS trust)"
    );
    assert_eq!(
        failure(&ClientError::Protocol("invalid challenge")),
        "decode or protocol: invalid challenge"
    );
    assert_eq!(
        failure(&ClientError::Unknown(Uuid::new_v4())),
        "outcome unknown"
    );
}

#[tokio::test]
async fn server_check_separates_tls_from_connect() {
    assert_eq!(
        authority("https://checklist.example:8443").as_deref(),
        Some("checklist.example:8443")
    );
    assert_eq!(
        authority("https://checklist.example").as_deref(),
        Some("checklist.example:443")
    );
    let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
    let open = listener.local_addr().unwrap().to_string();
    assert!(transport_kind(Some(open)).await.starts_with("TLS trust"));
    drop(listener);
    // Port 0 never accepts a connection; a closed ephemeral port can be reused by a parallel test.
    assert_eq!(transport_kind(Some("127.0.0.1:0".into())).await, "connect");
    assert_eq!(transport_kind(None).await, "connect");
}

#[test]
fn mac_pairing_rejects_unknown_fields_nil_ids_and_invalid_codes() {
    let input = json!({"approval_id":Uuid::new_v4(),"code":"a".repeat(43)});
    assert!(Approval::parse(&serde_json::to_vec(&input).unwrap()).is_ok());
    for (key, value) in [
        ("approval_id", json!(Uuid::nil())),
        ("code", json!("a".repeat(42))),
        ("extra", json!(true)),
    ] {
        let mut invalid = input.clone();
        invalid[key] = value;
        assert!(Approval::parse(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
}

#[test]
fn mac_pairing_fences_an_uncertain_exchange_and_recovers_a_persisted_pair() {
    let missing = || io::Error::from(io::ErrorKind::NotFound);
    let origin = "https://checklist.example";
    assert!(!pairing_status(Err(missing()), Err(missing()), origin).unwrap());
    let (approval_id, command_id) = (Uuid::new_v4(), Uuid::new_v4());
    let pending = || {
        Ok(Attempt::Pending {
            approval_id,
            command_id,
        })
    };
    let refused = Ok(Attempt::Refused {
        approval_id,
        command_id,
    });
    assert!(!pairing_status(Err(missing()), refused, origin).unwrap());
    let uncertain = pairing_status(Err(missing()), pending(), origin).unwrap_err();
    assert_eq!(uncertain.to_string(), reconcile().to_string());
    let saved = Saved {
        origin: origin.into(),
        expires_at: 0,
        credentials: Some(json!({})),
    };
    assert!(pairing_status(Ok(saved), pending(), origin).unwrap());
    let fenced = |origin: &str| {
        Ok(Saved {
            origin: origin.into(),
            expires_at: 1,
            credentials: None,
        })
    };
    let error = pairing_status(fenced(origin), pending(), origin).unwrap_err();
    assert_eq!(error.to_string(), rotation_fenced().to_string());
    let wrong = pairing_status(fenced("https://other.example"), pending(), origin).unwrap_err();
    assert_eq!(wrong.to_string(), reconcile().to_string());
}

#[test]
fn missing_credential_field_is_not_a_rotation_fence() {
    let mut record = json!({"origin":"https://example.test","expires_at":1});
    assert!(serde_json::from_value::<Saved>(record.clone()).is_err());
    record["credentials"] = json!(null);
    assert!(
        serde_json::from_value::<Saved>(record)
            .unwrap()
            .credentials
            .is_none()
    );
}
