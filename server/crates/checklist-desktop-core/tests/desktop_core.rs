use checklist_client_transport::health::Trust;
use checklist_desktop_core::config::{
    AppConfig, DEFAULT_WINDOW_HEIGHT, DEFAULT_WINDOW_WIDTH, MAX_WINDOW_EDGE, MIN_WINDOW_HEIGHT,
    MIN_WINDOW_WIDTH, UpdateStream, WindowGeometry, parse_pinned_origin,
};
use checklist_desktop_core::key_store::{MemoryOwnerKeyStore, OwnerKeyStore, RefreshCredentials};
use checklist_desktop_core::scope::{
    AdminArea, DesktopScope, MAX_SCOPE_PROJECTS, PageProject, SurfaceKind,
};
use checklist_desktop_core::transport::{
    DESKTOP_SSE_FRAME_LIMIT, DesktopTransport, OwnerCommandInput, OwnerHttpWriteInput,
    TransportReply,
};
use checklist_domain::identity::{Digest, Envelope, Signature, encode_secret};
use serde_json::{Value, json};
use std::sync::Arc;
use uuid::Uuid;

const PINNED_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";
const TRANSFER_ORIGIN: &str = "https://objects.nalgrove.home.arpa:9443";
const OTHER_ORIGIN: &str = "https://other.nalgrove.home.arpa:8443";

fn sample_token(kind: &str) -> String {
    let secret = encode_secret(&[7u8; 32]);
    format!("owner.{kind}.{}.{secret}", Uuid::new_v4())
}

fn sample_envelope(
    origin: &str,
    method: &str,
    project_id: Option<&str>,
    command_id: Uuid,
    args: &Value,
) -> Envelope {
    Envelope {
        v: 1,
        purpose: "owner_command".to_owned(),
        server_id: Uuid::new_v4(),
        incarnation: Uuid::new_v4(),
        origin: origin.to_owned(),
        issuer_id: "owner-1".to_owned(),
        issuer_generation: "1".to_owned(),
        challenge_id: Uuid::new_v4(),
        challenge_nonce: encode_secret(&[3u8; 32]),
        expires_at: "2027-01-01T00:00:00Z".to_owned(),
        method: method.to_owned(),
        project_id: project_id.map(str::to_owned),
        command_id,
        payload_sha256: Digest::command_payload(method, project_id, args).unwrap(),
    }
}

fn make_transport(transfer_origins: Vec<&str>) -> (Arc<MemoryOwnerKeyStore>, DesktopTransport) {
    let store = Arc::new(MemoryOwnerKeyStore::generate().unwrap());
    let cfg = AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default())
        .unwrap()
        .with_transfer_origins(transfer_origins.into_iter().map(str::to_owned).collect())
        .unwrap();
    let token = sample_token("access");
    let transport = DesktopTransport::new(cfg, &Trust::Platform, store.clone(), Some(&token)).unwrap();
    (store, transport)
}

#[test]
fn app_config_pins_https_origin_transfer_origins_update_stream_and_window_bounds() {
    let geometry = WindowGeometry {
        width: DEFAULT_WINDOW_WIDTH,
        height: DEFAULT_WINDOW_HEIGHT,
        x: Some(40),
        y: Some(60),
        maximized: false,
    };
    let cfg = AppConfig::new(PINNED_ORIGIN, UpdateStream::Testing, geometry)
        .unwrap()
        .with_transfer_origins(vec![TRANSFER_ORIGIN.to_owned()])
        .unwrap();
    assert_eq!(cfg.origin(), PINNED_ORIGIN);
    assert_eq!(cfg.transfer_origins(), &[TRANSFER_ORIGIN.to_owned()]);
    assert_eq!(cfg.update_stream().as_str(), "testing");
    assert_eq!(UpdateStream::parse("nightly").unwrap(), UpdateStream::Nightly);
    assert!(UpdateStream::parse("canary").is_err());

    let resized = cfg
        .with_update_stream(UpdateStream::Nightly)
        .with_window(WindowGeometry {
            width: MIN_WINDOW_WIDTH,
            height: MIN_WINDOW_HEIGHT,
            x: None,
            y: None,
            maximized: true,
        })
        .unwrap();
    assert!(resized.window().maximized);
    assert!(resized.with_transfer_origins(vec![TRANSFER_ORIGIN.to_owned(), TRANSFER_ORIGIN.to_owned()]).is_err());
    assert!(resized.with_transfer_origins(vec!["http://insecure.invalid".to_owned()]).is_err());
}

