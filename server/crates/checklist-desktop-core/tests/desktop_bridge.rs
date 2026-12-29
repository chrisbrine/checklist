use checklist_client_transport::health::Trust;
use checklist_desktop_core::bridge::{BridgeDispatch, DesktopBridge, DesktopRuntime};
use checklist_desktop_core::bridge_protocol::{
    BridgeCapabilities, BridgeOperation, BridgeRequest, MAX_REQUEST_NUMBER, PROTOCOL_VERSION,
    parse_view_cursor,
};
use checklist_desktop_core::config::{AppConfig, UpdateStream, WindowGeometry};
use checklist_desktop_core::error::DesktopError;
use checklist_desktop_core::hooks::{
    DesktopHostHooks, FilePickerOptions, HeadlessHostHooks, NotificationRequest, PickedFile,
    UpdateAction, UpdateState, UpdateStatus,
};
use checklist_desktop_core::key_store::MemoryOwnerKeyStore;
use checklist_desktop_core::scope::{DesktopScope, PageProject, SurfaceKind};
use checklist_desktop_core::transport::DesktopTransport;
use serde_json::{Value, json};
use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};
use uuid::Uuid;

const PINNED_ORIGIN: &str = "https://checklist.nalgrove.home.arpa:8443";
const TRANSFER_ORIGIN: &str = "https://objects.nalgrove.home.arpa:9443";

struct RecordingHooks {
    picked: Vec<PickedFile>,
    revealed: Mutex<Vec<String>>,
    clipboard: Mutex<Vec<String>>,
    notices: Mutex<Vec<NotificationRequest>>,
    status: Mutex<UpdateStatus>,
}

impl RecordingHooks {
    fn new(stream: UpdateStream) -> Self {
        Self {
            picked: vec![PickedFile {
                handle: "h-1".to_owned(),
                name: "sprite.png".to_owned(),
                size_bytes: 128,
                media_type: "image/png".to_owned(),
            }],
            revealed: Mutex::new(Vec::new()),
            clipboard: Mutex::new(Vec::new()),
            notices: Mutex::new(Vec::new()),
            status: Mutex::new(UpdateStatus {
                stream,
                current_version: "0.9.0".to_owned(),
                available_version: Some("0.9.1-nightly".to_owned()),
                state: UpdateState::Available,
                message: Some("Update available".to_owned()),
            }),
        }
    }
}

impl DesktopHostHooks for RecordingHooks {
    fn pick_files(&self, _options: &FilePickerOptions) -> Result<Vec<PickedFile>, DesktopError> {
        Ok(self.picked.clone())
    }

    fn reveal_path(&self, handle: &str) -> Result<(), DesktopError> {
        self.revealed.lock().unwrap().push(handle.to_owned());
        Ok(())
    }

    fn write_clipboard(&self, text: &str) -> Result<(), DesktopError> {
        self.clipboard.lock().unwrap().push(text.to_owned());
        Ok(())
    }

    fn notify(&self, notice: &NotificationRequest) -> Result<(), DesktopError> {
        self.notices.lock().unwrap().push(notice.clone());
        Ok(())
    }

    fn update_status(&self) -> Result<UpdateStatus, DesktopError> {
        Ok(self.status.lock().unwrap().clone())
    }

    fn handle_update(&self, action: UpdateAction) -> Result<UpdateStatus, DesktopError> {
        let mut status = self.status.lock().unwrap();
        match action {
            UpdateAction::Check => status.state = UpdateState::Available,
            UpdateAction::Apply => status.state = UpdateState::ReadyToRestart,
            UpdateAction::SwitchStream { stream } => {
                status.stream = stream;
                status.state = UpdateState::Idle;
                status.available_version = None;
            }
        }
        Ok(status.clone())
    }
}

