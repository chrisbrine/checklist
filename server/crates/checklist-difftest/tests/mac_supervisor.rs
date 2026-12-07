use serde_json::{Value, json};

#[test]
fn mac_supervisor_launches_pairing_receiver_and_matches_shim_arguments() {
    let daemon =
        include_str!("../../../../deploy/clients/macos/com.checklist.mac-supervisor.plist");
    let host = include_str!("../../../../deploy/clients/macos/com.checklist.machine-host.plist");
    assert!(daemon.contains("<key>Disabled</key>\n\t<false/>"));
    assert!(daemon.contains("<key>RunAtLoad</key>\n\t<true/>"));
    assert!(daemon.contains("<key>KeepAlive</key>\n\t<false/>"));
    assert!(host.contains("<key>Disabled</key>\n    <true/>"));
    assert!(host.contains("<key>RunAtLoad</key>\n    <false/>"));
    assert!(daemon.contains("<string>mac-supervisor</string>"));
    let claude: Value = serde_json::from_str(include_str!(
        "../../../../deploy/clients/macos/claude-desktop.checklist.json"
    ))
    .unwrap();
    let codex = include_str!("../../../../deploy/clients/macos/codex.checklist.toml");
    let args: Value = serde_json::from_str(
        codex
            .lines()
            .find_map(|line| line.strip_prefix("args = "))
            .unwrap(),
    )
    .unwrap();
    assert_eq!(claude["checklist"]["args"], args);
    assert_eq!(
        args.as_array().unwrap()[2..],
        [
            json!("mcp"),
            json!("--supervised"),
            json!("--tool-timeout-secs"),
            json!("60")
        ]
    );
    let config: Value = serde_json::from_str(include_str!(
        "../../../../deploy/clients/macos/mac-supervisor.config.example.json"
    ))
    .unwrap();
    assert_eq!(config["grants"], json!([]));
    assert!(config.get("attestor_pkcs8").is_none());
    assert!(config.get("credentials").is_none());
}
