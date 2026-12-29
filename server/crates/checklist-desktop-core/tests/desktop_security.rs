use checklist_client_transport::health::Trust;
use checklist_desktop_core::bridge::{DesktopBridge, DesktopRuntime};
use checklist_desktop_core::bridge_protocol::BridgeCapabilities;
use checklist_desktop_core::config::{AppConfig, UpdateStream, WindowGeometry};
use checklist_desktop_core::error::DesktopError;
use checklist_desktop_core::hooks::HeadlessHostHooks;
use checklist_desktop_core::key_store::MemoryOwnerKeyStore;
use checklist_desktop_core::scope::{AdminArea, DesktopScope, PageProject, SurfaceKind};
use checklist_desktop_core::transport::{DesktopTransport, OwnerCommandInput};
use serde_json::json;
use std::collections::BTreeMap;
use std::sync::Arc;
use uuid::Uuid;

const PINNED_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";

fn scoped_workspace(projects: Vec<PageProject>) -> DesktopScope {
    DesktopScope::new(
        SurfaceKind::Workspace { surface: "tickets".to_owned() },
        projects,
    )
    .unwrap()
}

fn bridge_with_actions(actions: Vec<&str>) -> (Uuid, PageProject, PageProject, DesktopBridge) {
    let view = Uuid::new_v4();
    let proj_a = PageProject::new("proj-a", "Alpha", false).unwrap();
    let proj_b = PageProject::new("proj-b", "Beta", false).unwrap();
    let scope = scoped_workspace(vec![proj_a.clone()]);
    let store = Arc::new(MemoryOwnerKeyStore::generate().unwrap());
    let cfg = AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default()).unwrap();
    let transport = DesktopTransport::new(cfg, &Trust::Platform, store, None).unwrap();
    let hooks = Arc::new(HeadlessHostHooks::new(UpdateStream::Nightly, "0.9.0"));
    let caps = BridgeCapabilities {
        chrome: "host".to_owned(),
        actions: actions.into_iter().map(str::to_owned).collect(),
        capabilities: vec![],
        requests: vec![],
        start: BTreeMap::from([("surface".to_owned(), "tickets".to_owned())]),
        place: String::new(),
        modifier: "Ctrl".to_owned(),
    };
    let mut bridge = DesktopBridge::new(view, caps, scope, transport, hooks).unwrap();
    let open = json!({"operation": "open", "version": "1", "view": view.to_string(), "number": "1"}).to_string();
    assert!(bridge.dispatch_sync(&open).ok);
    (view, proj_a, proj_b, bridge)
}

#[test]
fn scope_blocks_percent_encoding_desync_web_prefix_fragments_and_dangerous_routes() {
    let proj_a = PageProject::new("proj-a", "Alpha", false).unwrap();
    let proj_b = PageProject::new("proj-b", "Beta", false).unwrap();
    let scope = scoped_workspace(vec![proj_a.clone()]);

    // Legitimate in-scope reads pass.
    assert!(scope.allows_read_path(&format!("/v1/projects/{}/tickets", proj_a.selector)).is_ok());
    assert!(scope.allows_read_path(&format!("/v1/web/projects/{}/attachments", proj_a.selector)).is_ok());
    assert!(scope.allows_read_path("/v1/workspace?project_id=proj-a").is_ok());

    // Adversarial bypass vectors MUST ALL fail closed.
    let forbidden = [
        // Percent-encoded query key & value desyncs
        "/v1/workspace?%70roject_id=proj-b".to_owned(),
        "/v1/workspace?PROJECT_ID=proj-b".to_owned(),
        "/v1/workspace?project_id=%70roj-b".to_owned(),
        "/v1/workspace?project_id=%25701_70726f6a2d61".to_owned(),
        "/v1/workspace?project_id=proj-a&project_id=proj-b".to_owned(),
        "/v1/workspace?project_id=proj-a&%70roject_id=proj-a".to_owned(),
        "/v1/workspace?project_id=".to_owned(),
        // /v1/web/projects/<other_selector> bypass & percent-encoded path segments
        format!("/v1/web/projects/{}/attachments", proj_b.selector),
        "/v1/web/projects".to_owned(),
        format!("/v1/%70rojects/{}/tickets", proj_b.selector),
        format!("/v1/web/%70rojects/{}/attachments", proj_b.selector),
        // Non-read / dangerous endpoints (exact and subpath)
        "/v1/commands".to_owned(),
        "/v1/commands/task_create".to_owned(),
        "/v1/%63ommands/task_create".to_owned(),
        "/v1/auth".to_owned(),
        "/v1/auth/session".to_owned(),
        "/v1/events".to_owned(),
        "/v1/events/stream".to_owned(),
        "/mcp".to_owned(),
        "/mcp/tools".to_owned(),
        // Fragments and traversal
        "/v1/workspace#project_id=proj-b".to_owned(),
        "/v1/projects/../commands/task_create".to_owned(),
        "/v1/projects/%2e%2e/commands/task_create".to_owned(),
        "/v1/projects/p1_70\\tickets".to_owned(),
        "https://evil.example/v1/projects".to_owned(),
    ];
    for path in forbidden {
        assert!(scope.allows_read_path(&path).is_err(), "must reject {path}");
    }
}

