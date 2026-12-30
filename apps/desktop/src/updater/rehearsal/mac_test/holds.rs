use super::*;
use std::{
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    process::Stdio,
    time::UNIX_EPOCH,
};

fn stamp(path: &Path) -> (u64, u64, u32, f64) {
    let meta = path.symlink_metadata().unwrap();
    let birth = meta.created().unwrap().duration_since(UNIX_EPOCH).unwrap();
    (
        meta.dev(),
        meta.ino(),
        meta.mode() & 0o170000,
        birth.as_secs_f64(),
    )
}

fn intent(source: &Path, scratch: bool) -> Value {
    let (dev, ino, _, birth) = stamp(source.parent().unwrap());
    let id = uuid::Uuid::new_v4().simple().to_string();
    let mut row = if scratch {
        let name = format!(".checklist-retiring-{id}");
        json!({"version":2,"state":"written","nonce":id,"name":name,"path":source.with_file_name(&name)})
    } else {
        let stage = source.with_file_name(format!(".saved-.checklist-trash-{id}"));
        json!({"version":1,"state":"intent","id":id,"route":"bundle","staged":stage})
    };
    row["source"] = json!(source);
    row["source_parent"] = json!([dev, ino, birth]);
    row["identity"] = json!(stamp(source));
    row
}

fn append(journal: &Path, row: &Value) {
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(journal)
        .unwrap();
    writeln!(file, "{row}").unwrap();
}

pub(super) fn recovery(store: &Store, tx: &Transaction) {
    let dir = tx.work().with_file_name("recovery-fixtures");
    fs::create_dir(&dir).unwrap();
    let trash = dir.join(".checklist-trash-moves.jsonl");
    let scratch = dir.join(".checklist-scratch-stages.jsonl");
    let source = tx.work().join("before");
    fs::create_dir(&source).unwrap();
    let row = intent(&source, false);
    append(&trash, &row);
    let ordinary = tx.work().join("ordinary");
    fs::rename(&source, &ordinary).unwrap();
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");
    assert_eq!(json!(stamp(&ordinary)), row["identity"]);
    fs::rename(&ordinary, &source).unwrap();

    let file = source.join("original");
    fs::write(&file, b"protected").unwrap();
    let row = intent(&file, true);
    append(&scratch, &row);
    let elsewhere = tx.work().join("original");
    fs::rename(&file, &elsewhere).unwrap();
    // The same basename in a different physical parent is still a stage.
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");
    assert_eq!(fs::read(&elsewhere).unwrap(), b"protected");
    fs::rename(&elsewhere, &file).unwrap();
    fs::hard_link(&file, dir.join("alias")).unwrap();
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");
    // A terminal scratch record releases even a multiply linked file.
    append(
        &scratch,
        &json!({"version":2,"nonce":row["nonce"],"state":"restored"}),
    );
    ancestor(store, tx, &trash);
    let invalid = dir.join("invalid");
    fs::rename(&scratch, &invalid).unwrap();
    fs::write(&scratch, b"{").unwrap();
    assert_eq!(assert_held(store, tx), "partial scratch append");
    fs::rename(&scratch, dir.join("partial")).unwrap();
    fs::rename(invalid, scratch).unwrap();
    exact_records(store, tx, &trash);
    incomplete_scan(store, tx, &dir);
    eprintln!(
        "Recovery holds passed for directory, file, parent, links, ancestor and incomplete journal"
    );
}

fn ancestor(store: &Store, tx: &Transaction, journal: &Path) {
    let parent = tx.installed.parent().unwrap();
    let former = parent.with_file_name(uuid::Uuid::new_v4().to_string());
    fs::rename(parent, &former).unwrap();
    let row = intent(&former, false);
    fs::rename(&former, parent).unwrap();
    append(journal, &row);
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");
    append(
        journal,
        &json!({"version":1,"id":row["id"],"state":"retained"}),
    );
    // Matching source and parent do not clear the intent until its stage is gone.
    let restored = intent(parent, false);
    append(journal, &restored);
    let sibling = Path::new(restored["staged"].as_str().unwrap());
    fs::create_dir(sibling).unwrap();
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");
    fs::rename(sibling, parent.join("cleared-stage")).unwrap();
}

pub(super) fn process(store: &Store, tx: &Transaction) {
    let file = tx.work().join("desktop.bin");
    fs::write(&file, b"between reads").unwrap();
    let mut child = Command::new("/bin/sh")
        .args(["-c", "printf R; read -r done || exit 0", "reader"])
        .arg(format!("--input={}", file.display()))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    let mut ready = [0];
    child.stdout.take().unwrap().read_exact(&mut ready).unwrap();
    assert_eq!(ready, [b'R']);
    let fds = Command::new("/usr/sbin/lsof")
        .args(["-nP", "-a", "-p", &child.id().to_string(), "+D"])
        .arg(tx.work())
        .output()
        .unwrap();
    assert_eq!(fds.status.code(), Some(1));
    assert!(fds.stdout.is_empty() && fds.stderr.is_empty());
    let held = assert_held(store, tx);
    drop(child.stdin.take());
    assert!(child.wait().unwrap().success());
    assert_eq!(held, "transaction in process arguments");
    assert_eq!(fs::read(&file).unwrap(), b"between reads");
    eprintln!("Live --input argument held retirement without an open descriptor, child exited");
}

fn moved(row: &Value, dest: &str) -> Value {
    json!({"version":1,"id":row["id"],"state":"moved","destination":dest,
        "destination_parent":null,"logical_bytes":0})
}

fn exact_records(store: &Store, tx: &Transaction, journal: &Path) {
    let path = tx.work().join("unsettled");
    fs::create_dir(&path).unwrap();
    let mut original = intent(&path, false);
    original["destination"] = json!("/Trash/a");
    original["destination_parent"] = Value::Null;
    append(journal, &original);
    fs::rename(&path, tx.work().join("renamed")).unwrap();
    let saved = journal.with_extension("saved");
    fs::copy(journal, &saved).unwrap();
    append(journal, &moved(&original, "/Trash/./a"));
    assert_eq!(assert_held(store, tx), "Trash receipt mismatch");
    fs::rename(journal, journal.with_extension("invalid")).unwrap();
    fs::rename(saved, journal).unwrap();

    let mut retry = original.clone();
    retry["id"] = json!(uuid::Uuid::new_v4().simple().to_string());
    retry["source"] = json!(format!("{}//unsettled", tx.work().display()));
    append(journal, &retry);
    append(journal, &moved(&retry, "/Trash/a"));
    assert_eq!(assert_held(store, tx), "unresolved recovery intent");

    // Only a later moved intent with the identical source text settles it.
    original["id"] = json!(uuid::Uuid::new_v4().simple().to_string());
    append(journal, &original);
    append(journal, &moved(&original, "/Trash/a"));
    eprintln!("Non-exact receipt and settlement held the queue and work directory");
}

fn incomplete_scan(store: &Store, tx: &Transaction, dir: &Path) {
    let scan = dir.join("lsof");
    for diagnostic in [
        "region info error: Operation timed out",
        "vnode: Input/output error",
    ] {
        fs::write(&scan, format!("p4242\0\nftxt\0n{diagnostic}\0\n")).unwrap();
        assert_eq!(assert_held(store, tx), "unread lsof record");
    }
    fs::write(
        scan,
        b"p4242\0\nf3\0nvnode: FD unavailable\0\nf4\0nvnode: process unavailable\0\n",
    )
    .unwrap();
    eprintln!("Unread mapping and file held the queue and work directory");
}
