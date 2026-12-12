use super::*;

#[test]
fn all_projects_opt_in_preserves_the_legacy_machine_approval_digest() {
    let mut wire = json!({"providers":["codex"],"workspaces":[]});
    let legacy = Digest::canonical(&wire).unwrap();
    for value in [None, Some(false), Some(true)] {
        if let Some(enabled) = value {
            wire["all_projects"] = json!(enabled);
        }
        let approval: MachineApproval = serde_json::from_value(wire.clone()).unwrap();
        assert_eq!(approval.all_projects, value.unwrap_or(false));
        assert_eq!(
            Digest::canonical(&approval).unwrap() == legacy,
            !approval.all_projects
        );
        assert_eq!(
            json!(approval)["all_projects"].as_bool(),
            value.filter(|enabled| *enabled)
        );
    }
}

#[test]
fn machine_host_metadata_has_closed_values_and_preserves_legacy_approval() {
    let legacy = json!({"providers":["codex"],"workspaces":[]});
    let mut approval: MachineApproval = serde_json::from_value(legacy.clone()).unwrap();
    assert!(approval.host.is_none());
    assert_eq!(json!(approval), legacy);

    let id = Uuid::new_v4();
    approval.host = Some(MachineHost {
        computer_id: id,
        name: " Synthetic host ".to_owned(),
        platform: MachinePlatform::Macos,
    });
    assert!(approval.validate().is_ok());
    assert_eq!(
        json!(approval)["host"],
        json!({"computer_id":id,"name":" Synthetic host ","platform":"macos"})
    );

    for invalid in ["", "  ", "\u{2003}", "Synthetic\nhost", &"x".repeat(129)] {
        approval.host.as_mut().unwrap().name = invalid.to_owned();
        assert!(approval.validate().is_err());
    }
    let mut wire = json!(approval);
    wire["host"]["platform"] = json!("darwin");
    assert!(serde_json::from_value::<MachineApproval>(wire).is_err());
    let host = approval.host.as_mut().unwrap();
    host.computer_id = Uuid::nil();
    host.name = "Synthetic host".to_owned();
    assert!(approval.validate().is_err());
}

#[test]
fn full_is_a_canonical_worker_only_capability() {
    let (mut binding, _) = fixture();
    binding.capabilities.insert(FULL_AGENT_CAPABILITY.into());
    let wire = json!(&binding);
    assert_eq!(wire["capabilities"], json!(["full"]));
    assert!(capabilities_valid(&binding.capabilities));
    assert!(capability_allows(
        &binding.capabilities,
        "future_worker_tool",
        true
    ));
    assert!(!capability_allows(
        &binding.capabilities,
        "owner_answer",
        false
    ));
    assert!(!capability_allows(&binding.capabilities, "full", true));
    let decoded: BrokerBinding = serde_json::from_value(wire).unwrap();
    assert_eq!(decoded.capabilities, binding.capabilities);
    assert_eq!(
        Digest::canonical(&decoded).unwrap(),
        Digest::canonical(&binding).unwrap()
    );

    binding.capabilities.insert("task_get".into());
    assert!(!capabilities_valid(&binding.capabilities));
    assert!(!capability_allows(&binding.capabilities, "task_get", true));
}

#[test]
fn duplicate_wire_capabilities_are_rejected_and_explicit_size_is_uncapped() {
    let (mut binding, _) = fixture();
    binding.capabilities = (0..140).map(|index| format!("known_{index}")).collect();
    assert!(capabilities_valid(&binding.capabilities));
    assert!(capability_allows(&binding.capabilities, "known_139", false));
    assert!(!capability_allows(&binding.capabilities, "unknown", true));

    let mut wire = json!(&binding);
    for caps in [json!(["full", "full"]), json!(["known_1", "known_1"])] {
        wire["capabilities"] = caps;
        assert!(serde_json::from_value::<BrokerBinding>(wire.clone()).is_err());
    }
}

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
