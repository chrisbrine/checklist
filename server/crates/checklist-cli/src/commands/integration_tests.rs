use super::super::Command;
#[cfg(target_os = "linux")]
use super::broker::exchange_via_container_socket;
use super::broker::{broker_exit_code, build_broker_request, exchange_via_machine_channel};
use super::*;
use checklist_cli_host::shim::Channel;
use checklist_client::commands::{
    INTEGRATION_STDIN_METHOD,
    mcp::channel::{read_value, write_frame},
};
#[cfg(target_os = "linux")]
use serde_json::Value;
use serde_json::json;
use std::io;
use std::process::ExitCode;
use tokio::io::BufReader;
#[cfg(target_os = "linux")]
use tokio::io::{AsyncBufReadExt, AsyncWriteExt};

#[test]
fn parses_integration_connect_stdin_flags() {
    let parsed = Command::from_matches(
        Command::configure(Parser::new("checklist"))
            .try_get_matches_from([
                "checklist",
                "integration",
                "connect",
                "github",
                "--token-stdin",
                "--host",
                "api.github.com",
                "--account-display",
                "acme-bot",
                "--credential-kind",
                "fine_grained_pat",
                "--bearer-env",
                "CUSTOM_TOKEN",
                "--ca-cert",
                "/etc/ssl/ca.pem",
                "--session-id",
                "11111111-1111-1111-1111-111111111111",
            ])
            .unwrap(),
    );
    let Command::Integration(connect) = parsed else {
        panic!("expected Command::Integration");
    };
    assert_eq!(connect.bearer_env, "CUSTOM_TOKEN");
    assert_eq!(connect.ca_cert, Some(PathBuf::from("/etc/ssl/ca.pem")));
    assert_eq!(
        connect.session_id.as_deref(),
        Some("11111111-1111-1111-1111-111111111111")
    );
    assert!(matches!(
        connect.target,
        StdinTarget::Connect {
            ref provider_id,
            host: Some(ref h),
            credential_kind: Some(CredentialKind::FineGrainedPat),
            account_display: Some(ref d),
        } if provider_id == "github" && h == "api.github.com" && d == "acme-bot"
    ));
}

#[test]
fn parses_integration_edit_and_rejects_invalid_stdin_flags() {
    let edit = from_matches(
        parser()
            .try_get_matches_from([
                "integration",
                "edit",
                "conn-123",
                "--provider",
                "gitea",
                "--expected-revision",
                "4",
                "--replace-token-stdin",
            ])
            .unwrap(),
    );
    assert!(matches!(
        edit.target,
        StdinTarget::Edit {
            ref connection_id,
            ref provider_id,
            expected_revision: 4,
            ..
        } if connection_id == "conn-123" && provider_id == "gitea"
    ));

    assert!(
        parser()
            .try_get_matches_from(["integration", "connect", "github"])
            .is_err()
    );
    assert!(
        parser()
            .try_get_matches_from([
                "integration",
                "connect",
                "github",
                "--token-stdin",
                "--credential-kind",
                "vault_reference",
            ])
            .is_err()
    );
}

#[tokio::test]
async fn machine_channel_stages_and_zeroizes_stdin_secret_without_bearer_env() {
    const SECRET: &str = "gitea_machine_broker_secret_123456";
    #[cfg(unix)]
    let (client_sock, broker_sock) = tokio::net::UnixStream::pair().unwrap();
    #[cfg(windows)]
    let (client_sock, broker_sock) = tokio::io::duplex(64 * 1024);
    let broker = tokio::spawn(async move {
        let (read_half, mut write_half) = tokio::io::split(broker_sock);
        let mut reader = BufReader::new(read_half);
        let hello = read_value(&mut reader).await.unwrap();
        assert_eq!(hello["origin"], "https://checklist.example");
        write_frame(&mut write_half, &json!({"ready": true}))
            .await
            .unwrap();
        let req = read_value(&mut reader).await.unwrap();
        assert_eq!(req["method"], INTEGRATION_STDIN_METHOD);
        assert_eq!(req["params"]["action"], "connect");
        assert_eq!(req["params"]["secret_payload"], SECRET);
        write_frame(
            &mut write_half,
            &json!({
                "jsonrpc": "2.0",
                "id": req["id"],
                "result": {
                    "command_outcome": "succeeded",
                    "data": {"connection": {"id": "conn-m1"}}
                }
            }),
        )
        .await
        .unwrap();
    });
    let target = StdinTarget::Connect {
        provider_id: "gitea".into(),
        host: Some("git.nalgrove.home.arpa".into()),
        credential_kind: None,
        account_display: Some("checklist-bot".into()),
    };
    let mut cursor = io::Cursor::new(format!("{SECRET}\n").into_bytes());
    let mut req = build_broker_request(&target, None, &mut cursor).unwrap();
    let mut channel = Channel::from_verified_stream(client_sock, "https://checklist.example");
    let reply = exchange_via_machine_channel(&mut channel, &mut req)
        .await
        .unwrap();
    broker.await.unwrap();
    assert_eq!(req["params"]["secret_payload"], "");
    assert_eq!(broker_exit_code(&reply), ExitCode::SUCCESS);
    assert!(!reply.to_string().contains(SECRET));
}

