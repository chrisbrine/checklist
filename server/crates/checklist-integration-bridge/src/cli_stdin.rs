//! CLI stdin helper (`checklist integration connect/edit --token-stdin`, §7.1).

use std::fmt;
use std::io::Read;

use checklist_integration_core::{CredentialKind, SetupMethodKind};
use serde_json::{Value, json};
use zeroize::Zeroize;

use crate::protocol::{StageCredentialResponse, StageMethodKind};

/// Client-to-server HTTP route for ephemeral credential staging (`CL-751`, §7.1).
/// Distinct from `protocol::ROUTE_STAGE_CREDENTIAL` (the internal server-to-edge route).
pub const ROUTE_API_STAGE_CREDENTIAL: &str = "/v1/integrations/credentials/stage";
const MAX_BYTES: usize = 32 * 1024;
const ROUTE_COMMAND_ADMISSIONS: &str = "/v1/command-admissions";
type E = CliStdinError;

pub struct ZeroizingSecret {
    bytes: Vec<u8>,
}
impl ZeroizingSecret {
    pub fn as_str(&self) -> Result<&str, E> {
        std::str::from_utf8(&self.bytes).map_err(|_| E::InvalidUtf8)
    }
}
impl Drop for ZeroizingSecret {
    fn drop(&mut self) {
        self.bytes.zeroize();
    }
}
impl fmt::Debug for ZeroizingSecret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("ZeroizingSecret([REDACTED])")
    }
}

#[derive(Clone, Debug)]
pub enum StdinTarget {
    Connect {
        provider_id: String,
        host: Option<String>,
        credential_kind: Option<CredentialKind>,
        account_display: Option<String>,
    },
    Edit {
        connection_id: String,
        provider_id: String,
        expected_revision: i64,
        host: Option<String>,
        credential_kind: Option<CredentialKind>,
        account_display: Option<String>,
    },
}

#[derive(Clone, Debug)]
pub struct StdinConnectOptions {
    pub base_url: String,
    pub bearer_token: String,
    pub command_id: Option<String>,
    pub admission: Option<String>,
    pub target: StdinTarget,
}

#[derive(Debug)]
pub enum CliStdinError {
    Io(String),
    EmptyToken,
    TokenTooLarge,
    InvalidUtf8,
    HttpStatus { status: u16, body: Value },
    Transport(String),
    InvalidResponse(String),
}
impl fmt::Display for E {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Io(m) => write!(f, "stdin read failed: {m}"),
            Self::EmptyToken => f.write_str("stdin token is empty"),
            Self::TokenTooLarge => f.write_str("stdin token exceeds 32 KiB"),
            Self::InvalidUtf8 => f.write_str("stdin token is not UTF-8"),
            Self::HttpStatus { status, body } => {
                let code = body["error"]["code"].as_str().unwrap_or("ERR");
                write!(f, "HTTP {status} ({code})")
            }
            Self::Transport(m) => write!(f, "transport error: {m}"),
            Self::InvalidResponse(m) => write!(f, "invalid response: {m}"),
        }
    }
}
impl std::error::Error for E {}

pub fn read_token_from_reader<R: Read>(r: &mut R) -> Result<ZeroizingSecret, E> {
    let mut raw = Vec::new();
    if let Err(e) = r.take((MAX_BYTES + 1) as u64).read_to_end(&mut raw) {
        raw.zeroize();
        return Err(E::Io(e.to_string()));
    }
    if raw.len() > MAX_BYTES {
        raw.zeroize();
        return Err(E::TokenTooLarge);
    }
    while let Some(last) = raw.last_mut().filter(|b| matches!(b, b'\n' | b'\r')) {
        last.zeroize();
        raw.pop();
    }
    if raw.is_empty() || std::str::from_utf8(&raw).is_err() {
        let err = if raw.is_empty() {
            E::EmptyToken
        } else {
            E::InvalidUtf8
        };
        raw.zeroize();
        return Err(err);
    }
    Ok(ZeroizingSecret { bytes: raw })
}

pub async fn stage_and_connect_with_default_client<R: Read>(
    opts: &StdinConnectOptions,
    ca_cert_path: Option<&std::path::Path>,
    reader: &mut R,
) -> Result<Value, E> {
    let client = build_stdin_client(&opts.base_url, ca_cert_path)?;
    stage_and_connect_from_stdin(&client, opts, reader).await
}

