use super::{
    Updater, archive,
    feed::Feed,
    manifest::{Artifact, Release},
    restart,
    storage::{Ledger, Store, Transaction},
};
use crate::{
    platform::{key_store::Keys, private::Directory},
    state::{self, State},
};
use checklist_desktop_core::{
    UpdateAction, UpdateState,
    UpdateStream::{Nightly, Testing},
};
use checklist_domain::identity::Digest;
use std::{fs, path::Path, process::Command, sync::Arc, time::Duration};
use uuid::Uuid;

fn release(stream: checklist_desktop_core::UpdateStream, sequence: i64) -> Release {
    Release {
        stream,
        sequence,
        version: format!("0.1.0-{}.20261229.{sequence}", stream.as_str()),
        digest: Digest::hash(sequence.to_string().as_bytes()).to_string(),
    }
}

fn transaction(root: &Path) -> Transaction {
    Transaction {
        id: Uuid::new_v4(),
        installed: root.join("Checklist.app"),
        original: String::new(),
        #[cfg(target_os = "macos")]
        original_inode: 0,
        #[cfg(target_os = "macos")]
        targets: None,
        candidate: String::new(),
        release: release(Testing, 11),
        web: None,
        bundle: root.join("web"),
        pin: String::new(),
        valid_until: i64::MAX,
    }
}

fn fixture() -> Arc<Directory> {
    Arc::new(Directory::open(state::profile(true).unwrap()).unwrap())
}

#[test]
fn channel_switch_round_trip_keeps_both_floors() {
    let dir = fixture();
    let origin = "https://example.org";
    let (_, key) = Keys::open(dir.clone(), origin, true).unwrap();
    let config = state::configure(&dir, Some(origin), Some(Testing)).unwrap();
    let lock = dir.lock().unwrap();
    let state = Arc::new(State::new(dir.clone(), config, key, lock).unwrap());
    let updater = Updater::new(state);
    let store = Store::open(&dir.path).unwrap();
    let mut ledger = Ledger::default();
    for (stream, n) in [(Testing, 12), (Nightly, 8), (Testing, 13)] {
        let status = updater
            .action(UpdateAction::SwitchStream { stream })
            .unwrap();
        assert_eq!(status.stream, stream);
        assert_eq!(
            state::configure(&dir, None, None).unwrap().update_stream(),
            stream
        );
        let next = release(stream, n);
        assert!(ledger.accept(&next).unwrap());
        ledger.install(next.clone());
        store.save(&ledger).unwrap();
        ledger = store.ledger().unwrap();
        assert!(!ledger.accept(&next).unwrap());
    }
    assert!(ledger.accept(&release(Nightly, 8)).is_err());
    assert!(ledger.accept(&release(Testing, 12)).is_err());
}

#[test]
fn interrupted_download_is_retired_without_touching_active_history() {
    let dir = fixture();
    let app = Store::open(&dir.path).unwrap();
    let mut ledger = Ledger::default();
    let old = release(Testing, 1);
    ledger.install(old.clone());
    app.save(&ledger).unwrap();
    let tx = transaction(&dir.path);
    app.track(&tx).unwrap();
    assert!(app.track(&tx).is_err());
    restart::recover_download(&app).unwrap();
    let ledger = app.ledger().unwrap();
    assert!(ledger.pending.is_none() && ledger.unfinished.is_none());
    assert_eq!(ledger.retire[0].work, tx.work());
    assert_eq!(ledger.current(), Some(&old));
}

#[test]
fn failed_trial_never_commits_a_version_or_replays_actions() {
    let dir = fixture();
    let store = Store::open(&dir.path).unwrap();
    let mut ledger = Ledger::default();
    let old = release(Nightly, 10);
    ledger.install(old.clone());
    let tx = transaction(&dir.path);
    ledger.pending = Some(tx.clone());
    store.save(&ledger).unwrap();
    let mut recovered = store.ledger().unwrap();
    recovered.finish(false).unwrap();
    assert_eq!(recovered.current(), Some(&old));
    assert_eq!(recovered.failed, Some(tx.release.digest.clone()));
    assert!(recovered.floor(Testing).is_none());
    ledger.finish(true).unwrap();
    assert_eq!(ledger.current(), Some(&tx.release));
    assert_eq!(ledger.floor(Nightly), Some(&old));
    assert_eq!(ledger.retire[0].work, tx.work());
}

#[test]
fn stale_ack_and_early_exit_do_not_qualify_a_trial() {
    let dir = fixture();
    let store = Store::open(&dir.path).unwrap();
    store.0.write("healthy", Uuid::new_v4().as_bytes()).unwrap();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .arg("--help")
        .stdout(std::process::Stdio::null())
        .spawn()
        .unwrap();
    let result = restart::healthy(&store, &mut child, Uuid::new_v4(), Duration::from_secs(3));
    child.wait().unwrap();
    assert!(!result.unwrap());
}

