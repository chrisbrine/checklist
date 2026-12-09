use super::*;

fn sample() -> serde_json::Value {
    serde_json::json!({
        "socket": "/opt/fleet/stacks/ai-agents/shared/run/checklist-host.sock",
        "shim_path": "/opt/fleet/stacks/ai-agents/shared/bin/checklist",
        "shim_sha256": "a".repeat(64),
        "uid": 1000,
        "gid": 1000,
        "providers": [
            {"path": "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe", "kind": "claude"}
        ],
        "issuers": [
            {"name": "agent-claude-1-claude", "container": "agent-claude-1", "provider": "claude",
             "workspaces": ["/workspaces/Checklist"]}
        ]
    })
}

fn parse(value: serde_json::Value) -> io::Result<Config> {
    let config: Config = serde_json::from_value(value).map_err(invalid)?;
    config.check()?;
    Ok(config)
}

#[test]
fn a_complete_configuration_loads_and_finds_its_issuer() {
    let config = parse(sample()).unwrap();
    assert_eq!(
        config.containers().into_iter().collect::<Vec<_>>(),
        ["agent-claude-1"]
    );
    let issuer = config
        .issuer("agent-claude-1", ProviderKind::Claude)
        .unwrap();
    assert_eq!(issuer.name, "agent-claude-1-claude");
    assert!(!issuer.codex_shared_app_server);
    assert!(
        config
            .issuer("agent-claude-1", ProviderKind::Codex)
            .is_none()
    );
    assert_eq!(config.provider_paths()[0].1, ProviderKind::Claude);
}

#[test]
fn shared_app_server_requires_a_codex_issuer() {
    let mut config = sample();
    config["issuers"][0]["codex_shared_app_server"] = true.into();
    assert!(parse(config.clone()).is_err());
    config["issuers"][0]["provider"] = "codex".into();
    assert!(parse(config).unwrap().issuers[0].codex_shared_app_server);
}

#[test]
fn unsafe_or_incomplete_values_refuse() {
    let cases: [(&str, serde_json::Value); 5] = [
        ("/uid", serde_json::json!(0)),
        ("/shim_sha256", serde_json::json!("ABC")),
        (
            "/issuers/0/workspaces",
            serde_json::json!(["/workspaces/../etc"]),
        ),
        ("/issuers/0/workspaces", serde_json::json!(["/home/agent"])),
        ("/socket", serde_json::json!("run/checklist-host.sock")),
    ];
    for (pointer, value) in cases {
        let mut config = sample();
        *config.pointer_mut(pointer).unwrap() = value;
        assert!(parse(config).is_err(), "{pointer}");
    }
}

#[test]
fn a_second_issuer_for_the_same_container_and_provider_refuses() {
    let mut config = sample();
    let issuer = config["issuers"][0].clone();
    config["issuers"].as_array_mut().unwrap().push(issuer);
    assert!(parse(config).is_err());
    let mut unknown = sample();
    unknown["extra"] = serde_json::json!(true);
    assert!(parse(unknown).is_err());
}

#[test]
fn issuer_names_are_unique_single_folder_names() {
    for name in ["", ".", "..", "a/b", "../etc", "agent claude"] {
        let mut value = sample();
        value["issuers"][0]["name"] = name.into();
        assert!(parse(value).is_err(), "{name:?}");
    }
    let mut value = sample();
    let mut second = value["issuers"][0].clone();
    second["provider"] = "codex".into();
    value["issuers"]
        .as_array_mut()
        .unwrap()
        .push(second.clone());
    assert!(parse(value.clone()).is_err(), "duplicate name");
    value["issuers"][1]["name"] = "agent-claude-1-codex".into();
    assert!(parse(value).is_ok());
}

#[test]
fn a_previous_shim_entry_is_optional_and_checked() {
    assert_eq!(parse(sample()).unwrap().shims().count(), 1);
    let previous = "/opt/fleet/stacks/ai-agents/shared/bin/checklist.previous";
    let mut value = sample();
    value["previous_shim"] = serde_json::json!({"path": previous, "sha256": "b".repeat(64)});
    let config = parse(value.clone()).unwrap();
    let shims: Vec<_> = config.shims().map(|(path, _)| path.to_owned()).collect();
    assert_eq!(shims, [config.shim_path.clone(), previous.into()]);
    for (pointer, bad) in [
        ("/previous_shim/sha256", serde_json::json!("B".repeat(64))),
        (
            "/previous_shim/path",
            serde_json::json!("checklist.previous"),
        ),
        ("/previous_shim/path", value["shim_path"].clone()),
        ("/previous_shim/extra", serde_json::json!(true)),
        (
            "/previous_shim",
            serde_json::json!([value["previous_shim"].clone()]),
        ),
    ] {
        let mut changed = value.clone();
        let (parent, key) = pointer.rsplit_once('/').unwrap();
        changed.pointer_mut(parent).unwrap()[key] = bad;
        assert!(parse(changed).is_err(), "{pointer} was accepted");
    }
}