#[test]
fn app_config_rejects_bad_origins_and_window_bounds() {
    for bad_origin in [
        "http://checklist.nalgrove.home.arpa:8443",
        "https://checklist.nalgrove.home.arpa:443",
        "https://checklist.nalgrove.home.arpa:8443/v1",
        "https://user@checklist.nalgrove.home.arpa:8443",
        "https://CHECKLIST.nalgrove.home.arpa:8443",
    ] {
        assert!(parse_pinned_origin(bad_origin).is_err(), "{bad_origin}");
        assert!(AppConfig::new(bad_origin, UpdateStream::Nightly, WindowGeometry::default()).is_err());
    }
    let cfg =
        AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default()).unwrap();
    assert!(cfg.with_window(WindowGeometry { width: MIN_WINDOW_WIDTH - 1, ..WindowGeometry::default() }).is_err());
    assert!(cfg.with_window(WindowGeometry { height: MAX_WINDOW_EDGE + 1, ..WindowGeometry::default() }).is_err());
}

#[test]
fn owner_key_store_signs_verifies_and_pins_refresh_credentials_by_origin() {
    let store = MemoryOwnerKeyStore::generate().unwrap();
    let pk = store.public_key().unwrap();
    assert_eq!(store.public_key_fingerprint().unwrap(), pk.fingerprint());

    let args = json!({"title": "test"});
    let envelope = sample_envelope(PINNED_ORIGIN, "task_create", Some("proj-a"), Uuid::new_v4(), &args);
    let sig = store.sign_envelope(&envelope).unwrap();
    pk.verify(&envelope, &sig).unwrap();

    let mut wrong_version = envelope;
    wrong_version.v = 2;
    assert!(store.sign_envelope(&wrong_version).is_err());

    let creds =
        RefreshCredentials::new(PINNED_ORIGIN, "issuer-1", &sample_token("refresh")).unwrap();
    assert_eq!(creds.issuer_id(), "issuer-1");
    assert!(format!("{creds:?}").contains("<redacted>"));
    assert!(!format!("{creds:?}").contains(creds.refresh_token()));
    store.store_refresh_credentials(creds.clone()).unwrap();
    assert_eq!(store.load_refresh_credentials(PINNED_ORIGIN).unwrap(), Some(creds));
    assert_eq!(store.load_refresh_credentials(OTHER_ORIGIN).unwrap(), None);
    store.clear_refresh_credentials(OTHER_ORIGIN).unwrap();
    assert!(store.load_refresh_credentials(PINNED_ORIGIN).unwrap().is_some());
    store.clear_refresh_credentials(PINNED_ORIGIN).unwrap();
    assert_eq!(store.load_refresh_credentials(PINNED_ORIGIN).unwrap(), None);
}

#[test]
fn desktop_transport_matches_native_command_headers_flat_body_admission_and_digest() {
    let (store, transport) = make_transport(vec![]);
    assert_eq!(transport.config().origin(), PINNED_ORIGIN);
    assert_eq!(transport.key_fingerprint().unwrap(), store.public_key_fingerprint().unwrap());

    let read_req = transport
        .build_read_request("/v1/projects?limit=50", Some("\"etag-1\""))
        .unwrap();
    assert_eq!(read_req.url().as_str(), format!("{PINNED_ORIGIN}/v1/projects?limit=50"));
    assert_eq!(read_req.headers().get("if-none-match").unwrap(), "\"etag-1\"");
    assert!(read_req.headers().get("authorization").is_some());

    let command_id = Uuid::new_v4();
    let args = json!({"title": "Cross-platform desktop", "priority": "high"});
    let admission = "v1.YWJjZGVmZ2hpamtsbW5vcHFyc3R1dnd4eXowMTIzNDU2";
    let envelope = sample_envelope(PINNED_ORIGIN, "task_create", Some("proj-a"), command_id, &args);
    let cmd_req = transport
        .build_command_request(&OwnerCommandInput {
            method: "task_create",
            command_id,
            project_id: Some("proj-a"),
            args: &args,
            admission_proof: Some(admission),
            envelope: Some(&envelope),
        })
        .unwrap();
    assert_eq!(cmd_req.url().as_str(), format!("{PINNED_ORIGIN}/v1/commands/task_create"));
    // Exact server headers (`checklist-device-id`, `checklist-challenge-id`, `checklist-signature`, `checklist-command-admission`).
    assert_eq!(cmd_req.headers().get("checklist-device-id").unwrap(), "owner-1");
    assert_eq!(cmd_req.headers().get("checklist-challenge-id").unwrap(), envelope.challenge_id.to_string().as_str());
    assert_eq!(cmd_req.headers().get("checklist-command-id").unwrap(), command_id.to_string().as_str());
    assert_eq!(cmd_req.headers().get("checklist-command-admission").unwrap(), admission);
    assert!(cmd_req.headers().get("x-checklist-owner-signature").is_none());
    let sig_header = cmd_req.headers().get("checklist-signature").unwrap().to_str().unwrap();
    store.public_key().unwrap().verify(&envelope, &Signature::parse(sig_header).unwrap()).unwrap();

    // Flat top-level JSON body matching `checklist-api-registry-core/src/input.rs` (no nested `args` wrapper).
    let raw_body = cmd_req.body().unwrap().as_bytes().unwrap();
    let parsed_body: Value = serde_json::from_slice(raw_body).unwrap();
    assert_eq!(parsed_body, json!({"project_id": "proj-a", "title": "Cross-platform desktop", "priority": "high"}));

    // Tampered payload_sha256 must fail closed BEFORE signing.
    let mut tampered = envelope;
    tampered.payload_sha256 = Digest::hash(b"tampered");
    assert!(transport.build_command_request(&OwnerCommandInput {
        method: "task_create",
        command_id,
        project_id: Some("proj-a"),
        args: &args,
        admission_proof: Some(admission),
        envelope: Some(&tampered),
    }).is_err());
}

