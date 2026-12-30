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

const ORIGIN: &str = "https://example.org";

fn profile() -> Arc<Directory> {
    Arc::new(Directory::open(state::profile(true).unwrap()).unwrap())
}

fn create(dir: Arc<Directory>, origin: &str) -> (Arc<State>, Keys) {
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
    for name in ["owner-v1", "refresh-v1"] {
        let path = dir.path.join("dpapi").join(name);
        let bytes = read_private_file(&path, 16384).unwrap();
        assert!(!String::from_utf8_lossy(&bytes).contains("owner.refresh."));
        assert!(
            checklist_client_session::win32::dpapi::unprotect_bytes(&bytes, Some(b"wrong"))
                .is_err()
        );
    }
    let (next, _) = Keys::open(dir, ORIGIN, true).unwrap();
    assert_eq!(
        keys.public_key_fingerprint().unwrap(),
        next.public_key_fingerprint().unwrap()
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
