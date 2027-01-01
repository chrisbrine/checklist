use crate::{
    auth::Session,
    journal::Intent,
    platform::{hooks::Hooks, key_store::Keys, private::Directory},
    smoke,
    state::{self, State},
};
use checklist_desktop_core::{
    DesktopHostHooks, OwnerKeyStore, RefreshCredentials, UpdateAction, UpdateStream,
};
use checklist_domain::identity::encode_secret;
use serde_json::{Value, json};
#[cfg(unix)]
use std::fs;
use std::sync::{Arc, atomic::Ordering};
use uuid::Uuid;

pub(crate) const ORIGIN: &str = "https://example.org";

pub(crate) fn profile() -> Arc<Directory> {
    Arc::new(Directory::open(state::profile(true).unwrap()).unwrap())
}

pub(crate) fn create(dir: Arc<Directory>, origin: &str) -> (Arc<State>, Keys) {
    let (keys, key) = Keys::open(dir.clone(), origin, true).unwrap();
    let config = state::configure(&dir, Some(origin), None).unwrap();
    let lock = dir.lock().unwrap();
    (Arc::new(State::new(dir, config, key, lock).unwrap()), keys)
}

#[test]
fn pinned_origin_geometry_stream_and_lock() {
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    assert!(dir.lock().is_err());
    assert!(state::configure(&dir, Some("https://other.org"), None).is_err());
    assert!(UpdateStream::parse("stable").is_err());
    let hooks = Hooks::new(state.clone());
    let stream = UpdateStream::Testing;
    hooks
        .handle_update(UpdateAction::SwitchStream { stream })
        .unwrap();
    let mut geometry = state.config().window();
    geometry.x = Some(135);
    state.update(|c| Ok(c.with_window(geometry)?)).unwrap();
    let restored = state::configure(&dir, None, None).unwrap();
    assert_eq!(restored.window(), geometry);
    assert_eq!(restored.update_stream(), stream);
    assert!(hooks.reveal_path("/tmp/anything").is_err());
}

#[test]
fn sealed_records_reject_corruption_and_swapping() {
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    let draft = json!({"draft":"example private text"});
    state.store("drafts", &draft).unwrap();
    assert_eq!(state.load::<Value>("drafts").unwrap(), Some(draft));
    let mut bytes = dir.read("drafts").unwrap().unwrap();
    assert!(!String::from_utf8_lossy(&bytes).contains("example private text"));
    dir.write("commands", &bytes).unwrap();
    assert!(state.load::<Value>("commands").is_err());
    bytes[15] ^= 1;
    dir.write("drafts", &bytes).unwrap();
    assert!(state.load::<Value>("drafts").is_err());
}

#[test]
fn origin_bound_refresh_and_clear() {
    let dir = profile();
    let (_, keys) = create(dir.clone(), ORIGIN);
    let token = format!(
        "owner.refresh.{}.{}",
        Uuid::new_v4(),
        encode_secret(&[11; 32])
    );
    let credentials = RefreshCredentials::new(ORIGIN, "device", &token).unwrap();
    keys.store_refresh_credentials(credentials.clone()).unwrap();
    assert!(
        keys.load_refresh_credentials("https://other.org")
            .unwrap()
            .is_none()
    );
    #[cfg(not(target_os = "macos"))]
    let keys = Keys::open(dir, ORIGIN, true).unwrap().0;
    assert_eq!(
        keys.load_refresh_credentials(ORIGIN).unwrap(),
        Some(credentials)
    );
    keys.clear_refresh_credentials(ORIGIN).unwrap();
    assert!(keys.load_refresh_credentials(ORIGIN).unwrap().is_none());
}

#[cfg(windows)]
#[test]
fn dpapi_protects_both_records_with_owner_only_dacl() {
    use checklist_client_session::win32::dacl::read_private_file;
    let dir = profile();
    let (_, keys) = create(dir.clone(), ORIGIN);
    let token = format!(
        "owner.refresh.{}.{}",
        Uuid::new_v4(),
        encode_secret(&[4; 32])
    );
    keys.store_refresh_credentials(RefreshCredentials::new(ORIGIN, "device", &token).unwrap())
        .unwrap();
    for name in ["local-v2", "refresh-v1"] {
        let path = dir.path.join("dpapi").join(name);
        let bytes = read_private_file(&path, 16384).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("owner.refresh."));
        assert!(
            checklist_client_session::win32::dpapi::unprotect_bytes(&bytes, Some(b"wrong"))
                .is_err()
        );
    }
    let bytes = read_private_file(&dir.path.join("dpapi").join("local-v2"), 16384).unwrap();
    let local =
        checklist_client_session::win32::dpapi::unprotect_bytes(&bytes, Some(b"local-v2")).unwrap();
    assert_eq!(local.len(), 64);
    assert_eq!(
        &local[32..],
        keys.public_key_fingerprint().unwrap().as_bytes()
    );
}

