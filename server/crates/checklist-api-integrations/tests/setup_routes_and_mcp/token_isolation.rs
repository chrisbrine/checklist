//! Token isolation proof: MCP arg scanning, CLI `--token-stdin`, vault refs & PG leak scan.

use std::io::Cursor;

use checklist_integration_bridge::cli_stdin::{
    CliStdinError, StdinConnectOptions, StdinTarget, read_token_from_reader,
    stage_and_connect_from_stdin,
};
use checklist_integration_core::CredentialKind;
use serde_json::{Value, json};

use super::fixture::TestHarness;
use super::fixture_edge::{ROTATED_GH_TOKEN, VALID_GH_TOKEN, VALID_GITEA_TOKEN};

#[checklist_test_pg::integration_test]
async fn raw_tokens_in_mcp_or_http_args_are_refused_without_echo_or_storage() {
    let h = TestHarness::open().await;
    let raw_secrets = [
        VALID_GH_TOKEN,
        "github_pat_11ABCDEF_0123456789secretvalue",
        "sntrys_eyJpYXQiOjE3MDAwMDAwMDB9_secretval",
        VALID_GITEA_TOKEN,
        "-----BEGIN PRIVATE KEY-----\nabc\n-----END PRIVATE KEY-----",
        "Bearer super-secret-value-12345",
    ];
    for secret in raw_secrets {
        let err = h
            .call_mcp(
                &h.orch_token,
                "integration_connect",
                json!({ "provider_id": "github", "setup_method": "vault_reference", "vault_secret_name": secret }),
                None,
                None,
            )
            .await
            .unwrap_err();
        assert_eq!(err.status.as_u16(), 400);
        assert_eq!(err.code, "INTEGRATION_CREDENTIAL_IN_MCP_ARG");
        assert!(!err.to_error_json().to_string().contains(secret));
    }

    let (st, resp) = h
        .owner_command(
            "integration_link_create",
            Some("proj-a"),
            &json!({ "connection_id": "conn-1", "external_scope": "acme/checklist", "filters": { "labels": [VALID_GH_TOKEN] } }),
        )
        .await;
    assert_eq!(st, 400);
    assert_eq!(resp["error"]["code"], "INTEGRATION_CREDENTIAL_IN_MCP_ARG");
    assert!(!resp.to_string().contains(VALID_GH_TOKEN));

    assert_zero_plaintext_secrets_in_pg(&h, &[VALID_GH_TOKEN, VALID_GITEA_TOKEN]).await;
    h.teardown().await;
}

#[checklist_test_pg::integration_test]
async fn cli_stdin_connect_and_edit_stage_via_handle_and_leave_zero_plaintext_in_pg() {
    check_stdin_rotation(None).await;
}

#[checklist_test_pg::integration_test]
async fn cli_stdin_app_installation_connect_and_rotation_preserve_the_kind() {
    check_stdin_rotation(Some(CredentialKind::GithubAppInstallation)).await;
}

async fn check_stdin_rotation(credential_kind: Option<CredentialKind>) {
    let h = TestHarness::open().await;
    let expected = json!(credential_kind.unwrap_or(CredentialKind::FineGrainedPat));

    let connect_reply = run_cli_stdin(
        &h,
        format!("{VALID_GH_TOKEN}\n"),
        StdinTarget::Connect {
            provider_id: "github".into(),
            host: Some("api.github.com".into()),
            credential_kind,
            account_display: None,
        },
    )
    .await;
    assert_eq!(connect_reply["command_outcome"], "succeeded");
    assert_eq!(
        connect_reply["data"]["connection"]["credential_kind"],
        expected
    );
    assert!(!connect_reply.to_string().contains(VALID_GH_TOKEN));
    let conn_id = connect_reply["data"]["connection"]["id"]
        .as_str()
        .unwrap()
        .to_owned();

    let edit_reply = run_cli_stdin(
        &h,
        format!("{ROTATED_GH_TOKEN}\r\n"),
        StdinTarget::Edit {
            connection_id: conn_id,
            provider_id: "github".into(),
            expected_revision: 1,
            host: Some("api.github.com".into()),
            credential_kind,
            account_display: None,
        },
    )
    .await;
    assert_eq!(edit_reply["command_outcome"], "succeeded");
    assert_eq!(edit_reply["data"]["connection"]["revision"], 2);
    assert_eq!(
        edit_reply["data"]["connection"]["credential_kind"],
        expected
    );
    assert!(!edit_reply.to_string().contains(ROTATED_GH_TOKEN));

    if credential_kind.is_none() {
        check_vault_connection(&h).await;
    }
    assert_zero_plaintext_secrets_in_pg(&h, &[VALID_GH_TOKEN, ROTATED_GH_TOKEN, VALID_GITEA_TOKEN])
        .await;
    h.teardown().await;
}

