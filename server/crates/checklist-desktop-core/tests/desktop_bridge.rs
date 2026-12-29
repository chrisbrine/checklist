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
    let cfg =
        AppConfig::new(PINNED_ORIGIN, UpdateStream::Nightly, WindowGeometry::default()).unwrap();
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
fn desktop_bridge_validates_protocol_v1_handshake_reads_and_commands() {
    let (view, proj_a, _, mut bridge) = build_bridge(vec!["*"], false);
    assert_eq!((bridge.view(), PROTOCOL_VERSION, MAX_REQUEST_NUMBER), (view, "1", 9_007_199_254_740_991));

    let pre_open = json!({"operation": "read", "version": "1", "view": view.to_string(), "number": "1", "path": "/v1/projects", "validator": ""}).to_string();
    assert!(!bridge.dispatch_sync(&pre_open).ok);
    let wrong_ver = json!({"operation": "open", "version": "2", "view": view.to_string(), "number": "2"}).to_string();
    assert!(BridgeRequest::parse(&wrong_ver, view, 1).is_err());
    let wrong_view = json!({"operation": "open", "version": "1", "view": Uuid::new_v4().to_string(), "number": "2"}).to_string();
    assert!(BridgeRequest::parse(&wrong_view, view, 1).is_err());
    assert!(BridgeOperation::parse("arbitrary_eval").is_err());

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

    let bad_read = json!({"operation": "read", "version": "1", "view": view.to_string(), "number": "4", "path": "/v1/projects/p1_7a/tickets", "validator": ""}).to_string();
    assert!(matches!(bridge.prepare_request(&bad_read), Err(DesktopError::ScopeDenied(_))));

    let cmd_msg = json!({
        "operation": "command", "version": "1", "view": view.to_string(), "number": "5",
        "method": "task_create", "project_id": "proj-a", "command_id": Uuid::new_v4().to_string(),
        "body": "{\"title\":\"Ship desktop\"}"
    })
    .to_string();
    assert!(matches!(bridge.prepare_request(&cmd_msg).unwrap(), BridgeDispatch::HttpCommand { .. }));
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
    assert_eq!(hooks.clipboard.lock().unwrap().as_slice(), ["CL-1021"]);

    let notify = json!({"operation": "host_notify", "version": "1", "view": view.to_string(), "number": "5", "notice": json!({"title": "Needs You", "body": "Ready", "project_id": "proj-a"}).to_string()}).to_string();
    assert!(bridge.dispatch_sync(&notify).ok);
    assert_eq!(hooks.notices.lock().unwrap().len(), 1);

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
fn desktop_bridge_prepares_transfers_and_checks_headless_hooks() {
    let (view, _, _, mut bridge) = build_bridge(vec!["*"], true);
    let upload = json!({"operation": "upload_transfer", "version": "1", "view": view.to_string(), "number": "2", "url": "https://objects.nalgrove.home.arpa:9443/o?sig=1", "content_type": "text/plain", "body": "ok"}).to_string();
    assert!(matches!(bridge.prepare_request(&upload).unwrap(), BridgeDispatch::HttpTransfer { .. }));
    let download = json!({"operation": "download_transfer", "version": "1", "view": view.to_string(), "number": "3", "url": "https://objects.nalgrove.home.arpa:9443/o?sig=1", "range": "bytes=0-1"}).to_string();
    assert!(matches!(bridge.prepare_request(&download).unwrap(), BridgeDispatch::HttpTransfer { .. }));

    let headless = HeadlessHostHooks::new(UpdateStream::Nightly, "0.9.0");
    assert_eq!(headless.handle_update(UpdateAction::Check).unwrap().state, UpdateState::UpToDate);
    assert!(headless.handle_update(UpdateAction::Apply).is_err());
}

#[test]
fn desktop_bridge_streams_events_revokes_and_closes() {
    let (view, _, _, mut bridge) = build_bridge(vec!["*"], true);
    let sub = json!({"operation": "subscribe", "version": "1", "view": view.to_string(), "number": "2", "after": "view_0"}).to_string();
    assert!(bridge.dispatch_sync(&sub).ok);
    assert_eq!(bridge.emit_change("proj-a", "task", "t-1", vec!["tickets".to_owned()]).unwrap().sequence, 1);
    assert_eq!(parse_view_cursor("view_1", 1).unwrap(), 1);
    assert!(parse_view_cursor("view_2", 1).is_err());
    assert_eq!(bridge.emit_heartbeat().unwrap().event_type, "heartbeat");
    assert_eq!(bridge.revoke_project("proj-a").unwrap().event_type, "reset");
    assert!(bridge.replace_projects(vec![]).unwrap().is_none());
    assert_eq!((bridge.scope().project_count(), bridge.transport().origin()), (0, PINNED_ORIGIN));

    let failed = json!({"operation": "failed", "version": "1", "view": view.to_string(), "number": "3"}).to_string();
    assert!(bridge.dispatch_sync(&failed).ok && bridge.is_closed());
}

#[tokio::test]
async fn dispatch_async_refuses_readonly_bridge_commands() {
    let (view, _, _, mut bridge) = build_bridge(vec![], true);
    let decide = json!({
        "operation": "command", "version": "1", "view": view.to_string(), "number": "2",
        "method": "media_decide", "project_id": "proj-a", "command_id": Uuid::new_v4().to_string(),
        "body": "{}"
    })
    .to_string();
    let reply = bridge.dispatch_async(&decide).await;
    assert!(!reply.ok);
    assert_eq!(reply.error_code.as_deref(), Some("SCOPE_DENIED"));
    let _ = Value::Null;
}
