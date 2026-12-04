use super::*;
use checklist_cli_host::shim::supervised::SignedProcess;

fn fixture() -> (Config, VerifiedLaunch) {
    let config = Config {
        origin: "https://checklist.example.test".into(),
        installation: Installation {
            server_id: Uuid::from_u128(1),
            incarnation: Uuid::from_u128(2),
        },
        ca_pem: None,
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
            capabilities: [
                "attachment_add".into(),
                crate::codex_handoff::CAPABILITY.into(),
            ]
            .into(),
        }],
    };
    let launch = VerifiedLaunch {
        process: SignedProcess {
            pid: 1234,
            started: (1, 2),
            uid: 501,
            gid: 20,
            executable: "/fixture/claude".into(),
            code_hash: [1; 20],
        },
        provider: Provider::Claude,
        installation: Uuid::from_u128(3),
        conversation: Uuid::from_u128(4),
        workspace: "/fixture/workspace".into(),
    };
    (config, launch)
}

#[test]
fn mac_supervisor_selects_exact_grant_for_canonical_worker() {
    let (mut config, launch) = fixture();
    let binding = config.grant(&launch).unwrap();
    assert_eq!(
        binding.conversation,
        launch.canonical_conversation().unwrap().to_string()
    );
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
    assert!(config.grant(&launch).is_err());
    config.grants.clear();
    assert!(config.grant(&launch).is_err());
}

#[test]
fn mac_supervisor_two_claude_workers_with_one_report_keep_distinct_identities() {
    let (config, first) = fixture();
    let mut second = first.clone();
    second.process.started = (2, 1);
    let first_binding = config.grant(&first).unwrap();
    let second_binding = config.grant(&second).unwrap();
    assert_eq!(first.conversation, second.conversation);
    assert_ne!(first_binding.conversation, second_binding.conversation);
    second.process = first.process.clone();
    second.conversation = Uuid::new_v4();
    assert_eq!(
        first_binding.conversation,
        config.grant(&second).unwrap().conversation
    );
}

#[test]
fn mac_supervisor_provisioning_rejects_wrong_origin_and_unapproved_installation() {
    let (mut config, _) = fixture();
    assert!(config.check_origin("https://other.example.test").is_err());
    assert!(config.check_origin(&config.origin).is_ok());
    config.installation.incarnation = Uuid::nil();
    assert!(config.check_origin(&config.origin).is_err());
}
