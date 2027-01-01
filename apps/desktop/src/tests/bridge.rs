use crate::{assets::DOCUMENT, events, ipc, runtime};
use checklist_client_transport::{health::Trust, sse::Frame};
use checklist_desktop_core::{
    AppConfig, BridgeDispatch, DesktopBridge, DesktopRuntime, DesktopScope, DesktopTransport,
    HeadlessHostHooks, MemoryOwnerKeyStore, PageProject, SurfaceKind,
};
use serde_json::json;
use std::sync::Arc;
use uuid::Uuid;

fn bridge() -> DesktopBridge {
    let config = AppConfig::new(
        "https://example.org",
        Default::default(),
        Default::default(),
    )
    .unwrap();
    let transport = DesktopTransport::new(
        config,
        &Trust::Platform,
        Arc::new(MemoryOwnerKeyStore::generate().unwrap()),
        None,
    )
    .unwrap();
    let surface = SurfaceKind::Workspace {
        surface: "workspace".into(),
    };
    let scope = DesktopScope::new(
        surface,
        vec![PageProject::new("p", "Project", false).unwrap()],
    )
    .unwrap();
    DesktopBridge::new(
        Uuid::new_v4(),
        ipc::capabilities(),
        scope,
        transport,
        Arc::new(HeadlessHostHooks::new(Default::default(), "1")),
    )
    .unwrap()
}

fn open(b: &mut DesktopBridge) {
    let raw = json!({"operation":"open","version":"1","view":b.view(),"number":"1"});
    let reply = b.dispatch_sync(&raw.to_string());
    assert!(reply.ok);
    assert_eq!(reply.data["actions"], json!(["*"]));
    assert_eq!(reply.data["chrome"], "app");
}

#[test]
fn exact_document_allows_only_fragment_navigation() {
    assert!(ipc::document(DOCUMENT));
    assert!(ipc::document(&format!("{DOCUMENT}#id=project")));
    for other in [
        "about:blank",
        "file:///index.html",
        "https://example.org/index.html",
        "checklist-app://localhost.evil/index.html",
        "checklist-app://localhost/other",
    ] {
        assert!(!ipc::document(other));
    }
    assert!(!ipc::document(&format!("{DOCUMENT}?query")));
}

#[test]
fn monotonic_view_and_closed_envelope() {
    let mut b = bridge();
    open(&mut b);
    let mut raw =
        json!({"operation":"host_update_status","version":"1","number":"2","view":Uuid::new_v4()});
    assert!(!b.dispatch_sync(&raw.to_string()).ok);
    raw["view"] = json!(b.view());
    assert!(b.dispatch_sync(&raw.to_string()).ok);
    assert!(!b.dispatch_sync(&raw.to_string()).ok);
    raw["number"] = json!("3");
    raw["extra"] = json!("no");
    assert!(!b.dispatch_sync(&raw.to_string()).ok);
    b.close();
    assert!(!b.dispatch_sync(&raw.to_string()).ok);
}

#[test]
fn validator_is_forwarded_and_auth_paths_are_denied() {
    let mut b = bridge();
    open(&mut b);
    let mut raw = json!({"operation":"read","version":"1","number":"2","view":b.view(),
        "path":"/v1/projects/p1_70/tasks","validator":"tag"});
    let BridgeDispatch::HttpRead { request, .. } = b.prepare_request(&raw.to_string()).unwrap()
    else {
        panic!()
    };
    assert_eq!(request.headers()["if-none-match"], "tag");
    raw["number"] = json!("3");
    raw["path"] = json!("/v1/%61uth/token");
    assert!(b.prepare_request(&raw.to_string()).is_err());
    assert_eq!(
        runtime::native_path("/v1/projects/p1_70/tasks").unwrap(),
        "/v1/projects/p/tasks"
    );
}

#[test]
fn stream_excludes_unsubscribed_and_revoked_projects() {
    let mut b = bridge();
    open(&mut b);
    let frame = || {
        let mut f = Frame::default();
        f.event = "change".into();
        f.data =
            json!({"project_id":"p","kind":"ticket","id":"t","projection":"tickets"}).to_string();
        f
    };
    assert!(events::project(&mut b, frame()).is_none());
    let raw = json!({"operation":"subscribe","version":"1","view":b.view(),"number":"2","after":"view_0"});
    assert!(b.dispatch_sync(&raw.to_string()).ok);
    let mut ready = Frame::default();
    ready.event = "ready".into();
    ready.id = Some("private-server-cursor".into());
    let ready = events::project(&mut b, ready).unwrap();
    assert_eq!(ready.event_type, "ready");
    assert_eq!(ready.sequence, 0);
    assert!(ready.id.is_none());
    let event = events::project(&mut b, frame()).unwrap();
    assert_eq!(event.sequence, 1);
    assert_eq!(event.view, b.view().to_string());
    b.revoke_project("p");
    assert!(events::project(&mut b, frame()).is_none());
}

#[test]
fn blocks_nested_credential_material() {
    for name in [
        "refresh_token",
        "access_token",
        "owner_proof",
        "claim_token",
        "signature",
        "command_admission",
    ] {
        assert!(runtime::check_public(&json!({"data":[{(name):"private"}]})).is_err());
    }
    assert!(
        runtime::check_public(&json!({"data":{"url":"https://x/?X-Amz-Signature=abc"}})).is_err()
    );
    assert!(runtime::check_public(&json!({"data":{"name":"clean"}})).is_ok());
}

