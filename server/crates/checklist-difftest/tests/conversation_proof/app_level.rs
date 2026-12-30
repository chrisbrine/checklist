use super::*;

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_proof_backed_session_requires_fresh_native_proof() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let target = app_target();
    let envelope = issue(&f, &machine, &binding, &target).await;
    let initial = f
        .service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &binding, &envelope),
            Some(&target),
        )
        .await
        .unwrap();

    let mut plain = f
        .service
        .agent_challenge(&machine.access_token, &binding)
        .await
        .unwrap()
        .envelope;
    plain.command_id = Uuid::new_v4();
    error_code(
        f.service
            .enroll_agent(
                &machine.access_token,
                signed_enrollment(&key, &binding, &plain),
            )
            .await,
        "FORBIDDEN",
    );

    let mut legacy = target.clone();
    legacy.signed_location = None;
    legacy.delivery_attempt = Uuid::new_v4();
    let legacy_envelope = issue(&f, &machine, &binding, &legacy).await;
    error_code(
        f.service
            .enroll_agent_with_proof(
                &machine.access_token,
                signed_enrollment(&key, &binding, &legacy_envelope),
                Some(&legacy),
            )
            .await,
        "FORBIDDEN",
    );

    let mut next_target = target;
    next_target.delivery_attempt = Uuid::new_v4();
    let fresh = issue(&f, &machine, &binding, &next_target).await;
    let next = f
        .service
        .enroll_agent_with_proof(
            &machine.access_token,
            signed_enrollment(&key, &binding, &fresh),
            Some(&next_target),
        )
        .await
        .unwrap();
    assert_eq!(next.issuer_id, initial.issuer_id);
    assert_app_location(&f, &next.issuer_id, &binding, &next_target, &fresh.origin).await;
}

async fn assert_app_location(
    f: &Fixture,
    session: &str,
    binding: &BrokerBinding,
    target: &ConversationProofTarget,
    origin: &str,
) {
    let item = collision::roster_item(f, session).await;
    assert_eq!(item["proof_level"], "app_level");
    assert!(item["label"].as_str().unwrap().ends_with(" · App-level proof"));
    assert_eq!(item["reported_location"], json!({"conversation_uuid":target.reported_uuid}));
    assert_eq!(
        item["proven_location"],
        json!({
            "proof_level":"app_level",
            "binding":"exclusive_stdio",
            "method":"native_delivery",
            "server_origin":origin,
            "machine_id":MACHINE_ID,
            "provider":"claude",
            "workspace_id":binding.workspace_id,
            "root_ref":binding.root_ref,
            "native_installation":binding.native_installation,
            "worker_generation":binding.conversation,
            "app_cdhash":"1f".repeat(20),
            "workspace_device":APP_WORKSPACE.0.to_string(),
            "workspace_inode":APP_WORKSPACE.1.to_string(),
        })
    );
    let sessions = owner_sessions(f).await;
    assert!(
        sessions["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .any(|item| item["id"] == session && item["proof_level"] == "app_level")
    );
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_wrong_peer_thread_route_and_changed_grant() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let target = app_target();
    let envelope = issue(&f, &machine, &binding, &target).await;
    let sign = || signed_enrollment(&key, &binding, &envelope);
    let changed_build = target.clone().with_signed_location([32; 20], APP_WORKSPACE);
    let mut variants = [
        target.clone(),
        target.clone(),
        target.clone(),
        target.clone(),
        changed_build,
    ];
    variants[0].channel_pin = Digest::hash(b"sibling channel");
    variants[1].native_target = Digest::hash(b"sibling native target");
    variants[2].delivery_attempt = Uuid::new_v4();
    variants[3].worker_generation = worker_generation(2);
    let errors = ["FORBIDDEN", "FORBIDDEN", "FORBIDDEN", "INVALID_INPUT", "FORBIDDEN"];
    for (wrong, expected) in variants.into_iter().zip(errors) {
        error_code(
            f.service
                .enroll_agent_with_proof(&machine.access_token, sign(), Some(&wrong))
                .await,
            expected,
        );
    }
    error_code(f.service.enroll_agent(&machine.access_token, sign()).await, "FORBIDDEN");
    sqlx::query("UPDATE checklist.workspace_grants SET revision=revision+1 WHERE id=$1")
        .bind(&binding.workspace_id)
        .execute(&f.pool)
        .await
        .unwrap();
    error_code(
        f.service
            .enroll_agent_with_proof(&machine.access_token, sign(), Some(&target))
            .await,
        "FORBIDDEN",
    );
    let used: bool =
        sqlx::query_scalar("SELECT used_at IS NOT NULL FROM checklist.auth_challenges WHERE id=$1")
            .bind(envelope.challenge_id)
            .fetch_one(&f.pool)
            .await
            .unwrap();
    assert!(!used);
}

#[checklist_test_pg::pg_test]
async fn conversation_proof_l2_http_wire_returns_only_sealed_nonce() {
    let f = Fixture::new().await;
    let (key, machine, binding) = desktop_machine(&f).await;
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let origin = format!("http://{}", listener.local_addr().unwrap());
    let router = checklist_api_identity::identity::router(f.service.clone(), proof_projection, |name| {
        matches!(
            name,
            "settings_read"
                | "settings_write"
                | "session_inbox"
                | "history_list"
                | "human_request_answer"
        )
    });
    let server = tokio::spawn(async move { axum::serve(listener, router).await.unwrap() });
    let client = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap();
    let target = app_target();
    let challenge = client.post(format!("{origin}/v1/auth/agents/challenge"))
        .bearer_auth(&machine.access_token)
        .header("content-type", "application/json")
        .body(json!({"binding":binding,"conversation_proof":target,"opening_key":encode_secret(&TEST_KEY)}).to_string())
        .send().await.unwrap();
    assert_eq!(challenge.status(), 200);
    assert_eq!(challenge.headers()["cache-control"], "no-store");
    let value: Value = serde_json::from_slice(&challenge.bytes().await.unwrap()).unwrap();
    assert_eq!(value.as_object().unwrap().len(), 2);
    assert_eq!(value["envelope"]["challenge_nonce"], "");
    let proof = pending(value);
    let call = as_reply(proof.sealed_challenge());
    let (_, mut envelope) = proof
        .accept_reply(&mut call.as_bytes(), async || Ok(()))
        .await
        .unwrap();
    envelope.command_id = Uuid::new_v4();
    let enrolled = client.post(format!("{origin}/v1/auth/agents/enroll"))
        .bearer_auth(&machine.access_token)
        .header("content-type", "application/json")
        .body(json!({"conversation_proof":target,"enrollment":{
            "challenge_id":envelope.challenge_id,"command_id":envelope.command_id,"binding":binding,
            "signature":key.wire_signature(&envelope)
        }}).to_string()).send().await.unwrap();
    assert_eq!(enrolled.status(), 200);
    server.abort();
    assert!(server.await.unwrap_err().is_cancelled());
}
