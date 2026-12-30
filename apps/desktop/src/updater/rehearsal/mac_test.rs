use super::*;
use crate::updater::{mac, native, restart, storage::Transaction};
use flate2::{Compression, write::GzEncoder};
use std::{fs, path::Path, process::Command};

fn pack(bundle: &Path) -> Vec<u8> {
    let output = GzEncoder::new(Vec::new(), Compression::fast());
    let mut builder = tar::Builder::new(output);
    let mut todo = vec![bundle.to_owned()];
    while let Some(path) = todo.pop() {
        for item in fs::read_dir(path).unwrap() {
            let item = item.unwrap();
            let path = item.path();
            if item.file_type().unwrap().is_dir() {
                todo.push(path);
            } else {
                assert!(item.file_type().unwrap().is_file());
                let name = Path::new("Checklist.app").join(path.strip_prefix(bundle).unwrap());
                builder.append_path_with_name(path, name).unwrap();
            }
        }
    }
    builder.into_inner().unwrap().finish().unwrap()
}

#[test]
fn reject_unsigned_app() {
    let root = Directory::open(crate::state::profile(true).unwrap()).unwrap();
    let app = root.path.join("Checklist.app");
    let program = archive::program(&app);
    fs::create_dir_all(program.parent().unwrap()).unwrap();
    fs::copy(std::env::current_exe().unwrap(), program).unwrap();
    assert!(mac::validate(&app).is_err());
}

#[tokio::test]
#[ignore = "requires a disposable Apple-signed universal Desktop staging bundle"]
async fn signed_app_update_launch_and_rollback() {
    let source = std::env::var_os("CHECKLIST_TEST_SIGNED_APP").unwrap();
    let source = Path::new(&source);
    mac::validate(source).unwrap();
    let archive = pack(source);
    let (pins, routes) = fixture(archive.clone(), vec![1]);
    let app = install(&pins);
    let root = app.store.0.path.parent().unwrap();
    let verify_owner = owner_records(root);
    let installed = root.join("Checklist.app");
    let file = root.join("initial.tar.gz");
    fs::write(&file, archive).unwrap();
    archive::desktop(&file, &installed).unwrap();
    let (url, task) = server(routes).await;
    let feed = Feed::new(&url).unwrap();
    let (doc, release) = feed.check(UpdateStream::Nightly, &pins).await.unwrap();
    let staged = app
        .stage(&feed, doc, release, installed.clone())
        .await
        .unwrap();
    task.abort();
    let _ = task.await;
    let Outcome::Staged(tx) = staged else {
        panic!("missing staged app")
    };
    use std::os::unix::fs::MetadataExt;
    let original = fs::metadata(&installed).unwrap().ino();
    native::swap(&tx, true).unwrap();
    assert_ne!(fs::metadata(&installed).unwrap().ino(), original);
    let run = |mode: &str| {
        Command::new(archive::program(&installed))
            .arg(mode)
            .output()
            .unwrap()
    };
    let smoke = run("--smoke-test");
    assert!(
        smoke.status.success()
            && String::from_utf8_lossy(&smoke.stdout).contains("\"passed\":true")
    );
    eprintln!(
        "Signed app smoke: {}",
        String::from_utf8_lossy(&smoke.stdout)
    );
    native::swap(&tx, false).unwrap();
    fail_and_restore(&app.store, &tx);
    verify_owner();
    assert_eq!(fs::metadata(&installed).unwrap().ino(), original);
    mac::validate(&installed).unwrap();
    native::retire(&tx.work()).unwrap();
    assert!(!tx.work().exists());
    eprintln!("Retired transaction {}", tx.id);
}

fn fail_and_restore(store: &Store, tx: &Transaction) {
    let mut ledger = restart::persist(store, tx).unwrap();
    let launch = |tx: &Transaction, trial: bool| {
        let mut command = Command::new(archive::program(&tx.installed));
        command.arg(if trial {
            "--deliberate-launch-failure"
        } else {
            "--smoke-test"
        });
        command
    };
    let dir = Directory::open(store.0.path.parent().unwrap().to_owned()).unwrap();
    let mut restored =
        restart::activate(store, &mut ledger, tx, dir.lock().unwrap(), launch).unwrap();
    assert!(restored.wait().unwrap().success());
    assert_eq!(
        store.ledger().unwrap().failed.as_ref(),
        Some(&tx.release.digest)
    );
}
