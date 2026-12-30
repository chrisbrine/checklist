use super::*;
use crate::updater::{native, restart};
use flate2::{Compression, write::GzEncoder};
use std::{fs, process::Command, time::Duration as Wait};

fn tar(files: Vec<(&str, Vec<u8>)>) -> Vec<u8> {
    let mut builder = tar::Builder::new(GzEncoder::new(Vec::new(), Compression::fast()));
    for (name, data) in files {
        let mut header = tar::Header::new_ustar();
        header.set_mode(0o755);
        header.set_size(data.len() as u64);
        header.set_cksum();
        builder
            .append_data(&mut header, name, data.as_slice())
            .unwrap();
    }
    builder.into_inner().unwrap().finish().unwrap()
}

fn web(index: &str) -> Vec<u8> {
    let mut files = Vec::new();
    let mut manifest = Vec::new();
    for (name, media) in [
        ("index.html", "text/html; charset=utf-8"),
        (
            "manifest.webmanifest",
            "application/manifest+json; charset=utf-8",
        ),
        ("main.js", "text/javascript; charset=utf-8"),
        ("host.js", "text/javascript; charset=utf-8"),
        ("desktop-adapter.js", "text/javascript; charset=utf-8"),
        ("checklist_web_core.js", "text/javascript; charset=utf-8"),
        ("checklist_web_core_bg.wasm", "application/wasm"),
        ("style.css", "text/css; charset=utf-8"),
    ] {
        let body = if name == "index.html" { index } else { name };
        manifest.push(json!({"path":name, "media_type":media, "bytes":body.len(), "sha256":Digest::hash(body.as_bytes())}));
        files.push((name, body.as_bytes().to_vec()));
    }
    files.push((
        "manifest.json",
        canonical(json!({"schema_version":1, "files":manifest})),
    ));
    tar(files)
}

#[cfg(windows)]
fn pack(bytes: Vec<u8>) -> Vec<u8> {
    use std::io::{Cursor, Write};
    let mut out = zip::ZipWriter::new(Cursor::new(Vec::new()));
    let options = zip::write::SimpleFileOptions::default().unix_permissions(0o755);
    out.start_file("checklist-desktop.exe", options).unwrap();
    out.write_all(&bytes).unwrap();
    out.finish().unwrap().into_inner()
}

#[cfg(target_os = "linux")]
fn pack(bytes: Vec<u8>) -> Vec<u8> {
    tar(vec![("checklist-desktop", bytes)])
}

#[test]
fn trial_child() {
    let Some(path) = std::env::var_os("CHECKLIST_TEST_UPDATER_PROFILE") else {
        return;
    };
    let store = Store::open(std::path::Path::new(&path)).unwrap();
    restart::rendered(&store).unwrap();
    std::thread::sleep(Wait::from_millis(1500));
}

#[tokio::test]
async fn signed_release_stages_paired_web_and_executable_and_launches() {
    let binary = fs::read(std::env::current_exe().unwrap()).unwrap();
    let (pins, routes) = fixture(pack(binary), web("candidate"));
    let app = install(&pins);
    let root = app.store.0.path.parent().unwrap();
    let installed = root.join(format!("checklist-desktop{}", std::env::consts::EXE_SUFFIX));
    let verify_owner = owner_records(root);
    fs::write(&installed, b"old build").unwrap();
    let (url, task) = server(routes).await;
    let feed = Feed::new(&url).unwrap();
    let (doc, release) = feed.check(UpdateStream::Nightly, &pins).await.unwrap();
    let staged = app
        .stage(&feed, doc, release.clone(), installed.clone())
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    let Outcome::Staged(tx) = staged else {
        panic!("missing staged update")
    };
    let mut ledger = restart::persist(&app.store, &tx).unwrap();
    let launch = |tx: &crate::updater::storage::Transaction, trial: bool| {
        assert!(trial);
        let mut command = test_process(&tx.installed, "trial_child");
        command.env(FIXTURE, tx.installed.parent().unwrap());
        command
    };
    let dir = Directory::open(root.to_owned()).unwrap();
    let mut child =
        restart::activate(&app.store, &mut ledger, &tx, dir.lock().unwrap(), launch).unwrap();
    assert!(child.wait().unwrap().success());
    verify_owner();
    let active = app.store.ledger().unwrap();
    assert_eq!(active.current(), Some(&release));
    assert_eq!(active.web.unwrap().id, tx.id);
    assert_eq!(fs::read(tx.work().join("previous")).unwrap(), b"old build");
    native::retire(&tx.work()).unwrap();
}

const FIXTURE: &str = "CHECKLIST_TEST_UPDATER_PROFILE";

fn test_process(path: &std::path::Path, name: &str) -> Command {
    let mut command = Command::new(path);
    command
        .arg("--exact")
        .arg(format!("updater::rehearsal::native_test::{name}"));
    command
}

#[test]
fn running_app() {
    let Some(profile) = std::env::var_os(FIXTURE) else {
        return;
    };
    let dir = Directory::open(profile.into()).unwrap();
    let _lock = dir.lock().unwrap();
    dir.write("running", b"").unwrap();
    std::thread::sleep(Wait::from_millis(1800));
}