fn build_bridge(
    actions: Vec<&str>,
    open_now: bool,
) -> (Uuid, PageProject, Arc<RecordingHooks>, DesktopBridge) {
    let view = Uuid::new_v4();
    let proj_a = PageProject::new("proj-a", "Alpha", false).unwrap();
    let scope = DesktopScope::new(
        SurfaceKind::Workspace { surface: "tickets".to_owned() },
        vec![proj_a.clone()],
    )
    .unwrap();
    let store = Arc::new(MemoryOwnerKeyStore::generate().unwrap());
    let cfg = AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default())
        .unwrap()
        .with_transfer_origins(vec![TRANSFER_ORIGIN.to_owned()])
        .unwrap();
    let transport = DesktopTransport::new(cfg, &Trust::Platform, store, None).unwrap();
    let hooks = Arc::new(RecordingHooks::new(UpdateStream::Testing));
    let caps = BridgeCapabilities {
        chrome: "app".to_owned(),
        actions: actions.into_iter().map(str::to_owned).collect(),
        capabilities: vec!["open_ticket".to_owned()],
        requests: vec!["open_ticket".to_owned()],
        start: BTreeMap::from([("surface".to_owned(), "tickets".to_owned())]),
        place: String::new(),
        modifier: "Ctrl".to_owned(),
    };
    let mut bridge = DesktopBridge::new(view, caps, scope, transport, hooks.clone()).unwrap();
    if open_now {
        let open = json!({"operation": "open", "version": "1", "view": view.to_string(), "number": "1"}).to_string();
        assert!(bridge.dispatch_sync(&open).ok);
    }
    (view, proj_a, hooks, bridge)
}

#[test]
fn desktop_bridge_validates_protocol_v1_handshake_and_reads() {
    let (view, proj_a, _, mut bridge) = build_bridge(vec!["*"], false);
    assert_eq!((bridge.view(), PROTOCOL_VERSION, MAX_REQUEST_NUMBER), (view, "1", 9_007_199_254_740_991));

    let pre_open = json!({"operation": "read", "version": "1", "view": view.to_string(), "number": "1", "path": "/v1/projects", "validator": ""}).to_string();
    assert!(!bridge.dispatch_sync(&pre_open).ok);
    let wrong_ver = json!({"operation": "open", "version": "2", "view": view.to_string(), "number": "2"}).to_string();
    assert!(BridgeRequest::parse(&wrong_ver, view, 1).is_err());
    let wrong_view = json!({"operation": "open", "version": "1", "view": Uuid::new_v4().to_string(), "number": "2"}).to_string();
    assert!(BridgeRequest::parse(&wrong_view, view, 1).is_err());
    assert!(BridgeOperation::parse("arbitrary_eval").is_err());
    assert!(BridgeOperation::parse("upload_transfer").is_err());
    assert!(BridgeOperation::parse("download_transfer").is_err());

    let open_msg = json!({"operation": "open", "version": "1", "view": view.to_string(), "number": "2"}).to_string();
    let opened = bridge.dispatch_sync(&open_msg);
    assert!(opened.ok && bridge.is_opened());
    assert!(opened.to_json().unwrap().contains("\"chrome\":\"app\""));

    let read_msg = json!({
        "operation": "read", "version": "1", "view": view.to_string(), "number": "3",
        "path": format!("/v1/projects/{}/tickets", proj_a.selector), "validator": ""
    })
    .to_string();
    assert!(matches!(bridge.prepare_request(&read_msg).unwrap(), BridgeDispatch::HttpRead { .. }));
}

#[test]
fn desktop_bridge_prepares_commands_and_http_writes() {
    let (view, proj_a, _, mut bridge) = build_bridge(vec!["*"], true);
    let cmd_msg = json!({
        "operation": "command", "version": "1", "view": view.to_string(), "number": "2",
        "method": "task_create", "project_id": "proj-a", "command_id": Uuid::new_v4().to_string(),
        "body": "{\"title\":\"Ship desktop\"}"
    })
    .to_string();
    assert!(matches!(bridge.prepare_request(&cmd_msg).unwrap(), BridgeDispatch::HttpCommand { .. }));

    // Unified protocol v1 `httpWrite` matches apps/web/desktop-adapter.js 1:1.
    let http_write_msg = json!({
        "operation": "httpWrite", "version": "1", "view": view.to_string(), "number": "3",
        "path": format!("/v1/projects/{}/uploads", proj_a.selector),
        "project_id": "proj-a",
        "command_id": Uuid::new_v4().to_string(),
        "body": "{\"bytes\":6}"
    })
    .to_string();
    let BridgeDispatch::HttpWrite { request, project_id, .. } = bridge.prepare_request(&http_write_msg).unwrap() else {
        panic!("expected HttpWrite");
    };
    assert_eq!(project_id.as_deref(), Some("proj-a"));
    assert_eq!(request.url().origin().ascii_serialization(), PINNED_ORIGIN);
}