async fn check_vault_connection(h: &TestHarness) {
    let (st, gt_reply) = h
        .call_mcp(
            &h.orch_token,
            "integration_connect",
            json!({
                "provider_id": "gitea",
                "setup_method": "vault_reference",
                "vault_secret_name": "CHECKLIST_GITEA_PAT",
                "host": "git.nalgrove.home.arpa",
            }),
            None,
            None,
        )
        .await
        .unwrap();
    assert_eq!(st.as_u16(), 200);
    assert!(!gt_reply.to_string().contains(VALID_GITEA_TOKEN));
}

async fn run_cli_stdin(h: &TestHarness, stdin_text: String, target: StdinTarget) -> Value {
    let opts = StdinConnectOptions {
        base_url: h.base_url.clone(),
        bearer_token: h.orch_token.clone(),
        command_id: None,
        admission: None,
        target,
    };
    let mut reader = Cursor::new(stdin_text.into_bytes());
    stage_and_connect_from_stdin(&h.http, &opts, &mut reader)
        .await
        .expect("cli stdin with automatic /v1/command-admissions minting")
}

#[checklist_test_pg::integration_test]
fn read_token_from_reader_trims_redacts_and_enforces_bounds() {
    let mut cur = Cursor::new(b"ghp_sampleTokenValue1234567890\r\n".to_vec());
    let sec = read_token_from_reader(&mut cur).unwrap();
    assert_eq!(sec.as_str().unwrap(), "ghp_sampleTokenValue1234567890");
    assert_eq!(format!("{sec:?}"), "ZeroizingSecret([REDACTED])");

    let mut empty = Cursor::new(b"\r\n".to_vec());
    assert!(matches!(
        read_token_from_reader(&mut empty),
        Err(CliStdinError::EmptyToken)
    ));

    let mut huge = Cursor::new(vec![b'a'; 33 * 1024]);
    assert!(matches!(
        read_token_from_reader(&mut huge),
        Err(CliStdinError::TokenTooLarge)
    ));
}

async fn assert_zero_plaintext_secrets_in_pg(h: &TestHarness, secrets: &[&str]) {
    let tables_sql = [
        "SELECT COALESCE(result::text, '') FROM checklist.commands",
        "SELECT payload::text FROM checklist.events",
        "SELECT COALESCE(vault_secret_name, '') || ' ' || account_display || ' ' || permission_summary || ' ' || COALESCE(encode(credential_ciphertext, 'escape'), '') FROM checklist.integration_connections",
        "SELECT external_scope || ' ' || scope_display || ' ' || filters::text || ' ' || write_back_config::text FROM checklist.integration_links",
    ];
    for sql in tables_sql {
        let rows: Vec<String> = sqlx::query_scalar(sql).fetch_all(&h.pool).await.unwrap();
        assert_rows_lack_secrets(sql, &rows, secrets);
    }
}

fn assert_rows_lack_secrets(sql: &str, rows: &[String], secrets: &[&str]) {
    for row in rows {
        assert!(
            secrets.iter().all(|s| !row.contains(s)),
            "plaintext secret leaked in PG query `{sql}`!"
        );
    }
}

#[tokio::test]
async fn agent_setup_rights_cannot_start_or_poll_owner_oauth() {
    use checklist_api_integrations::http::ROUTE_STAGE_CREDENTIAL;
    let h = TestHarness::open().await;
    for method in ["oauth_start", "oauth_poll"] {
        let payload = json!({
            "provider_id":"github", "method_kind":method, "secret_payload":"private-poll-state"
        });
        let (status, reply) = h
            .http_post_bearer(ROUTE_STAGE_CREDENTIAL, &h.orch_token, &payload)
            .await;
        assert_eq!(status, 403);
        assert_eq!(reply["error"]["code"], "HUMAN_CHANNEL_REQUIRED");
        assert!(!reply.to_string().contains("private-poll-state"));
    }
    assert_zero_plaintext_secrets_in_pg(&h, &["private-poll-state"]).await;
    h.teardown().await;
}