#[test]
fn restored_app() {
    let Some(profile) = std::env::var_os(FIXTURE) else {
        return;
    };
    assert!(std::env::var_os("CHECKLIST_DESKTOP_TRIAL").is_none());
    let store = Store::open(std::path::Path::new(&profile)).unwrap();
    let web = store.ledger().unwrap().web.unwrap();
    crate::assets::Assets::load(&store.web(web.id), Some(&web.pin)).unwrap();
    assert_eq!(
        fs::read(store.web(web.id).join("index.html")).unwrap(),
        b"previous"
    );
    Directory::open(profile.into())
        .unwrap()
        .write("restored", b"")
        .unwrap();
}

#[test]
fn restart_helper() {
    let Some(profile) = std::env::var_os(FIXTURE) else {
        return;
    };
    let launch = |tx: &crate::updater::storage::Transaction, trial| {
        if trial {
            test_process(&tx.installed, "failed_first_render")
        } else {
            test_process(&tx.installed, "restored_app")
        }
    };
    let mut restored = restart::run_helper(std::path::Path::new(&profile), false, launch).unwrap();
    assert!(restored.wait().unwrap().success());
}

#[tokio::test]
async fn staged_helper_waits_for_running_executable_and_relaunches_after_failure() {
    use std::io::Write;
    let binary = std::env::current_exe().unwrap();
    let (pins, routes) = fixture(pack(fs::read(&binary).unwrap()), web("candidate"));
    let app = install(&pins);
    let root = app.store.0.path.parent().unwrap();
    let verify_owner = owner_records(root);
    let installed = root.join(format!("checklist-desktop{}", std::env::consts::EXE_SUFFIX));
    fs::copy(binary, &installed).unwrap();
    fs::OpenOptions::new()
        .append(true)
        .open(&installed)
        .unwrap()
        .write_all(b"previous")
        .unwrap();
    let (url, task) = server(routes).await;
    let feed = Feed::new(&url).unwrap();
    let (doc, release) = feed.check(UpdateStream::Nightly, &pins).await.unwrap();
    let result = app
        .stage(&feed, doc, release, installed.clone())
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    let Outcome::Staged(tx) = result else {
        panic!("missing stage")
    };
    let prior = previous_web(&app.store);
    restart::persist(&app.store, &tx).unwrap();
    exercise_helper(root, &tx);
    assert!(root.join("bootstrapped").exists());
    assert_eq!(native::verify(&installed).unwrap(), tx.original);
    assert_eq!(
        native::verify(&tx.work().join("rejected")).unwrap(),
        tx.candidate
    );
    let ledger = app.store.ledger().unwrap();
    assert!(ledger.pending.is_none());
    let active = ledger.web.unwrap();
    assert_eq!((active.id, active.pin), (prior.id, prior.pin));
    assert_eq!(ledger.failed.as_ref(), Some(&tx.release.digest));
    verify_owner();
    native::retire(&tx.work()).unwrap();
}

fn exercise_helper(root: &std::path::Path, tx: &crate::updater::storage::Transaction) {
    let mut old = test_process(&tx.installed, "running_app")
        .env(FIXTURE, root)
        .spawn()
        .unwrap();
    for _ in 0..100 {
        if root.join("running").exists() {
            break;
        }
        std::thread::sleep(Wait::from_millis(30));
    }
    assert!(root.join("running").exists());
    let mut helper = test_process(&tx.helper(), "restart_helper")
        .env(FIXTURE, root)
        .spawn()
        .unwrap();
    std::thread::sleep(Wait::from_millis(200));
    assert!(helper.try_wait().unwrap().is_none());
    assert!(tx.staged().exists());
    assert!(old.wait().unwrap().success());
    assert!(helper.wait().unwrap().success());
    assert!(root.join("restored").exists());
}

fn previous_web(store: &Store) -> crate::updater::storage::Web {
    let mut ledger = store.ledger().unwrap();
    let file = store.0.path.join("old.tar.gz");
    fs::write(&file, web("previous")).unwrap();
    let id = uuid::Uuid::new_v4();
    let dest = Directory::open(store.web(id)).unwrap();
    let pin = archive::web(&file, &dest.path).unwrap();
    let prior = crate::updater::storage::Web { id, pin };
    ledger.web = Some(prior.clone());
    store.save(&ledger).unwrap();
    prior
}

#[test]
fn failed_first_render() {
    let Some(profile) = std::env::var_os(FIXTURE) else {
        return;
    };
    let root = std::path::Path::new(&profile);
    let store = Store::open(root).unwrap();
    let tx = store.ledger().unwrap().pending.unwrap();
    assert_eq!(
        std::env::var("CHECKLIST_DESKTOP_TRIAL").unwrap(),
        tx.id.to_string()
    );
    let web = tx.web.unwrap();
    crate::assets::Assets::load(&store.web(web.id), Some(&web.pin)).unwrap();
    assert_eq!(
        fs::read(store.web(web.id).join("index.html")).unwrap(),
        b"candidate"
    );
    let bootstrap = Directory::open(root.to_owned()).unwrap();
    let _lock = bootstrap.lock().unwrap();
    bootstrap
        .write("bootstrapped", b"first view failed")
        .unwrap();
    // The event loop survives a broken first view. No render acknowledgement.
    std::thread::sleep(Wait::from_secs(30));
    panic!("trial remained alive after the watchdog timeout");
}