#[test]
fn scope_fails_closed_when_empty_and_enforces_admin_single_project_on_replace() {
    let proj_a = PageProject::new("proj-a", "Alpha", false).unwrap();
    let proj_b = PageProject::new("proj-b", "Beta", false).unwrap();

    // Installation-only admin scope has empty projects -> must reject unscoped reads.
    let install_only = DesktopScope::new(
        SurfaceKind::Admin { area: AdminArea::Storage, installation_only: true },
        vec![],
    )
    .unwrap();
    for path in ["/v1/workspace", "/v1/projects", "/v1/queries/integration_providers"] {
        assert!(install_only.allows_read_path(path).is_err(), "empty scope must reject {path}");
    }

    // Revoking the last project in a workspace also fails closed on unscoped reads.
    let mut workspace = scoped_workspace(vec![proj_a.clone()]);
    assert!(workspace.allows_read_path("/v1/workspace").is_ok());
    assert!(workspace.revoke_project("proj-a"));
    for path in ["/v1/workspace", "/v1/projects", "/v1/queries/integration_providers"] {
        assert!(workspace.allows_read_path(path).is_err(), "revoked empty scope must reject {path}");
    }

    // Project-bound Admin surface enforces projects.len() == 1 and bound project identity on replace_projects.
    let mut admin = DesktopScope::new(
        SurfaceKind::Admin { area: AdminArea::Settings, installation_only: false },
        vec![proj_a.clone()],
    )
    .unwrap();
    assert!(admin.replace_projects(vec![]).is_err());
    assert!(admin.replace_projects(vec![proj_a.clone(), proj_b.clone()]).is_err());
    assert!(admin.replace_projects(vec![proj_b]).is_err());
    let mut updated_a = proj_a.clone();
    updated_a.name = "Alpha Renamed".to_owned();
    assert!(admin.replace_projects(vec![updated_a]).unwrap());
    assert!(admin.revoke_project("proj-a"));
    assert!(!admin.replace_projects(vec![proj_a]).unwrap());
    assert_eq!(admin.project_count(), 0);
}

