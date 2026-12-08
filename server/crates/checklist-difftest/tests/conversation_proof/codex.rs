use super::*;

#[tokio::test]
async fn conversation_proof_l2_codex_thread_sessions_keep_distinct_enrollments() {
    let f = Fixture::new().await;
    let binding = BrokerBinding {
        provider: "codex".into(),
        binding_scope: "codex_desktop".into(),
        conversation: Uuid::new_v4().to_string(),
        ..native_binding()
    };
    let (key, machine, binding) = desktop_machine_with_binding(&f, binding).await;
    let target = target(worker_generation(1)).with_signed_location([31; 20], APP_WORKSPACE);
    let envelope = issue(&f, &machine, &binding, &target).await;
    let sibling = BrokerBinding {
        conversation: Uuid::new_v4().to_string(),
        ..binding.clone()
    };
    let wrong = f
        .service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &sibling, &envelope),
            Some(&target),
        )
        .await;
    error_code(wrong, "FORBIDDEN");
    let first = enroll(&f, &key, &machine, &binding, &target, &envelope).await;
    let mut next = target.clone();
    next.delivery_attempt = Uuid::new_v4();
    let second_proof = issue(&f, &machine, &sibling, &next).await;
    let second = enroll(&f, &key, &machine, &sibling, &next, &second_proof).await;
    assert_ne!(first.issuer_id, second.issuer_id);
    assert_projection(&f, &first.issuer_id, &second.issuer_id).await;
    assert_requires_proof(&f, &key, &machine, &binding).await;
}

async fn enroll(
    f: &Fixture,
    key: &Key,
    machine: &Credentials,
    binding: &BrokerBinding,
    target: &ConversationProofTarget,
    envelope: &Envelope,
) -> Credentials {
    f.service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(key, binding, envelope),
            Some(target),
        )
        .await
        .unwrap()
}

async fn assert_projection(f: &Fixture, first: &str, second: &str) {
    let sessions = f
        .service
        .session_list(
            &f.owner.access_token,
            fixtures::PROJECT,
            &json!({}),
            &checklist_store_activity_service::activity::CursorKey::new(1, [1; 32]),
        )
        .await
        .unwrap();
    for id in [first, second] {
        let row = sessions["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .find(|row| row["id"] == id)
            .unwrap();
        assert_eq!(row["proof_level"], "app_level");
        assert_eq!(row["binding"], "host_thread_meta");
        let roster = collision::roster_item(f, id).await;
        assert_eq!(roster["proven_location"]["binding"], "host_thread_meta");
        assert!(roster["reported_location"].is_null());
    }
}

async fn assert_requires_proof(
    f: &Fixture,
    key: &Key,
    machine: &Credentials,
    binding: &BrokerBinding,
) {
    let mut plain = f
        .service
        .agent_challenge(&machine.access_token, binding)
        .await
        .unwrap()
        .envelope;
    plain.command_id = Uuid::new_v4();
    error_code(
        f.service
            .enroll_agent(
                &machine.access_token,
                signed_enrollment(key, binding, &plain),
            )
            .await,
        "FORBIDDEN",
    );
}