#[cfg(target_os = "linux")]
#[tokio::test]
async fn container_socket_stages_edit_and_maps_refusal_exit_code() {
    const SECRET: &str = "gitea_container_broker_secret_654321";
    let dir = std::env::temp_dir().join(format!("checklist-cli-int-test-{}", std::process::id()));
    let _ = std::fs::create_dir_all(&dir);
    let sock_path = dir.join("integration.sock");
    let _ = std::fs::remove_file(&sock_path);
    let listener = tokio::net::UnixListener::bind(&sock_path).unwrap();
    let server = tokio::spawn(async move {
        let (stream, _) = listener.accept().await.unwrap();
        let (r, mut w) = stream.into_split();
        let mut line = String::new();
        BufReader::new(r).read_line(&mut line).await.unwrap();
        let req: Value = serde_json::from_str(line.trim()).unwrap();
        assert_eq!(req["method"], INTEGRATION_STDIN_METHOD);
        assert_eq!(req["params"]["action"], "edit");
        assert_eq!(
            req["params"]["session_id"],
            "11111111-1111-1111-1111-111111111111"
        );
        assert_eq!(req["params"]["secret_payload"], SECRET);
        let reply = json!({
            "jsonrpc": "2.0",
            "id": req["id"],
            "result": {"error": {"code": "STALE_REVISION", "message": "revision mismatch"}}
        });
        w.write_all(format!("{reply}\n").as_bytes()).await.unwrap();
    });
    let target = StdinTarget::Edit {
        connection_id: "conn-1".into(),
        provider_id: "gitea".into(),
        expected_revision: 3,
        host: None,
        credential_kind: None,
        account_display: None,
    };
    let mut cursor = io::Cursor::new(format!("{SECRET}\r\n").into_bytes());
    let mut req = build_broker_request(
        &target,
        Some("11111111-1111-1111-1111-111111111111"),
        &mut cursor,
    )
    .unwrap();
    let reply = exchange_via_container_socket(&sock_path, &mut req)
        .await
        .unwrap();
    server.await.unwrap();
    let _ = std::fs::remove_file(&sock_path);
    let _ = std::fs::remove_dir(&dir);
    assert_eq!(req["params"]["secret_payload"], "");
    assert_eq!(reply["error"]["code"], "STALE_REVISION");
    assert_eq!(broker_exit_code(&reply), ExitCode::FAILURE);
    assert!(!reply.to_string().contains(SECRET));
}

#[test]
fn bearer_credential_is_exclusive_with_explicit_env_for_connect_and_edit() {
    for args in [
        &["integration", "connect", "github"][..],
        &[
            "integration",
            "edit",
            "conn",
            "--provider",
            "github",
            "--expected-revision",
            "3",
        ],
    ] {
        let args = args
            .iter()
            .copied()
            .chain(["--token-stdin", "--bearer-credential", "work"]);
        let cmd = from_matches(parser().try_get_matches_from(args.clone()).unwrap());
        assert_eq!(cmd.bearer_credential.as_deref(), Some("work"));
        let conflict = parser().try_get_matches_from(args.chain(["--bearer-env", "CUSTOM_TOKEN"]));
        assert_eq!(
            conflict.unwrap_err().kind(),
            clap::error::ErrorKind::ArgumentConflict
        );
    }
}
