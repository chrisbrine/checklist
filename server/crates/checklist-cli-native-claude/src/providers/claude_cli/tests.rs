use super::{root, verify_launch_arguments};
use serde_json::{Value, json};
use std::{io::ErrorKind, path::Path};
use uuid::Uuid;

const SESSION: &str = "5cf409fb-2c26-4af8-b8e2-d7f6be01996c";

fn launch() -> Uuid {
    Uuid::parse_str(SESSION).unwrap()
}

fn init() -> Value {
    json!({
        "type": "system", "subtype": "init", "claude_code_version": "2.1.304",
        "session_id": SESSION, "cwd": "/fixture/approved-workspace",
        "tools": ["mcp__checklist__proof_reply"]
    })
}

fn command(extra: &[&str]) -> Vec<u8> {
    let mut args = vec![
        "/fixture/claude",
        "-p",
        "--verbose",
        "--output-format",
        "stream-json",
        "--session-id",
        SESSION,
    ];
    args.extend_from_slice(extra);
    let mut bytes = args.join("\0").into_bytes();
    bytes.push(0);
    bytes
}

fn refused(event: Value) {
    assert_eq!(
        root(event, launch()).err().unwrap().kind(),
        ErrorKind::PermissionDenied
    );
}

#[test]
fn protected_init_returns_only_assigned_conversation_and_reported_workspace() {
    let observed = root(init(), launch()).unwrap();
    assert_eq!(observed.conversation, launch());
    assert_eq!(observed.workspace, Path::new("/fixture/approved-workspace"));
    assert!(root(init(), Uuid::new_v4()).is_err());
}

#[test]
fn fleet_init_returns_only_assigned_conversation_and_reported_workspace() {
    // Identity fields from the observed Fleet 2.1.334 frame, with fixture UUID and cwd.
    let event = json!({
        "type": "system", "subtype": "init", "claude_code_version": "2.1.334",
        "session_id": SESSION, "cwd": "/fixture/approved-workspace"
    });
    let observed = root(event.clone(), launch()).unwrap();
    assert_eq!(observed.conversation, launch());
    assert_eq!(observed.workspace, Path::new("/fixture/approved-workspace"));
    assert!(root(event, Uuid::new_v4()).is_err());
}

#[test]
fn init_refuses_positional_fields() {
    refused(json!([
        "system",
        "init",
        "2.1.304",
        SESSION,
        "/fixture/approved-workspace"
    ]));
}

#[test]
fn init_requires_every_identity_field_and_its_native_type() {
    for field in [
        "type",
        "subtype",
        "claude_code_version",
        "session_id",
        "cwd",
    ] {
        let mut missing = init();
        missing.as_object_mut().unwrap().remove(field);
        refused(missing);
        for wrong_type in [Value::Null, json!(42), json!({}), json!([])] {
            let mut changed = init();
            changed[field] = wrong_type;
            refused(changed);
        }
    }
    for wrong_shape in [Value::Null, json!([]), json!("system/init")] {
        refused(wrong_shape);
    }
}

#[test]
fn init_refuses_other_frames_unqualified_versions_and_ambiguous_ids() {
    for (field, value) in [
        ("type", "assistant"),
        ("type", "user"),
        ("type", "result"),
        ("subtype", "hook_response"),
        ("subtype", "status"),
        ("claude_code_version", "2.1.303"),
        ("claude_code_version", "2.1.305"),
        ("claude_code_version", "2.1.333"),
        ("claude_code_version", "2.1.335"),
        ("claude_code_version", "2.1.334-beta"),
        ("claude_code_version", "2.1.334 "),
        ("claude_code_version", "9.0.0"),
        ("session_id", "00000000-0000-0000-0000-000000000000"),
        ("session_id", "5cf409fb2c264af8b8e2d7f6be01996c"),
        ("session_id", "5CF409FB-2C26-4AF8-B8E2-D7F6BE01996C"),
        ("session_id", "not-a-uuid"),
    ] {
        let mut changed = init();
        changed[field] = json!(value);
        refused(changed);
    }
}

#[test]
fn init_refuses_unbound_relative_or_traversing_workspaces() {
    for path in ["", ".", "fixture/workspace", "/fixture/../outside"] {
        let mut changed = init();
        changed["cwd"] = json!(path);
        refused(changed);
    }
}

#[test]
fn command_accepts_both_existing_fixture_launch_shapes() {
    let capture = command(&[
        "--setting-sources",
        "",
        "--no-session-persistence",
        "Synthetic launch only",
    ]);
    let isolated = command(&[
        "--input-format",
        "stream-json",
        "--setting-sources",
        "",
        "--strict-mcp-config",
        "--no-session-persistence",
        "--allowedTools",
        "mcp__checklist__proof_reply",
    ]);
    for args in [capture, isolated] {
        verify_launch_arguments(&args, launch()).unwrap();
    }
}

#[test]
fn command_refuses_another_root_resume_and_ambiguous_options() {
    for extra in [
        vec!["--session-id", SESSION],
        vec!["--session-id=other"],
        vec!["--output-format", "stream-json"],
        vec!["--output-format=json"],
        vec!["--input-format", "text"],
        vec![
            "--input-format",
            "stream-json",
            "--input-format",
            "stream-json",
        ],
        vec!["--resume", SESSION],
        vec!["--resume=other"],
        vec!["-r", SESSION],
        vec!["--continue"],
        vec!["-c"],
        vec!["--fork-session"],
        vec!["--from-pr", "1"],
        vec!["--teleport", SESSION],
        vec!["--unknown-lifecycle-option"],
    ] {
        assert!(
            verify_launch_arguments(&command(&extra), launch()).is_err(),
            "{extra:?}"
        );
    }
    assert!(verify_launch_arguments(&command(&[]), Uuid::new_v4()).is_err());
}

#[test]
fn command_refuses_missing_malformed_or_positional_identity() {
    for args in [
        b"".as_slice(),
        b"\0",
        b"claude",
        b"claude\0",
        b"claude\0--session-id\0",
        b"claude\0--output-format\0",
        b"claude\0--\0--session-id\0ignored\0--output-format\0stream-json\0",
        b"claude\0--output-format\0stream-json\0--session-id\0\xff\0",
    ] {
        assert!(verify_launch_arguments(args, launch()).is_err());
    }
    for extra in [
        vec!["--input-format"],
        vec!["--setting-sources"],
        vec!["--allowedTools"],
        vec!["--mcp-config"],
    ] {
        assert!(verify_launch_arguments(&command(&extra), launch()).is_err());
    }
}

#[test]
fn positional_prompt_cannot_override_a_verified_launch() {
    verify_launch_arguments(&command(&["--", "--resume", SESSION]), launch()).unwrap();
    let mut changed = command(&[]);
    let position = changed
        .windows(SESSION.len())
        .position(|part| part == SESSION.as_bytes())
        .unwrap();
    changed[position] = b'X';
    assert!(verify_launch_arguments(&changed, launch()).is_err());
}
