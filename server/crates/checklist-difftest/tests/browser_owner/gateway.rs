use super::*;
use checklist_domain::identity::{Digest, Origin};
use checklist_store_runtime::identity::BrowserApproval;
use std::{
    env,
    io::Write,
    net::{Ipv4Addr, SocketAddr},
    path::PathBuf,
    process::Stdio,
    time::Duration,
};
use tokio::process::{Child, Command};
use uuid::Uuid;

const BROWSER_HOST: &str = "checklist-web.nalgrove.home.arpa:8444";
const API_HOST: &str = "checklist.nalgrove.home.arpa";
const GATEWAY: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 78);
const EDGE: Ipv4Addr = Ipv4Addr::new(127, 0, 0, 79);
const EDGE_KEY: &str = "synthetic-loopback-fixture-edge-token";

async fn check_denied_host_commands(gateway: &Gateway, csrf: &str, f: &Fixture) {
    let before = counts(f).await;
    for method in DENIED_HOST_COMMANDS {
        let path = format!("/v1/commands/{method}");
        let request = gateway
            .request(Method::POST, &path)
            .header(header::ORIGIN, ORIGIN)
            .header("x-checklist-web-csrf", csrf);
        let input = json!({"project_id":PROJECT,"args":{}});
        refused(json_post(request, input), StatusCode::FORBIDDEN, None).await;
    }
    assert_eq!(counts(f).await, before);
}

#[checklist_test_pg::pg_test]
async fn real_gateway_through_private_tls_executes_owner_commands() {
    let (f, agent) = seed_write_fixture().await;
    let (api, _tls) = Http::with_options(&f, None, true).await;
    let (gateway, _process) = Gateway::start(&f, &api).await;
    let csrf = gateway.establish().await;
    check_denied_host_commands(&gateway, &csrf, &f).await;
    check_invalid_write_headers(&gateway, &csrf).await;
    check_general_owner_commands(&gateway, &csrf).await;
    check_gateway_requests_and_messages(&gateway, &agent, &csrf).await;
    check_gateway_records(&f, &gateway.issuer).await;
}

async fn check_invalid_write_headers(gateway: &Gateway, csrf: &str) {
    let plain = request_args("answer");
    for invalid in [None, Some("wrong-csrf")] {
        refused(gateway.write(ANSWER, &plain, ORIGIN, invalid), StatusCode::FORBIDDEN, None).await;
    }
    refused(
        gateway.write(ANSWER, &plain, "https://wrong.example", Some(csrf)),
        StatusCode::FORBIDDEN,
        None,
    )
    .await;
}

async fn check_general_owner_commands(gateway: &Gateway, csrf: &str) {
    let created = gateway
        .submit_method(
            "task_create",
            Some(PROJECT),
            &json!({"title": "Gateway Ticket", "brief": "Created via gateway", "epic_id": "epic"}),
            csrf,
        )
        .await;
    assert_eq!(created["result"]["title"], "Gateway Ticket");
    let service = body(gateway.request(Method::GET, "/v1/service")).await;
    assert!(service["data"].is_object());
}

async fn check_gateway_requests_and_messages(gateway: &Gateway, agent: &str, csrf: &str) {
    for (action, id, state) in [
        (ANSWER, "answer", "answered"),
        (SNOOZE, "snooze", "pending"),
        (CANCEL, "cancel", "canceled"),
    ] {
        let response = gateway.submit(action, &request_args(id), csrf).await;
        assert_eq!(response["result"]["state"], state);
    }
    let ticket = json!({
        "task_id":"ticket-one",
        "body":"Gateway owner note",
        "requires_action":true,
        "content":{"schema_version":1,"blocks":[
            {"block_id":"note","type":"markdown","fallback":"Gateway owner note"}
        ]}
    });
    let note = gateway.submit(MESSAGE, &ticket, csrf).await;
    let path = format!(
        "/v1/projects/{}/history?task_id=ticket-one",
        browser_selector::encode(PROJECT).unwrap()
    );
    let history = body(gateway.request(Method::GET, &path)).await;
    assert!(history.to_string().contains(note["result"]["message_id"].as_str().unwrap()));
    let direct =
        json!({"body":"Gateway direct message","recipient":{"kind":"session","session_id":agent}});
    let delivery = gateway.submit(MESSAGE, &direct, csrf).await;
    assert_eq!(delivery["result"]["deliveries"][0]["recipient_session_id"], agent);
    assert_eq!(delivery["result"]["deliveries"][0]["state"], "queued");
}

async fn check_gateway_records(f: &Fixture, issuer: &str) {
    let proofs: i64 = sqlx::query_scalar(
        "SELECT count(*) FROM checklist.owner_proofs
         WHERE proof_kind='browser_authelia_session' AND device_id=$1 AND principal=$2",
    )
    .bind(issuer)
    .bind(OWNER_PRINCIPAL)
    .fetch_one(&f.pool)
    .await
    .unwrap();
    assert_eq!(proofs, 6);
    assert_eq!(f.count_responses().await, 1);
}

