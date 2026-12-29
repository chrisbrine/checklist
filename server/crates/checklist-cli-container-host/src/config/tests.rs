use super::*;
use serde_json::{Value, json};

fn sample() -> Value {
    json!({
        "socket": "/opt/fleet/stacks/ai-agents/shared/run/checklist-host.sock",
        "shim_path": "/opt/fleet/stacks/ai-agents/shared/bin/checklist",
        "shim_sha256": "a".repeat(64),
        "uid": 1000,
        "gid": 1000,
        "providers": [{"path": "/usr/local/lib/node_modules/@anthropic-ai/claude-code/bin/claude.exe", "kind": "claude"}],
        "issuers": [{"name": "agent-claude-1-claude", "container": "agent-claude-1", "provider": "claude", "workspaces": ["/workspaces/Checklist"]}]
    })
}

fn parse(value: Value) -> io::Result<Config> {
    let config: Config = serde_json::from_value(value).map_err(invalid)?;
    config.check()?;
    Ok(config)
}

#[test]
fn a_complete_configuration_loads_and_finds_its_issuer() {
    let cfg = parse(sample()).unwrap();
    assert_eq!(
        cfg.containers().into_iter().collect::<Vec<_>>(),
        ["agent-claude-1"]
    );
    let issuer = cfg.issuer("agent-claude-1", ProviderKind::Claude).unwrap();
    assert_eq!(issuer.name, "agent-claude-1-claude");
    assert!(!issuer.codex_shared_app_server);
    assert!(cfg.issuer("agent-claude-1", ProviderKind::Codex).is_none());
    assert_eq!(cfg.provider_paths()[0].1, ProviderKind::Claude);
}

#[test]
fn shared_app_server_requires_a_codex_issuer() {
    let mut cfg = sample();
    cfg["issuers"][0]["codex_shared_app_server"] = true.into();
    assert!(parse(cfg.clone()).is_err());
    cfg["issuers"][0]["provider"] = "codex".into();
    assert!(parse(cfg).unwrap().issuers[0].codex_shared_app_server);
}

#[test]
fn unsafe_or_incomplete_values_refuse() {
    let cases = [
        ("/uid", json!(0)),
        ("/shim_sha256", json!("ABC")),
        ("/issuers/0/workspaces", json!(["/workspaces/../etc"])),
        ("/issuers/0/workspaces", json!(["/home/agent"])),
        ("/socket", json!("run/checklist-host.sock")),
    ];
    for (ptr, val) in cases {
        let mut cfg = sample();
        *cfg.pointer_mut(ptr).unwrap() = val;
        assert!(parse(cfg).is_err(), "{ptr}");
    }
}

#[test]
fn a_second_issuer_for_the_same_container_and_provider_refuses() {
    let mut cfg = sample();
    let dup = cfg["issuers"][0].clone();
    cfg["issuers"].as_array_mut().unwrap().push(dup);
    assert!(parse(cfg).is_err());
    let mut unknown = sample();
    unknown["extra"] = json!(true);
    assert!(parse(unknown).is_err());
}

#[test]
fn issuer_names_are_unique_single_folder_names() {
    for name in ["", ".", "..", "a/b", "../etc", "agent claude"] {
        let mut val = sample();
        val["issuers"][0]["name"] = name.into();
        assert!(parse(val).is_err(), "{name:?}");
    }
    let mut val = sample();
    let mut second = val["issuers"][0].clone();
    second["provider"] = "codex".into();
    val["issuers"].as_array_mut().unwrap().push(second);
    assert!(parse(val.clone()).is_err(), "duplicate name");
    val["issuers"][1]["name"] = "agent-claude-1-codex".into();
    assert!(parse(val).is_ok());
}

#[test]
fn a_previous_shim_entry_is_optional_and_checked() {
    assert_eq!(parse(sample()).unwrap().shims().count(), 1);
    let prev = "/opt/fleet/stacks/ai-agents/shared/bin/checklist.previous";
    let mut val = sample();
    val["previous_shim"] = json!({"path": prev, "sha256": "b".repeat(64)});
    let cfg = parse(val.clone()).unwrap();
    let shims: Vec<_> = cfg.shims().map(|(p, _)| p.to_owned()).collect();
    assert_eq!(shims, [cfg.shim_path.clone(), prev.into()]);
    let bad_cases = [
        ("/previous_shim/sha256", json!("B".repeat(64))),
        ("/previous_shim/path", json!("checklist.previous")),
        ("/previous_shim/path", val["shim_path"].clone()),
        ("/previous_shim/extra", json!(true)),
        ("/previous_shim", json!([val["previous_shim"].clone()])),
    ];
    for (ptr, bad) in bad_cases {
        let mut changed = val.clone();
        let (parent, key) = ptr.rsplit_once('/').unwrap();
        changed.pointer_mut(parent).unwrap()[key] = bad;
        assert!(parse(changed).is_err(), "{ptr} was accepted");
    }
    assert_eq!(parse(sample()).unwrap().t3_container, "t3code");
    let mut custom = sample();
    custom["t3_container"] = json!("t3-custom-box");
    assert_eq!(parse(custom).unwrap().t3_container, "t3-custom-box");
    for bad in ["", "-t3code", "a/b", ".."] {
        let mut invalid = sample();
        invalid["t3_container"] = json!(bad);
        assert!(parse(invalid).is_err(), "{bad:?} should be refused");
    }
}