#[test]
fn bridge_rejects_ssrf_readonly_writes_invalid_base64_and_cross_project_uploads() {
    let (view, proj_a, proj_b, mut ro_bridge) = bridge_with_actions(vec![]);
    let valid_upload_a = format!("/v1/web/projects/{}/uploads/{}", proj_a.selector, Uuid::new_v4());

    // Read-only bridge rejects httpWrite and uploadBytes.
    let ro_http = json!({
        "operation": "httpWrite", "version": "1", "view": view.to_string(), "number": "2",
        "path": "/v1/auth/owner/enrollments", "project_id": "", "command_id": Uuid::new_v4().to_string(), "body": "{}"
    }).to_string();
    assert!(matches!(ro_bridge.prepare_request(&ro_http), Err(DesktopError::ScopeDenied(_))));

    let ro_upload = json!({
        "operation": "uploadBytes", "version": "1", "view": view.to_string(), "number": "3",
        "path": valid_upload_a, "upload_token": "tok", "content_type": "image/png", "bytes_base64": "AP+JUE5H"
    }).to_string();
    assert!(matches!(ro_bridge.prepare_request(&ro_upload), Err(DesktopError::ScopeDenied(_))));

    // External URL SSRF attempts on downloadBytes fail closed even on writable bridges.
    let (view2, proj_a2, _, mut rw_bridge) = bridge_with_actions(vec!["*"]);
    let ssrf_dl = json!({
        "operation": "downloadBytes", "version": "1", "view": view2.to_string(), "number": "2",
        "path": "https://evil.example/steal?sig=1", "range": ""
    }).to_string();
    assert!(rw_bridge.prepare_request(&ssrf_dl).is_err());

    // Out-of-scope project uploadBytes fails closed.
    let other_upload = format!("/v1/web/projects/{}/uploads/{}", proj_b.selector, Uuid::new_v4());
    let cross_upload = json!({
        "operation": "uploadBytes", "version": "1", "view": view2.to_string(), "number": "3",
        "path": other_upload, "upload_token": "tok", "content_type": "image/png", "bytes_base64": "AP+JUE5H"
    }).to_string();
    assert!(matches!(rw_bridge.prepare_request(&cross_upload), Err(DesktopError::ScopeDenied(_))));

    // Invalid base64 (bad length, non-alphabet, non-canonical trailing bits) fails closed.
    let valid_upload_a2 = format!("/v1/web/projects/{}/uploads/{}", proj_a2.selector, Uuid::new_v4());
    for (num, bad_b64) in [("4", "abc"), ("5", "!!!!"), ("6", "/x==")] {
        let msg = json!({
            "operation": "uploadBytes", "version": "1", "view": view2.to_string(), "number": num,
            "path": valid_upload_a2, "upload_token": "tok", "content_type": "application/octet-stream", "bytes_base64": bad_b64
        }).to_string();
        assert!(matches!(rw_bridge.prepare_request(&msg), Err(DesktopError::InvalidProtocol(_))), "bad base64 {bad_b64}");
    }

    // Mismatched route project vs body project_id in httpWrite fails closed.
    let bad_http = json!({
        "operation": "httpWrite", "version": "1", "view": view2.to_string(), "number": "7",
        "path": format!("/v1/projects/{}/uploads", proj_b.selector),
        "project_id": "proj-a", "command_id": Uuid::new_v4().to_string(), "body": "{}"
    }).to_string();
    assert!(matches!(rw_bridge.prepare_request(&bad_http), Err(DesktopError::ScopeDenied(_))));
}

#[test]
fn transport_rejects_reserved_keys_in_args_bad_admission_and_unconfigured_transfer_origin() {
    let store = Arc::new(MemoryOwnerKeyStore::generate().unwrap());
    let cfg = AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default()).unwrap();
    let transport = DesktopTransport::new(cfg, &Trust::Platform, store, None).unwrap();

    // Reserved keys inside args cannot spoof top-level project_id/command_id/if_match.
    for bad_args in [
        json!({"project_id": "proj-b", "title": "spoof"}),
        json!({"command_id": Uuid::new_v4().to_string()}),
        json!({"if_match": "\"1-abc\""}),
    ] {
        let res = transport.build_command_request(&OwnerCommandInput {
            method: "task_create",
            command_id: Uuid::new_v4(),
            project_id: Some("proj-a"),
            args: &bad_args,
            admission_proof: None,
            envelope: None,
        });
        assert!(res.is_err());
    }

    // Invalid admission header fails closed.
    assert!(transport.build_command_request(&OwnerCommandInput {
        method: "task_create",
        command_id: Uuid::new_v4(),
        project_id: Some("proj-a"),
        args: &json!({}),
        admission_proof: Some("bad\r\nheader"),
        envelope: None,
    }).is_err());

    // Default AppConfig has empty transfer_origins -> external HTTPS transfer host is refused.
    assert!(transport.build_download_request("https://evil.example/steal?sig=1", None).is_err());
    assert!(transport.build_upload_request("https://evil.example/steal?sig=1", b"x".to_vec(), "image/png").is_err());
    // Same pinned server origin transfer URL is allowed.
    let same_origin = format!("{PINNED_ORIGIN}/checklist-managed/staging/a/b/c?sig=1");
    assert!(transport.build_download_request(&same_origin, Some("bytes=0-3")).is_ok());
    assert!(transport.build_download_request(&same_origin, Some("bytes=5-2")).is_err());
}