fn build_stdin_client(base_url: &str, ca: Option<&std::path::Path>) -> Result<reqwest::Client, E> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let loopback = base_url.starts_with("http://127.0.0.1") || base_url.starts_with("http://[::1]");
    let mut b = reqwest::Client::builder()
        .https_only(!loopback)
        .redirect(reqwest::redirect::Policy::none())
        .no_proxy()
        .connect_timeout(std::time::Duration::from_secs(10))
        .timeout(std::time::Duration::from_secs(60));
    let pem_path = ca
        .map(std::path::Path::to_path_buf)
        .or_else(|| std::env::var_os("SSL_CERT_FILE").map(std::path::PathBuf::from));
    let tr = |e: Box<dyn std::error::Error>| E::Transport(e.to_string());
    if let Some(path) = pem_path {
        let pem = std::fs::read(&path).map_err(|e| tr(e.into()))?;
        let certs = reqwest::Certificate::from_pem_bundle(&pem).map_err(|e| tr(e.into()))?;
        b = b.tls_certs_only(certs);
    }
    b.build().map_err(|e| tr(e.into()))
}

pub async fn stage_and_connect_from_stdin<R: Read>(
    c: &reqwest::Client,
    o: &StdinConnectOptions,
    r: &mut R,
) -> Result<Value, E> {
    let secret = read_token_from_reader(r)?;
    let (prov, host, kind, disp) = target_meta(&o.target);
    let mut stage_json = json!({
        "provider_id": prov, "method_kind": StageMethodKind::Token,
        "secret_payload": secret.as_str()?, "host": host, "credential_kind": kind, "account_hint": disp,
    });
    let encoded = enc(&stage_json);
    if let Some(Value::String(s)) = stage_json.get_mut("secret_payload") {
        s.zeroize();
    }
    drop(secret);
    let mut s_body = encoded?;
    let base = o.base_url.trim_end_matches('/');
    let (cid, adm) = match (o.command_id.as_deref(), o.admission.as_deref()) {
        (Some(id), Some(proof)) => (id.to_owned(), proof.to_owned()),
        _ => match mint_admission(c, base, &o.bearer_token).await {
            Ok(pair) => pair,
            Err(err) => {
                s_body.zeroize();
                return Err(err);
            }
        },
    };
    let s_resp = post_json(
        c,
        &format!("{base}{ROUTE_API_STAGE_CREDENTIAL}"),
        &o.bearer_token,
        (None, None),
        s_body,
    )
    .await?;
    let staged: StageCredentialResponse = serde_json::from_value(s_resp["data"].clone())
        .map_err(|_| E::InvalidResponse("handle".into()))?;
    let (method, mut payload) = build_cmd(&o.target, &staged.credential_handle);
    if let Some(d) = disp {
        payload["account_display"] = json!(d);
    }
    let hdr = (Some(cid.as_str()), Some(adm.as_str()));
    post_json(
        c,
        &format!("{base}/v1/commands/{method}"),
        &o.bearer_token,
        hdr,
        enc(&payload)?,
    )
    .await
}

async fn mint_admission(
    c: &reqwest::Client,
    base: &str,
    bearer: &str,
) -> Result<(String, String), E> {
    let url = format!("{base}{ROUTE_COMMAND_ADMISSIONS}");
    let resp = post_json(c, &url, bearer, (None, None), b"{}".to_vec()).await?;
    let src = if resp.get("command_id").is_some() {
        &resp
    } else {
        &resp["data"]
    };
    let take = |k: &str| {
        src[k]
            .as_str()
            .filter(|s| !s.is_empty())
            .map(str::to_owned)
            .ok_or_else(|| E::InvalidResponse(k.into()))
    };
    Ok((take("command_id")?, take("command_admission")?))
}

fn target_meta(t: &StdinTarget) -> (&str, Option<&str>, Option<CredentialKind>, Option<&str>) {
    match t {
        StdinTarget::Connect {
            provider_id,
            host,
            credential_kind,
            account_display,
        }
        | StdinTarget::Edit {
            provider_id,
            host,
            credential_kind,
            account_display,
            ..
        } => (
            provider_id,
            host.as_deref(),
            *credential_kind,
            account_display.as_deref(),
        ),
    }
}

