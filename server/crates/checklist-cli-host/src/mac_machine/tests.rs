use super::*;

fn fixture() -> (Config, ObservedWorkspace<'static>) {
    let config = Config {
        origin: "https://checklist.example.test".into(),
        installation: Installation {
            server_id: Uuid::from_u128(1),
            incarnation: Uuid::from_u128(2),
        },
        ca_pem: None,
        cli_installation: None,
        project_id: None,
        grants: vec![Grant {
            provider: Provider::Claude,
            native_installation: Uuid::from_u128(3),
            uid: 501,
            gid: 20,
            workspace_path: "/fixture/workspace".into(),
            workspace_id: "owner-grant".into(),
            root_ref: "fixture-root".into(),
            root_fingerprint: Digest::hash(b"fixture"),
            roles: ["worker".into()].into(),
            capabilities: ["attachment_add".into(), "codex_handoff_report".into()].into(),
        }],
    };
    let launch = ObservedWorkspace {
        owner: (501, 20),
        provider: Provider::Claude,
        installation: Uuid::from_u128(3),
        conversation: Uuid::from_u128(4),
        path: Path::new("/fixture/workspace"),
    };
    (config, launch)
}

#[test]
fn mac_codex_exec_uses_only_the_selected_unique_nonroot_cli_grant() {
    let (mut config, _) = fixture();
    config.cli_installation = Some(config.grants[0].native_installation);
    assert!(config.codex_exec_grant().is_err());
    config.grants[0].provider = Provider::CodexCli;
    let grant = config.codex_exec_grant().unwrap();
    assert!(grant.codex_exec().is_ok());
    let (mut duplicate, _) = fixture();
    duplicate.grants[0].provider = Provider::CodexCli;
    config.grants.extend(duplicate.grants);
    assert!(config.codex_exec_grant().is_err());
    config.grants.pop();
    config.grants[0].uid = 0;
    assert!(config.codex_exec_grant().unwrap().codex_exec().is_err());
}

#[test]
fn mac_supervisor_selects_exact_grant_for_canonical_worker() {
    let (mut config, launch) = fixture();
    let binding = config.grant(launch).unwrap();
    assert_eq!(binding.conversation, launch.conversation.to_string());
    assert_eq!(binding.native_installation, launch.installation.to_string());
    assert_eq!(binding.binding_scope, "claude_desktop");
    assert_eq!(binding.workspace_id, "owner-grant");
    assert_eq!(binding.roles.into_iter().collect::<Vec<_>>(), ["worker"]);
    assert_eq!(
        binding.capabilities.into_iter().collect::<Vec<_>>(),
        ["attachment_add"]
    );
    let (duplicate, _) = fixture();
    config.grants.extend(duplicate.grants);
    assert!(config.grant(launch).is_err());
    config.grants.clear();
    assert!(config.grant(launch).is_err());
}

#[test]
fn mac_supervisor_provisioning_rejects_wrong_origin_and_unapproved_installation() {
    let (mut config, _) = fixture();
    assert!(config.check_origin("https://other.example.test").is_err());
    assert!(config.check_origin(&config.origin).is_ok());
    config.installation.incarnation = Uuid::nil();
    assert!(config.check_origin(&config.origin).is_err());
}

#[test]
fn mac_provider_grants_do_not_substitute_for_desktop_or_other_workspaces() {
    for (provider, name) in [
        (Provider::ClaudeMac, "claude"),
        (Provider::CodexMac, "codex"),
        (Provider::GeminiMac, "gemini"),
    ] {
        let (mut config, mut launch) = fixture();
        config.grants[0].provider = provider;
        assert!(config.grant(launch).is_err());
        launch.provider = provider;
        let binding = config.grant(launch).unwrap();
        assert_eq!(binding.provider, name);
        assert_eq!(binding.binding_scope, format!("{name}_mac"));
        assert!(!binding.is_container());
        launch.path = Path::new("/fixture/foreign");
        assert!(config.grant(launch).is_err());
    }
}

#[test]
fn mac_rotation_checks_expiry_and_validates_fresh_credentials_without_building_machine() {
    let origin = "https://checklist.example.test";
    let now = 1_700_000_000;
    assert!(!rotation::needs_rotation(now + 120, now));
    assert!(rotation::needs_rotation(now + 60, now));
    assert!(rotation::needs_rotation(now + 601, now));

    let id = Uuid::from_u128(0x0a0b).to_string();
    let tok = |aud, kind, byte| {
        format!(
            "{aud}.{kind}.{id}.{}",
            checklist_client::commands::encode_secret(&[byte; 32])
        )
    };
    let valid = json!({
        "issuer_id": "issuer-1",
        "issuer_generation": "3",
        "audience": "machine",
        "access_token": tok("machine", "access", 1),
        "refresh_token": tok("machine", "refresh", 2),
        "expires_in": 300
    });
    assert_eq!(
        rotation::validate_fresh_credentials(origin, origin, valid.clone()).unwrap(),
        valid
    );
    assert_eq!(
        rotation::validate_fresh_credentials(&format!("{origin}/"), origin, valid.clone()).unwrap(),
        valid
    );
    assert!(
        rotation::validate_fresh_credentials(origin, "https://other.test", valid.clone()).is_err()
    );
    for (field, bad) in [
        ("audience", json!("agent")),
        ("access_token", json!("sample-access")),
        ("access_token", json!(tok("agent", "access", 1))),
        ("refresh_token", json!(tok("machine", "access", 2))),
    ] {
        let mut bad_creds = valid.clone();
        bad_creds[field] = bad;
        assert!(rotation::validate_fresh_credentials(origin, origin, bad_creds).is_err());
    }
}