pub(super) struct Gateway {
    uri: String,
    client: reqwest::Client,
    session: std::sync::OnceLock<String>,
    pub(super) issuer: String,
}

struct Launch {
    config: PathBuf,
    binary: PathBuf,
    address: SocketAddr,
    issuer: String,
}

impl Launch {
    fn new(api: &Http, objects: Option<(SocketAddr, &str)>) -> Self {
        let root = PathBuf::from(
            env::var_os("CHECKLIST_GATEWAY_TEST_ROOT").expect("owned fixture artifact directory"),
        )
        .join(format!("gateway-{}", Uuid::new_v4()));
        assert!(root.is_absolute());
        std::fs::create_dir(&root).unwrap();
        let bin = PathBuf::from(
            env::var_os("CHECKLIST_GATEWAY_TEST_BIN").expect("feature-enabled gateway binary"),
        );
        let issuer = Uuid::new_v4().to_string();
        let reserve = std::net::TcpListener::bind((GATEWAY, 0)).unwrap();
        let address = reserve.local_addr().unwrap();
        let ca = root.join("ca.pem");
        std::fs::write(&ca, &api.certificate).unwrap();
        let edge = root.join("edge");
        use std::os::unix::fs::OpenOptionsExt;
        std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&edge)
            .unwrap()
            .write_all(EDGE_KEY.as_bytes())
            .unwrap();
        let mut extra = String::new();
        if let Some((obj_addr, obj_pem)) = objects {
            let obj_ca = root.join("object-ca.pem");
            let spool = root.join("spool");
            std::fs::write(&obj_ca, obj_pem).unwrap();
            use std::os::unix::fs::DirBuilderExt;
            std::fs::DirBuilder::new().mode(0o700).create(&spool).unwrap();
            extra = format!(
                "object_server_addr={:?}\nobject_authority=\"checklist-objects.nalgrove.home.arpa:9443\"\n\
                 object_ca_path={obj_ca:?}\nspool_dir={spool:?}\n",
                obj_addr.to_string(),
            );
        }
        let config = root.join("gateway.toml");
        let authority = format!("{API_HOST}:{}", api.endpoint.port());
        let volume = root.join("state");
        std::fs::write(&config, format!(
            "listen_addr={:?}\ncaddy_peer_ip=\"{EDGE}\"\nedge_token_file={edge:?}\n\
             expected_browser_host=\"{BROWSER_HOST}\"\nexpected_browser_origin=\"{ORIGIN}\"\nexpected_login=\"{LOGIN}\"\n\
             api_dial_addr={:?}\napi_sni_host=\"{API_HOST}\"\napi_authority={authority:?}\napi_ca_file={ca:?}\n\
             state_dir={volume:?}\nissuer_id={issuer:?}\nallow_owner_writes=true\nfixture_api_origin=\"https://identity.example\"\n{extra}",
            address.to_string(), api.endpoint.to_string(),
        )).unwrap();
        Self {
            config,
            binary: bin,
            address,
            issuer,
        }
    }

    fn command(&self) -> Command {
        let mut run = Command::new(&self.binary);
        run.arg("--config").arg(&self.config).kill_on_drop(true);
        run
    }

    async fn pair(&self, f: &Fixture) {
        let provisioning = self
            .command()
            .arg("--print-fingerprint")
            .output()
            .await
            .unwrap();
        assert!(
            provisioning.status.success(),
            "{}",
            String::from_utf8_lossy(&provisioning.stderr)
        );
        let fingerprint = String::from_utf8(provisioning.stdout).unwrap();
        let digest: Digest = serde_json::from_value(json!(fingerprint.trim())).unwrap();
        let input: BrowserApproval = serde_json::from_value(json!({
            "issuer_id":self.issuer,"login":LOGIN,"web_origin":ORIGIN,"fingerprint":digest,"reason":"gateway loopback fixture",
            "projects":[{"project_id":PROJECT,"capabilities":[
                "projects_read","needs_you_read","ticket_detail_read","agents_read",
                "human_request_answer","human_request_snooze","human_request_cancel","message_send"
            ]}]
        })).unwrap();
        let approval = f
            .service
            .approve_browser_reader(&f.operator, input, &Origin::parse(ORIGIN).unwrap())
            .await
            .unwrap();
        let mut process = self
            .command()
            .arg("--pair")
            .stdin(Stdio::piped())
            .spawn()
            .unwrap();
        {
            use tokio::io::AsyncWriteExt;
            let mut pipe = process.stdin.take().unwrap();
            let input = json!({"approval_id":approval.approval_id,"code":approval.code});
            pipe.write_all(input.to_string().as_bytes()).await.unwrap();
        }
        assert!(process.wait().await.unwrap().success(), "gateway pairing");
    }
}

