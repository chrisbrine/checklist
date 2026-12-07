use super::*;

fn fixture() -> (BrokerBinding, ConversationProofTarget) {
    let generation = BrokerBinding::claude_desktop_worker_generation(
        "fixture-install",
        42,
        (501, 20),
        (10, 4),
        Some(8),
    )
    .unwrap();
    let binding = BrokerBinding {
        provider: "claude".into(),
        native_installation: "fixture-install".into(),
        conversation: generation.to_string(),
        subagent: None,
        parent_session: None,
        workspace_id: "fixture-workspace".into(),
        root_ref: "fixture-root".into(),
        root_fingerprint: Digest::canonical(&(
            "checklist-cli-workspace-v1",
            "fixture-root",
            u64::MAX.to_string(),
            "2",
        ))
        .unwrap(),
        binding_scope: "claude_desktop".into(),
        roles: BTreeSet::new(),
        capabilities: BTreeSet::new(),
    };
    let proof = ConversationProofTarget {
        worker_generation: generation,
        channel_pin: Digest::hash(b"channel"),
        native_target: Digest::hash(b"route"),
        delivery_attempt: Uuid::from_u128(1),
        reported_uuid: Some(Uuid::from_u128(2)),
        signed_location: None,
    };
    (binding, proof)
}

#[test]
fn conversation_proof_signed_location_binds_app_build_and_precise_workspace() {
    let (binding, legacy) = fixture();
    let legacy_wire = json!(&legacy);
    assert!(legacy_wire.get("signed_location").is_none());
    let enrollment = Digest::hash(b"enrollment");
    let original_digest = Digest::canonical(&json!({
        "enrollment":enrollment, "conversation_proof":legacy_wire
    }))
    .unwrap();
    assert_eq!(
        binding.conversation_proof_digest(enrollment, &legacy),
        Ok(original_digest)
    );

    let targets = [[3; 20], [4; 20]].map(|hash| {
        binding
            .conversation_proof_digest(
                enrollment,
                &legacy.clone().with_signed_location(hash, (u64::MAX, 2)),
            )
            .unwrap()
    });
    assert_ne!(targets[0], targets[1]);
    assert_ne!(targets[0], original_digest);
}

#[test]
fn conversation_proof_signed_location_rejects_unapproved_or_malformed_evidence() {
    let (binding, legacy) = fixture();
    let signed = legacy.with_signed_location([3; 20], (u64::MAX, 2));
    let mut no_report = signed.clone();
    no_report.reported_uuid = None;
    assert!(binding.validate_conversation_proof(&no_report).is_err());
    for (field, value) in [
        ("workspace_device", json!((u64::MAX - 1).to_string())),
        ("workspace_device", json!(u64::MAX)),
        ("workspace_inode", json!("3")),
        ("workspace_inode", json!("02")),
        ("workspace_inode", json!("0")),
        ("app_cdhash", json!("unverified")),
    ] {
        let mut wire = json!(&signed);
        wire["signed_location"][field] = value;
        let admitted = serde_json::from_value::<ConversationProofTarget>(wire)
            .is_ok_and(|proof| binding.validate_conversation_proof(&proof).is_ok());
        assert!(!admitted, "{field}");
    }
}