#[test]
fn desktop_bridge_decodes_binary_upload_bytes_and_pins_scoped_downloads() {
    let (view, proj_a, _, mut bridge) = build_bridge(vec!["*"], true);
    let upload_path = format!("/v1/web/projects/{}/uploads/{}", proj_a.selector, Uuid::new_v4());
    // Binary PNG magic bytes [0x00, 0xff, 0x89, 0x50, 0x4e, 0x47] encoded as base64 "AP+JUE5H".
    let upload = json!({
        "operation": "uploadBytes", "version": "1", "view": view.to_string(), "number": "2",
        "path": upload_path,
        "upload_token": "tok-1",
        "content_type": "image/png",
        "bytes_base64": "AP+JUE5H"
    })
    .to_string();
    let BridgeDispatch::HttpTransfer { request, .. } = bridge.prepare_request(&upload).unwrap() else {
        panic!("expected HttpTransfer");
    };
    assert_eq!(request.method(), reqwest::Method::PUT);
    assert_eq!(request.url().origin().ascii_serialization(), PINNED_ORIGIN);
    assert_eq!(request.body().unwrap().as_bytes().unwrap(), &[0x00, 0xff, 0x89, 0x50, 0x4e, 0x47]);

    let download = json!({
        "operation": "downloadBytes", "version": "1", "view": view.to_string(), "number": "3",
        "path": format!("/v1/web/projects/{}/attachments/a1/preview", proj_a.selector),
        "range": "bytes=0-15"
    })
    .to_string();
    let BridgeDispatch::HttpTransfer { request: dl_req, .. } = bridge.prepare_request(&download).unwrap() else {
        panic!("expected HttpTransfer");
    };
    assert_eq!(dl_req.url().origin().ascii_serialization(), PINNED_ORIGIN);
    assert_eq!(dl_req.headers().get("range").unwrap(), "bytes=0-15");

    // Host-side signed transfer API accepts allowlisted transfer origin and rejects external URLs.
    let signed = format!("{TRANSFER_ORIGIN}/checklist-managed/staging/a/b/c?sig=1");
    assert!(bridge.prepare_signed_upload(&signed, vec![1, 2], "image/png").is_ok());
    assert!(bridge.prepare_signed_download(&signed, Some("bytes=0-1")).is_ok());
    assert!(bridge.prepare_signed_download("https://evil.example/steal?sig=1", None).is_err());

    let headless = HeadlessHostHooks::new(UpdateStream::Nightly, "0.9.0");
    assert_eq!(headless.handle_update(UpdateAction::Check).unwrap().state, UpdateState::UpToDate);
    assert!(headless.handle_update(UpdateAction::Apply).is_err());
}

#[test]
fn desktop_bridge_dispatches_host_hooks_and_update_channels() {
    let (view, _, hooks, mut bridge) = build_bridge(vec!["*"], true);
    let pick = json!({"operation": "host_pick_files", "version": "1", "view": view.to_string(), "number": "2", "options": json!({"title": "Attach", "multiple": false, "allowed_extensions": ["png"]}).to_string()}).to_string();
    assert_eq!(bridge.dispatch_sync(&pick).data["files"][0]["name"], "sprite.png");

    let reveal = json!({"operation": "host_reveal", "version": "1", "view": view.to_string(), "number": "3", "handle": "h-1"}).to_string();
    assert!(bridge.dispatch_sync(&reveal).ok);
    assert_eq!(hooks.revealed.lock().unwrap().as_slice(), ["h-1"]);

    let clip = json!({"operation": "host_clipboard", "version": "1", "view": view.to_string(), "number": "4", "text": "CL-1021"}).to_string();
    assert!(bridge.dispatch_sync(&clip).ok);

    let notify = json!({"operation": "host_notify", "version": "1", "view": view.to_string(), "number": "5", "notice": json!({"title": "Needs You", "body": "Ready", "project_id": "proj-a"}).to_string()}).to_string();
    assert!(bridge.dispatch_sync(&notify).ok);

    let status_msg = json!({"operation": "host_update_status", "version": "1", "view": view.to_string(), "number": "6"}).to_string();
    assert_eq!(bridge.dispatch_sync(&status_msg).data["update"]["stream"], "testing");

    let apply_msg = json!({"operation": "host_update_action", "version": "1", "view": view.to_string(), "number": "7", "action": json!({"action": "apply"}).to_string()}).to_string();
    assert_eq!(bridge.dispatch_sync(&apply_msg).data["update"]["state"], "ready_to_restart");

    let switch_msg = json!({"operation": "host_update_action", "version": "1", "view": view.to_string(), "number": "8", "action": json!({"action": "switch_stream", "stream": "nightly"}).to_string()}).to_string();
    assert_eq!(bridge.dispatch_sync(&switch_msg).data["update"]["stream"], "nightly");

    let win_msg = json!({"operation": "host_window_geometry", "version": "1", "view": view.to_string(), "number": "9", "geometry": json!({"width": 1000, "height": 700, "maximized": false}).to_string()}).to_string();
    assert_eq!(bridge.dispatch_sync(&win_msg).data["window"]["width"], 1000);
}