impl Gateway {
    pub(super) async fn start(f: &Fixture, api: &Http) -> (Self, Child) {
        Self::start_with_objects(f, api, None).await
    }

    pub(super) async fn start_with_objects(
        f: &Fixture,
        api: &Http,
        objects: Option<(SocketAddr, &str)>,
    ) -> (Self, Child) {
        let launch = Launch::new(api, objects);
        launch.pair(f).await;
        let process = launch.command().stdout(Stdio::null()).spawn().unwrap();
        let client = reqwest::Client::builder()
            .no_proxy()
            .http1_only()
            .local_address(std::net::IpAddr::V4(EDGE))
            .timeout(Duration::from_secs(5))
            .build()
            .unwrap();
        let gateway = Self {
            uri: format!("http://{}", launch.address),
            client,
            issuer: launch.issuer,
            session: std::sync::OnceLock::new(),
        };
        for _ in 0..100 {
            let ready = gateway.request(Method::GET, "/_health/ready").send().await;
            if ready.is_ok_and(|reply| reply.status() == StatusCode::NO_CONTENT) {
                return (gateway, process);
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("gateway did not become ready");
    }

    pub(super) fn request(&self, method: Method, path: &str) -> RequestBuilder {
        let request = self
            .client
            .request(method, format!("{}{path}", self.uri))
            .header(header::HOST, BROWSER_HOST)
            .header("x-checklist-edge-token", EDGE_KEY)
            .header("x-checklist-verified-user", LOGIN)
            .header("x-checklist-verified-origin", ORIGIN)
            .header("sec-fetch-site", "same-origin")
            .header("sec-fetch-mode", "cors")
            .header("sec-fetch-dest", "empty");
        if let Some(token) = self.session.get() {
            request.header(header::COOKIE, format!("__Host-checklist-session={token}"))
        } else {
            request
        }
    }

    pub(super) async fn establish(&self) -> String {
        let open = self
            .request(Method::GET, "/v1/web/session")
            .send()
            .await
            .unwrap();
        assert_eq!(open.status(), StatusCode::OK);
        let cookie = open.headers()["x-checklist-set-session-token"]
            .to_str()
            .unwrap()
            .to_owned();
        self.session.set(cookie).unwrap();
        let payload: Value = serde_json::from_slice(&open.bytes().await.unwrap()).unwrap();
        payload["data"]["csrf_token"].as_str().unwrap().to_owned()
    }

    fn write(
        &self,
        action: BrowserAction,
        args: &Value,
        origin: &str,
        csrf: Option<&str>,
    ) -> RequestBuilder {
        let path = format!("/v1/commands/{}", action.method());
        let request = self
            .request(Method::POST, &path)
            .header(header::ORIGIN, origin);
        let request = if let Some(token) = csrf {
            request.header("x-checklist-web-csrf", token)
        } else {
            request
        };
        json_post(request, json!({"project_id":PROJECT,"args":args}))
    }

    async fn submit(&self, action: BrowserAction, args: &Value, csrf: &str) -> Value {
        let result = body(self.write(action, args, ORIGIN, Some(csrf))).await;
        assert_eq!(result["proof_kind"], "browser_authelia_session");
        result
    }

    pub(super) async fn submit_method(
        &self,
        method: &str,
        project: Option<&str>,
        args: &Value,
        csrf: &str,
    ) -> Value {
        let result = self.post_owner_json(&format!("/v1/commands/{method}"), project, args, csrf).await;
        assert_eq!(result["proof_kind"], "browser_authelia_session");
        result
    }

    pub(super) async fn post_owner_json(
        &self,
        path: &str,
        project: Option<&str>,
        args: &Value,
        csrf: &str,
    ) -> Value {
        let mut payload = json!({"args": args});
        if let Some(p) = project {
            payload["project_id"] = json!(p);
        }
        let req = self
            .request(Method::POST, path)
            .header(header::ORIGIN, ORIGIN)
            .header("x-checklist-web-csrf", csrf);
        body(json_post(req, payload)).await
    }

    pub(super) async fn put_upload(
        &self,
        path: &str,
        upload_token: &str,
        bytes: Vec<u8>,
        content_type: &str,
        csrf: &str,
    ) -> Value {
        let req = self
            .request(Method::PUT, path)
            .header(header::ORIGIN, ORIGIN)
            .header(header::CONTENT_TYPE, content_type)
            .header("x-checklist-web-csrf", csrf)
            .header("x-checklist-upload-token", upload_token)
            .body(bytes);
        body(req).await
    }
}