#[test]
fn desktop_transport_builds_http_writes_sse_and_origin_pinned_transfers() {
    let (store, transport) = make_transport(vec![TRANSFER_ORIGIN]);
    let command_id = Uuid::new_v4();
    let args = json!({"label": "Windows laptop"});
    let env = sample_envelope(PINNED_ORIGIN, "POST /v1/auth/owner/enrollments", None, command_id, &args);
    let http_write = transport
        .build_http_write_request(&OwnerHttpWriteInput {
            path: "/v1/auth/owner/enrollments",
            command_id,
            project_id: None,
            args: &args,
            admission_proof: Some("v1.proof123"),
            envelope: Some(&env),
        })
        .unwrap();
    assert_eq!(http_write.url().as_str(), format!("{PINNED_ORIGIN}/v1/auth/owner/enrollments"));
    let sig = http_write.headers().get("checklist-signature").unwrap().to_str().unwrap();
    store.public_key().unwrap().verify(&env, &Signature::parse(sig).unwrap()).unwrap();

    assert_eq!(DESKTOP_SSE_FRAME_LIMIT, 256 * 1024);
    let sse_req = transport.build_sse_request(Some("cursor-9")).unwrap();
    assert_eq!(sse_req.headers().get("last-event-id").unwrap(), "cursor-9");

    // Allowlisted transfer origin succeeds; arbitrary external HTTPS origin is rejected fail-closed (SSRF).
    let allowed_url = format!("{TRANSFER_ORIGIN}/checklist-managed/staging/a/b/c?sig=1");
    let upload_req = transport.build_upload_request(&allowed_url, vec![0x00, 0xff], "image/png").unwrap();
    assert_eq!(upload_req.method(), reqwest::Method::PUT);
    let dl_req = transport.build_download_request(&allowed_url, Some("bytes=0-15")).unwrap();
    assert_eq!(dl_req.headers().get("range").unwrap(), "bytes=0-15");

    assert!(transport.build_upload_request("https://evil.example/steal?sig=1", b"x".to_vec(), "image/png").is_err());
    assert!(transport.build_download_request("https://evil.example/steal?sig=1", None).is_err());

    let creds = RefreshCredentials::new(PINNED_ORIGIN, "owner-1", &sample_token("refresh")).unwrap();
    transport.key_store().store_refresh_credentials(creds.clone()).unwrap();
    assert_eq!(transport.key_store().load_refresh_credentials(PINNED_ORIGIN).unwrap(), Some(creds));
    transport.key_store().clear_refresh_credentials(PINNED_ORIGIN).unwrap();
    let reply = TransportReply {
        status: 200,
        etag: Some("\"e\"".to_owned()),
        content_type: "application/json".to_owned(),
        body: Some("{}".to_owned()),
    };
    assert_eq!(reply.status, 200);
}

#[test]
fn desktop_scope_enforces_workspace_revocation_and_admin_desk_rules() {
    let proj_a = PageProject::new("proj-a", "Alpha", false).unwrap();
    let proj_b = PageProject::new("proj-b", "Beta", false).unwrap();
    let mut scope = DesktopScope::new(
        SurfaceKind::Workspace { surface: "tickets".to_owned() },
        vec![proj_a.clone(), proj_b.clone()],
    )
    .unwrap();
    assert_eq!(scope.project_count(), 2);
    assert!(scope.allows_read_path(&format!("/v1/projects/{}/tickets", proj_a.selector)).is_ok());
    assert!(scope.allows_owner_command("task_create", Some("proj-a")).is_ok());
    assert!(scope.allows_owner_command("codex_thread_start", Some("proj-a")).is_err());

    assert!(scope.revoke_project("proj-a"));
    assert_eq!(scope.epoch(), 2);
    assert!(!scope.replace_projects(vec![proj_a.clone(), proj_b.clone()]).unwrap());
    assert!(!scope.allows_project(Some("proj-a")));
    assert!(!scope.replace_projects(vec![proj_b.clone()]).unwrap());
    assert!(scope.replace_projects(vec![proj_a, proj_b]).unwrap());

    let storage_admin = DesktopScope::new(
        SurfaceKind::Admin { area: AdminArea::Storage, installation_only: true },
        vec![],
    )
    .unwrap();
    assert!(storage_admin.allows_admin_request("storage", "1").is_ok());
    assert!(storage_admin.allows_admin_request("settings", "1").is_err());
    assert!(storage_admin.allows_admin_request("storage", "2").is_err());
    assert_eq!(MAX_SCOPE_PROJECTS, 2_048);
}