fn enc(v: &Value) -> Result<Vec<u8>, E> {
    serde_json::to_vec(v).map_err(|_| E::InvalidResponse("encode".into()))
}

fn build_cmd(target: &StdinTarget, handle: &str) -> (&'static str, Value) {
    match target {
        StdinTarget::Connect {
            provider_id, host, ..
        } => {
            let mut b = json!({ "provider_id": provider_id, "setup_method": SetupMethodKind::Token, "credential_handle": handle });
            if let Some(h) = host {
                b["host"] = json!(h);
            }
            ("integration_connect", b)
        }
        StdinTarget::Edit {
            connection_id,
            expected_revision,
            ..
        } => (
            "integration_connection_edit",
            json!({ "connection_id": connection_id, "expected_revision": expected_revision, "credential_handle": handle }),
        ),
    }
}

async fn post_json(
    c: &reqwest::Client,
    url: &str,
    bearer: &str,
    (cid, adm): (Option<&str>, Option<&str>),
    body: Vec<u8>,
) -> Result<Value, E> {
    let mut req = c
        .post(url)
        .header("content-type", "application/json")
        .bearer_auth(bearer)
        .body(body);
    if let Some(id) = cid {
        req = req.header("checklist-command-id", id);
    }
    if let Some(a) = adm {
        req = req.header("checklist-command-admission", a);
    }
    let resp = req.send().await.map_err(|e| E::Transport(e.to_string()))?;
    let status = resp.status().as_u16();
    let raw = resp
        .bytes()
        .await
        .map_err(|e| E::Transport(e.to_string()))?;
    let body: Value = serde_json::from_slice(&raw)
        .unwrap_or_else(|_| json!({ "error": { "code": "INVALID_RESPONSE" } }));
    if !(200..300).contains(&status) {
        return Err(E::HttpStatus { status, body });
    }
    Ok(body)
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use super::*;

    #[test]
    fn api_stage_route_is_distinct_from_internal_edge_route() {
        assert_eq!(
            ROUTE_API_STAGE_CREDENTIAL,
            "/v1/integrations/credentials/stage"
        );
        assert_ne!(
            ROUTE_API_STAGE_CREDENTIAL,
            crate::protocol::ROUTE_STAGE_CREDENTIAL
        );
    }

    #[test]
    fn read_token_enforces_utf8_and_redacts_secret() {
        let mut valid = Cursor::new(b"tok_bridge_unit_test_01\n".to_vec());
        let secret = read_token_from_reader(&mut valid).unwrap();
        assert_eq!(secret.as_str().unwrap(), "tok_bridge_unit_test_01");
        assert_eq!(format!("{secret:?}"), "ZeroizingSecret([REDACTED])");

        let mut bad_utf8 = Cursor::new(vec![0xff, 0xfe, b'\n']);
        assert!(matches!(
            read_token_from_reader(&mut bad_utf8),
            Err(CliStdinError::InvalidUtf8)
        ));
    }

    #[test]
    fn build_cmd_produces_expected_connect_and_edit_envelopes() {
        let connect = StdinTarget::Connect {
            provider_id: "gitea".into(),
            host: Some("git.nalgrove.home.arpa".into()),
            credential_kind: None,
            account_display: None,
        };
        let (method, body) = build_cmd(&connect, "handle-1");
        assert_eq!(method, "integration_connect");
        assert_eq!(body["credential_handle"], "handle-1");
        assert_eq!(body["setup_method"], "token");
        assert_eq!(body["host"], "git.nalgrove.home.arpa");

        let edit = StdinTarget::Edit {
            connection_id: "conn-9".into(),
            provider_id: "github".into(),
            expected_revision: 7,
            host: None,
            credential_kind: None,
            account_display: None,
        };
        let (method, body) = build_cmd(&edit, "handle-2");
        assert_eq!(method, "integration_connection_edit");
        assert_eq!(body["connection_id"], "conn-9");
        assert_eq!(body["expected_revision"], 7);
        assert_eq!(body["credential_handle"], "handle-2");
    }
}
