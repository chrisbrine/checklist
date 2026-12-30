#[checklist_test_pg::pg_test]
async fn grants_intersect_workspace_machine_session_project_and_role() {
    let f = Fixture::new().await;
    let (key, machine) = f.machine(Permission::Read).await;
    let binding = native_binding();
    let mut changed = binding.clone();
    changed.provider = "claude".to_owned();
    error_code(
        f.service
            .agent_challenge(&machine.access_token, &changed)
            .await,
        "FORBIDDEN",
    );
    changed = binding.clone();
    changed.root_ref = "other-root".to_owned();
    error_code(
        f.service
            .agent_challenge(&machine.access_token, &changed)
            .await,
        "FORBIDDEN",
    );
    let agent = f.agent(&key, &machine, &binding).await;
    assert_agent_read_authority(&f, &agent).await;
    assert_agent_grant_revocation(&f, &agent).await;
}

async fn assert_agent_read_authority(f: &Fixture, agent: &Credentials) {
    let read = async |_: &mut PgConnection| Ok(3);
    assert_eq!(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, READ, read)
            .await
            .expect("allowed read"),
        3
    );
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, OTHER_PROJECT, READ, read)
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, WRITE, read)
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(
                &agent.access_token,
                PROJECT,
                AgentAction {
                    role: "reviewer",
                    ..READ
                },
                read,
            )
            .await,
        "FORBIDDEN",
    );
    error_code(
        f.service
            .with_agent_authority(
                &agent.access_token,
                PROJECT,
                AgentAction {
                    capability: ANSWER,
                    ..READ
                },
                read,
            )
            .await,
        "FORBIDDEN",
    );
}

async fn assert_agent_grant_revocation(f: &Fixture, agent: &Credentials) {
    let method = "POST /v1/auth/project-grants/{project_id}/{issuer_id}/revoke";
    let args = json!({"project_id":PROJECT,"issuer_id":agent.issuer_id});
    let signed = sign_command(f, method, Some(PROJECT), &args).await;
    f.service
        .revoke_grant(
            &f.owner.access_token,
            signed.mutation(),
            PROJECT,
            &agent.issuer_id,
        )
        .await
        .expect("signed grant revocation");
    let read = async |_: &mut PgConnection| Ok(3);
    error_code(
        f.service
            .with_agent_authority(&agent.access_token, PROJECT, READ, read)
            .await,
        "FORBIDDEN",
    );
}

#[checklist_test_pg::pg_test]
async fn full_native_grant_reenrollment_preserves_narrowing_and_revocation() {
    let f = Fixture::new().await;
    let key = Key::new();
    let mut approval = machine_approval(Permission::Write);
    approval.workspaces[0].capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let machine = f.enroll_approved_machine(MACHINE_ID, &key, approval).await;
    let mut binding = native_binding();
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let initial = f.agent(&key, &machine, &binding).await;
    let write = async |_: &mut PgConnection| Ok(());
    assert!(
        f.service
            .with_agent_authority(&initial.access_token, PROJECT, WRITE, write)
            .await
            .is_ok()
    );
    binding.capabilities = [READ.capability.to_owned()].into();
    f.agent(&key, &machine, &binding).await;
    binding.capabilities = [FULL_AGENT_CAPABILITY.to_owned()].into();
    let resumed = f.agent(&key, &machine, &binding).await;
    assert_eq!(resumed.issuer_id, initial.issuer_id);
    assert_eq!(resumed.issuer_generation, "3");
    assert_agent_read_authority(&f, &resumed).await;
    assert_agent_grant_revocation(&f, &resumed).await;

    let mut envelope = f
        .service
        .agent_challenge(&machine.access_token, &binding)
        .await
        .expect("machine and workspace still authorized")
        .envelope;
    envelope.command_id = Uuid::new_v4();
    let request = AgentEnroll {
        challenge_id: envelope.challenge_id,
        command_id: envelope.command_id,
        binding,
        signature: key.sign(&envelope),
    };
    error_code(
        f.service.enroll_agent(&machine.access_token, request).await,
        "FORBIDDEN",
    );
}