#[test]
fn transfer_grant_stays_native() {
    let id = Uuid::new_v4();
    let grant = json!({"url":"https://object.example.org/test?X-Amz-Signature=private",
        "headers":{"x-checklist-grant":"secret","content-length":"123"}});
    let body = json!({"result":{"upload_id":id,"transfer":grant}});
    let reply = checklist_desktop_core::TransportReply {
        status: 200,
        content_type: "application/json".into(),
        body: Some(body.to_string()),
        etag: None,
    };
    let mut objects = crate::objects::Objects::default();
    let projected = objects.project(reply, Some("p")).unwrap();
    let page: serde_json::Value = serde_json::from_str(&projected.body.unwrap()).unwrap();
    assert!(runtime::check_public(&page).is_ok());
    let data = &page["result"]["transfer"];
    assert_eq!(data["path"], format!("/v1/web/projects/p1_70/uploads/{id}"));
    assert!(data["url"].is_null());
    assert!(data["headers"].is_null());
    assert!(data["upload_token"].is_string());
}

#[test]
fn signed_download_requires_exact_digest_length_and_range() {
    use crate::objects::verify_bytes;
    let digest = checklist_domain::identity::Digest::hash(b"abc");
    let mut lease = json!({"length":3,"size":3,"offset":0,"sha256":digest,"chunk_sha256":digest});
    verify_bytes(&lease, None, b"abc").unwrap();
    assert!(verify_bytes(&lease, None, b"abcd").is_err());
    assert!(verify_bytes(&lease, None, b"abd").is_err());
    lease["size"] = json!(64);
    lease["offset"] = json!(2);
    assert!(verify_bytes(&lease, None, b"abc").is_err());
    assert!(verify_bytes(&lease, Some("bytes=1-3"), b"abc").is_err());
    verify_bytes(&lease, Some("bytes=2-4"), b"abc").unwrap();
}

#[test]
fn reload_is_denied_with_a_read_outstanding_but_hash_changes_survive() {
    let nav = ipc::Navigation::default();
    assert!(nav.allow(DOCUMENT));
    let mut b = bridge();
    open(&mut b);
    let raw = json!({"operation":"read","view":b.view(),"version":"1","number":"2",
        "path":"/v1/projects/p1_70/tickets","validator":""});
    let outstanding = b.prepare_request(&raw.to_string()).unwrap();
    assert!(!nav.allow(DOCUMENT));
    let fragment = format!("{DOCUMENT}#tickets");
    assert!(nav.allow(&fragment));
    assert!(!nav.allow(&fragment));
    assert!(nav.allow(&format!("{DOCUMENT}#epics")));
    assert!(matches!(
        outstanding,
        BridgeDispatch::HttpRead { number: 2, .. }
    ));
    assert!(b.is_opened());
}

#[test]
fn oversized_fields_fail_once_and_never_echo_payloads() {
    let mut b = bridge();
    open(&mut b);
    let mut raw = json!({"operation":"place","version":"1","view":b.view(),"number":"2",
        "place":"x".repeat(16385)});
    let message = raw.to_string();
    assert!(checklist_desktop_core::BridgeRequest::parse(&message, b.view(), 1).is_err());
    let reply = b.reject_invalid(&message).unwrap();
    assert_eq!(reply.number, "2");
    assert!(!reply.ok);
    assert!(serde_json::to_string(&reply).unwrap().len() < 256);
    assert!(b.reject_invalid(&message).is_none());
    raw["number"] = json!("3");
    raw["place"] = json!("small");
    assert!(b.dispatch_sync(&raw.to_string()).ok);
    raw["number"] = json!("4");
    raw["view"] = json!(Uuid::new_v4());
    assert!(b.reject_invalid(&raw.to_string()).is_none());
}

#[test]
fn reissue_requires_the_right_project_and_real_reservation() {
    let mut b = bridge();
    open(&mut b);
    let upload = Uuid::new_v4();
    let selector =
        json!({"reservation_command_id":Uuid::new_v4(),"object_version":1,"sha256":"a".repeat(64)});
    let mut request = json!({"operation":"httpWrite","version":"1","view":b.view(),"number":"2",
        "project_id":"p","path":format!("/v1/projects/p1_70/uploads/{upload}/reissue"),
        "command_id":Uuid::new_v4(),"body":selector.to_string()});
    assert!(matches!(
        b.prepare_request(&request.to_string()),
        Ok(BridgeDispatch::HttpWrite { .. })
    ));
    request["number"] = json!("3");
    request["project_id"] = json!("q");
    assert!(b.prepare_request(&request.to_string()).is_err());
    request["number"] = json!("4");
    request["project_id"] = json!("p");
    request["body"] = json!("{}");
    assert!(b.prepare_request(&request.to_string()).is_err());
}

#[test]
fn native_stream_refreshes_dependent_surfaces_and_unknown_events() {
    let mut bridge = bridge();
    open(&mut bridge);
    let raw = json!({"operation":"subscribe","version":"1","view":bridge.view(),"number":"2","after":"view_0"});
    assert!(bridge.dispatch_sync(&raw.to_string()).ok);
    for (entity, kind, expected) in [
        ("request", "human_request_created", "needs_you"),
        ("request", "human_request_answered", "tickets"),
        ("message", "message_sent", "received"),
        ("media_round", "opened", "media"),
        ("project", "edited", "projects"),
        ("new_kind", "new_action", "needs_you"),
        ("new_kind", "new_action", "integration"),
    ] {
        let mut f = Frame::default();
        f.event = "change".into();
        f.data =
            json!({"project_id":"p","entity_kind":entity,"entity_id":"x","kind":kind}).to_string();
        let classes = events::project(&mut bridge, f).unwrap().classes.unwrap();
        assert!(classes.iter().any(|class| class == expected));
    }
}
