//! Cross-platform end-to-end smoke tests for the native `checklist` binary on Windows and Linux.

use serde_json::{Value, json};
use std::{
    io::Write,
    process::{Command, Stdio},
};

fn checklist_bin() -> &'static str {
    env!("CARGO_BIN_EXE_checklist")
}

#[test]
fn version_help_and_invalid_origin_work_natively() {
    let version = Command::new(checklist_bin())
        .arg("--version")
        .output()
        .expect("run checklist --version");
    assert!(version.status.success(), "{version:?}");
    let text = String::from_utf8(version.stdout).unwrap();
    assert!(text.contains(env!("CARGO_PKG_VERSION")), "{text}");

    let help = Command::new(checklist_bin())
        .arg("--help")
        .output()
        .expect("run checklist --help");
    assert!(help.status.success(), "{help:?}");
    let help_text = String::from_utf8(help.stdout).unwrap();
    for cmd in ["mcp", "server", "integration", "connect", "tools", "call", "host"] {
        assert!(help_text.contains(cmd), "missing {cmd} in --help: {help_text}");
    }

    let bad_origin = Command::new(checklist_bin())
        .args(["--server", "http://insecure.example.test", "mcp"])
        .output()
        .expect("run checklist with non-HTTPS origin");
    assert!(!bad_origin.status.success());
    let stderr = String::from_utf8_lossy(&bad_origin.stderr);
    assert!(stderr.contains("HTTPS"), "{stderr}");
}

#[test]
fn disconnected_mcp_stdio_serves_initialize_tools_and_service_info() {
    let mut child = Command::new(checklist_bin())
        .args(["--server", "https://checklist.example.test", "mcp"])
        .env_remove("CHECKLIST_BROKER_FD")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn checklist mcp");

    let frames = [
        json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {"protocolVersion": "2025-11-25"}}),
        json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list", "params": {}}),
        json!({"jsonrpc": "2.0", "id": 3, "method": "tools/call", "params": {"name": "service_info", "arguments": {}}}),
    ];
    {
        let mut stdin = child.stdin.take().unwrap();
        for frame in frames {
            writeln!(stdin, "{frame}").unwrap();
        }
    }

    let output = child.wait_with_output().expect("wait for checklist mcp");
    assert!(
        output.status.success(),
        "stderr={}",
        String::from_utf8_lossy(&output.stderr)
    );
    let stdout = String::from_utf8(output.stdout).unwrap();
    let replies: Vec<Value> = stdout
        .lines()
        .map(|line| serde_json::from_str(line).expect("JSON-RPC line"))
        .collect();
    assert_eq!(replies.len(), 3, "{replies:?}");
    assert_eq!(replies[0]["id"], 1);
    assert!(replies[0]["result"]["protocolVersion"].is_string());
    assert_eq!(replies[1]["id"], 2);
    assert_eq!(replies[1]["result"]["tools"][0]["name"], "service_info");
    assert_eq!(replies[2]["id"], 3);
    assert_eq!(replies[2]["result"]["structuredContent"]["connected"], false);
    assert!(replies[2]["result"]["structuredContent"]["worker_skill"].is_object());
}

#[cfg(windows)]
#[test]
fn unix_only_subcommands_return_clear_platform_errors_without_panicking() {
    for args in [&["mcp", "--container"][..], &["host"][..]] {
        let output = Command::new(checklist_bin())
            .args(["--server", "https://checklist.example.test"])
            .args(args)
            .output()
            .expect("run platform-gated command");
        assert!(!output.status.success(), "args={args:?}");
        let stderr = String::from_utf8_lossy(&output.stderr);
        assert!(!stderr.contains("panicked"), "panicked for {args:?}: {stderr}");
        assert!(stderr.contains("Checklist"), "unclear error for {args:?}: {stderr}");
    }
}