#[test]
fn desktop_bridge_streams_events_revokes_updates_transfer_origins_and_closes() {
    let (view, _, _, mut bridge) = build_bridge(vec!["*"], true);
    bridge.set_transfer_origins(vec![TRANSFER_ORIGIN.to_owned()]).unwrap();
    let sub = json!({"operation": "subscribe", "version": "1", "view": view.to_string(), "number": "2", "after": "view_0"}).to_string();
    assert!(bridge.dispatch_sync(&sub).ok);
    assert_eq!(bridge.emit_change("proj-a", "task", "t-1", vec!["tickets".to_owned()]).unwrap().sequence, 1);
    assert_eq!(parse_view_cursor("view_1", 1).unwrap(), 1);
    assert_eq!(bridge.emit_heartbeat().unwrap().event_type, "heartbeat");
    assert_eq!(bridge.revoke_project("proj-a").unwrap().event_type, "reset");
    assert!(bridge.replace_projects(vec![]).unwrap().is_none());
    assert_eq!((bridge.scope().project_count(), bridge.transport().origin()), (0, PINNED_ORIGIN));

    let failed = json!({"operation": "failed", "version": "1", "view": view.to_string(), "number": "3"}).to_string();
    assert!(bridge.dispatch_sync(&failed).ok && bridge.is_closed());
}

#[tokio::test]
async fn error_reply_uses_parsed_request_number_after_parse_failure_in_sync_and_async() {
    // Reproduces f-5: valid "1" -> malformed/unknown-op "2" -> valid "3" failing during route_opened -> reply MUST carry number "3" (not stale "2").
    let (view, _, _, mut sync_bridge) = build_bridge(vec!["*"], true);
    let bad_parse = json!({"operation": "unknown_op", "version": "1", "view": view.to_string(), "number": "2"}).to_string();
    let parse_err = sync_bridge.dispatch_sync(&bad_parse);
    assert!(!parse_err.ok);
    assert_eq!(parse_err.number, "2");

    let denied_read = json!({"operation": "read", "version": "1", "view": view.to_string(), "number": "3", "path": "/v1/projects/p1_7a/tickets", "validator": ""}).to_string();
    let sync_err = sync_bridge.dispatch_sync(&denied_read);
    assert!(!sync_err.ok);
    assert_eq!(sync_err.number, "3");
    assert_eq!(sync_err.error_code.as_deref(), Some("SCOPE_DENIED"));

    let (view2, _, _, mut async_bridge) = build_bridge(vec![], true);
    let bad_parse2 = json!({"operation": "unknown_op", "version": "1", "view": view2.to_string(), "number": "2"}).to_string();
    assert_eq!(async_bridge.dispatch_async(&bad_parse2).await.number, "2");

    let decide = json!({
        "operation": "command", "version": "1", "view": view2.to_string(), "number": "3",
        "method": "media_decide", "project_id": "proj-a", "command_id": Uuid::new_v4().to_string(),
        "body": "{}"
    })
    .to_string();
    let async_err = async_bridge.dispatch_async(&decide).await;
    assert!(!async_err.ok);
    assert_eq!(async_err.number, "3");
    assert_eq!(async_err.error_code.as_deref(), Some("SCOPE_DENIED"));
    let _ = Value::Null;
}