#[cfg(not(target_os = "macos"))]
#[test]
fn atomic_switch_preserves_profile_and_restores_previous_binary() {
    use super::native;
    let dir = fixture();
    let mut tx = transaction(&dir.path);
    tx.installed = dir
        .path
        .join(format!("checklist-desktop{}", std::env::consts::EXE_SUFFIX));
    fs::create_dir(tx.work()).unwrap();
    for record in ["drafts", "commands", "binding", "owner-v1", "refresh-v1"] {
        dir.write(record, record.as_bytes()).unwrap();
    }
    fs::write(&tx.installed, "previous").unwrap();
    fs::copy(std::env::current_exe().unwrap(), tx.staged()).unwrap();
    tx.original = native::verify(&tx.installed).unwrap();
    tx.candidate = native::verify(&tx.staged()).unwrap();
    native::swap(&tx, true).unwrap();
    let result = Command::new(&tx.installed)
        .arg("--unknown-test-option")
        .output()
        .unwrap();
    assert!(!result.status.success());
    native::swap(&tx, false).unwrap();
    assert_eq!(fs::read(&tx.installed).unwrap(), b"previous");
    native::retire(&tx.work()).unwrap();
    assert!(!tx.work().exists());
    for record in ["drafts", "commands", "binding", "owner-v1", "refresh-v1"] {
        assert_eq!(dir.read(record).unwrap().unwrap(), record.as_bytes());
    }
}

#[test]
fn wrong_archive_type_fails_before_launch() {
    let dir = fixture();
    dir.write("bad", b"not an archive").unwrap();
    assert!(archive::desktop(&dir.path.join("bad"), &dir.path.join("image")).is_err());
    assert!(!dir.path.join("image").exists());
}

#[tokio::test]
async fn reject_wrong_digest_and_length_from_loopback() {
    use std::io::{Read, Write};
    let _ = rustls::crypto::ring::default_provider().install_default();
    let dir = fixture();
    for (n, digest) in [(3, "bad"), (2, "abc"), (4, "abc"), (3, "abc")] {
        let socket = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let base = format!("http://{}", socket.local_addr().unwrap());
        let feed = Feed::new(&base).unwrap();
        let worker = std::thread::spawn(move || {
            let (mut conn, _) = socket.accept().unwrap();
            let mut request = [0; 4096];
            let count = conn.read(&mut request).unwrap();
            assert!(
                !String::from_utf8_lossy(&request[..count])
                    .to_lowercase()
                    .contains("authorization")
            );
            conn.write_all(b"HTTP/1.1 200 OK\r\nConnection: close\r\nContent-Length: 3\r\n\r\nabc")
                .unwrap();
        });
        let item = Artifact {
            filename: "test.zip".into(),
            size_bytes: n,
            sha256: Digest::hash(digest.as_bytes()).to_string(),
        };
        let file = dir.path.join(Uuid::new_v4().to_string());
        let result = feed.download("tag", &item, &file).await;
        worker.join().unwrap();
        assert_eq!(result.is_ok(), n == 3 && digest == "abc");
        if result.is_ok() {
            assert_eq!(fs::read(file).unwrap(), b"abc");
        }
    }
}

#[test]
fn scheduled_refresh_replaces_failed_offer_and_preserves_restart_guards() {
    use super::stage::Outcome;
    let dir = fixture();
    let origin = "https://example.org";
    let (_, key) = Keys::open(dir.clone(), origin, true).unwrap();
    let config = state::configure(&dir, Some(origin), Some(Testing)).unwrap();
    let state = State::new(dir.clone(), config, key, dir.lock().unwrap()).unwrap();
    let updater = Updater::new(Arc::new(state));
    let mut progress = updater.lock().unwrap();
    let failed = release(Testing, 10);
    progress.failed = Some(failed.digest.clone());
    progress.auto = true;
    for offer in [failed.clone(), failed, release(Testing, 11)] {
        assert!(progress.can_refresh());
        progress.complete(Ok(Outcome::Available(offer.clone())));
        assert_eq!(progress.status.message.is_some(), offer.sequence == 10);
    }
    assert!(progress.auto);
    assert_eq!(progress.available, Some(release(Testing, 11)));
    for state in [
        UpdateState::Checking,
        UpdateState::Downloading,
        UpdateState::ReadyToRestart,
    ] {
        progress.status.state = state;
        assert!(!progress.can_refresh());
    }
    progress.status.state = UpdateState::Available;
    progress.staged = Some(transaction(&dir.path));
    assert!(!progress.can_refresh());
}