#[cfg(unix)]
#[test]
fn unix_permissions_and_link_refusal() {
    use std::os::unix::fs::{MetadataExt, PermissionsExt, symlink};
    let dir = profile();
    dir.write("record", b"bytes").unwrap();
    let path = dir.path.join("record");
    assert_eq!(fs::metadata(&dir.path).unwrap().mode() & 0o777, 0o700);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    symlink(&path, dir.path.join("link")).unwrap();
    assert!(dir.read("link").is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert!(dir.read("record").is_err());
}

#[cfg(target_os = "linux")]
#[test]
fn private_file_fallback_keeps_device_identity() {
    use std::os::unix::fs::MetadataExt;
    let dir = profile();
    let (_, keys) = create(dir.clone(), ORIGIN);
    let other = Keys::open(dir.clone(), ORIGIN, true).unwrap().0;
    assert_eq!(
        keys.public_key_fingerprint().unwrap(),
        other.public_key_fingerprint().unwrap()
    );
    assert_eq!(
        fs::metadata(dir.path.join("owner-v1")).unwrap().mode() & 0o777,
        0o600
    );
}

#[tokio::test]
async fn admission_and_receipt_survive_retry_without_second_write() {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mock = smoke::launch(None).await.unwrap();
    let (state, keys) = create(profile(), &mock.origin);
    let mut session = Session::new(state, Arc::new(keys), Some(mock.roots)).unwrap();
    session.connect(Some(mock.pair)).await.unwrap();
    let id = Uuid::new_v4();
    let intent = |title: &str| Intent {
        route: "task_create".into(),
        project: Some(smoke::PROJECT.into()),
        args: json!({"title":title}),
    };
    let receipt = intent("First").submit(&session, id).await.unwrap();
    assert!(mock.verified.swap(false, Ordering::AcqRel));
    let replay = intent("First").submit(&session, id).await.unwrap();
    assert_eq!(receipt, replay);
    assert!(!mock.verified.load(Ordering::Acquire));
    assert!(intent("Changed").submit(&session, id).await.is_err());
}

pub(crate) async fn connected(dir: Arc<Directory>) -> Session {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mock = smoke::launch(None).await.unwrap();
    let (state, keys) = create(dir, &mock.origin);
    let mut session = Session::new(state, Arc::new(keys), Some(mock.roots)).unwrap();
    session.connect(Some(mock.pair)).await.unwrap();
    session
}

#[tokio::test]
async fn transient_staging_never_creates_a_pending_or_completed_record() {
    let dir = profile();
    let session = connected(dir.clone()).await;
    let origin = session.transport.origin().to_owned();
    for provider in ["github", "invalid"] {
        let intent = Intent {
            route: "/v1/integrations/credentials/stage".into(),
            project: None,
            args: json!({"provider_id":provider,"secret_payload":"test-only-private","method_kind":"token"}),
        };
        let result = crate::runtime::write(&session, intent, Uuid::new_v4()).await;
        assert_eq!(result.is_ok(), provider == "github");
        if let Ok(reply) = result {
            let body: Value = serde_json::from_str(&reply.body.unwrap()).unwrap();
            assert_eq!(body["result"]["credential_handle"], "one-use");
            assert!(!body.to_string().contains("test-only-private"));
        }
        assert!(dir.read("commands").unwrap().is_none());
    }
    drop(session);
    let (state, _) = create(dir, &origin);
    assert!(state.load::<Value>("commands").unwrap().is_none());
}

#[tokio::test]
async fn quiet_stream_reports_liveness_and_resumes_after_eof_without_a_change() {
    use crate::events::{Outcome, follow};
    let session = connected(profile()).await;
    let (_, mut cursor) = crate::runtime::snapshot(&session).await.unwrap();
    let mut frames = Vec::new();
    let outcome = follow(session.transport.clone(), &mut cursor, |frame| {
        frames.push((frame.event, frame.id));
        true
    })
    .await;
    assert_eq!(outcome, Outcome::Retry);
    assert_eq!(cursor.as_deref(), Some("quiet"));
    assert_eq!(
        frames,
        [
            ("ready".into(), Some("quiet".into())),
            ("heartbeat".into(), None),
            ("heartbeat".into(), None),
        ]
    );
    let mut seen = Vec::new();
    follow(session.transport, &mut cursor, |frame| {
        seen.push(frame.event);
        true
    })
    .await;
    assert_eq!(seen, ["change", "ready"]);
    assert_eq!(cursor.as_deref(), Some("next"));
}

#[tokio::test]
async fn expired_cursor_resets_then_receives_changes_and_revocation_stops() {
    use crate::events::{Outcome, follow};
    let session = connected(profile()).await;
    let mut cursor = Some("expired".to_owned());
    let mut seen = vec![];
    let mut send = |f: checklist_client_transport::sse::Frame| {
        seen.push(f.event);
        true
    };
    let t = &session.transport;
    assert_eq!(
        follow(t.clone(), &mut cursor, &mut send).await,
        Outcome::Reset
    );
    assert!(cursor.is_none());
    assert_eq!(
        follow(t.clone(), &mut cursor, &mut send).await,
        Outcome::Retry
    );
    assert_eq!(seen, ["reset", "change", "ready"]);
    assert_eq!(cursor.as_deref(), Some("next"));
    assert_eq!(
        follow(t.clone(), &mut cursor, |_| false).await,
        Outcome::Retry
    );
    assert_eq!(cursor.as_deref(), Some("next"));
    cursor = Some("revoked".into());
    assert_eq!(
        follow(t.clone(), &mut cursor, |_| panic!()).await,
        Outcome::Revoked
    );
    assert!(cursor.is_none());
}

#[test]
fn drafts_use_independent_fields_and_compare_before_clearing() {
    use checklist_desktop_core::BridgeReply;
    let dir = profile();
    let (state, _) = create(dir.clone(), ORIGIN);
    let change = |state: &State, field: &str, text: Value, clear: bool| {
        let key = json!(["p", "request-1", "2", field]).to_string();
        let mut current = BridgeReply::success(Uuid::new_v4(), 1, Default::default());
        crate::ipc::draft(
            state,
            &json!({"key":key,"text":null}).to_string(),
            &mut current,
        )
        .unwrap();
        let data = json!({"key":key,"text":text,"clear":clear,"draftVersion":current.data["draftVersion"]});
        let mut reply = BridgeReply::success(Uuid::new_v4(), 1, Default::default());
        crate::ipc::draft(state, &data.to_string(), &mut reply).unwrap();
        reply.data.get("text").cloned().unwrap_or(Value::Null)
    };
    change(&state, "a", json!("first"), false);
    change(&state, "b", json!("second"), false);
    #[cfg(not(target_os = "macos"))]
    let state = {
        drop(state);
        create(dir, ORIGIN).0
    };
    assert_eq!(change(&state, "a", Value::Null, false), "first");
    assert_eq!(change(&state, "b", Value::Null, false), "second");
    change(&state, "a", json!("edited"), false);
    change(&state, "a", json!("first"), true);
    change(&state, "b", json!("second"), true);
    assert_eq!(change(&state, "a", Value::Null, false), "edited");
    assert_eq!(change(&state, "b", Value::Null, false), Value::Null);
}

#[tokio::test]
async fn compact_at_capacity_without_losing_pending_intents_or_readmitting_ids() {
    use std::collections::BTreeMap;
    let session = connected(profile()).await;
    let mut rows = BTreeMap::new();
    for number in 1..=8192 {
        let mut row = json!({"intent":{"route":"task_create","project":smoke::PROJECT,"args":{"title":"old"}},
            "command":Uuid::new_v4(),"admission":"","receipt":null});
        if number > 1 {
            row["receipt"] =
                json!({"status":200,"content_type":"application/json","body":"{}","etag":null});
        }
        rows.insert(Uuid::from_u128(number), row);
    }
    session.state.store("commands", &rows).unwrap();
    let intent = || Intent {
        route: "task_create".into(),
        project: Some(smoke::PROJECT.into()),
        args: json!({"title":"new"}),
    };
    let fresh = Uuid::new_v4();
    intent().submit(&session, fresh).await.unwrap();
    let after: BTreeMap<Uuid, Value> = session.state.load("commands").unwrap().unwrap();
    assert_eq!(after.len(), 8192);
    assert_eq!(after[&Uuid::from_u128(1)], rows[&Uuid::from_u128(1)]);
    assert!(after.contains_key(&fresh));
    assert!(!after.contains_key(&Uuid::from_u128(2)));
    assert!(intent().submit(&session, Uuid::from_u128(2)).await.is_err());
}
