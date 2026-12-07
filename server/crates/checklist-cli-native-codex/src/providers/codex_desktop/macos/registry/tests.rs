use super::*;
use crate::desktop_providers::policy::{OPEN_COOLDOWN_SECONDS, Refusal, freshness};

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let root = std::env::temp_dir()
            .canonicalize()
            .expect("canonical queue fixture parent")
            .join(format!("6c-queue-{}", Uuid::new_v4()));
        std::fs::create_dir(&root).unwrap();
        Self(root)
    }

    fn registry(&self) -> Registry {
        Registry {
            root: self.0.clone(),
            // SAFETY: getuid takes no arguments.
            uid: unsafe { libc::getuid() },
        }
    }

    fn fill(&self, command: &str) {
        self.fill_database("queue_1.sqlite", command);
    }

    fn fill_database(&self, name: &str, command: &str) {
        let path = self.0.join(name);
        let path = CString::new(path.as_os_str().as_bytes()).unwrap();
        let command = CString::new(format!("PRAGMA journal_mode=MEMORY; {command}")).unwrap();
        let mut db = Database(ptr::null_mut());
        // SAFETY: all strings and the output pointer are valid for the call.
        assert_eq!(
            unsafe {
                sql::sqlite3_open_v2(
                    path.as_ptr(),
                    &mut db.0,
                    sql::SQLITE_OPEN_READWRITE | sql::SQLITE_OPEN_CREATE,
                    ptr::null(),
                )
            },
            sql::SQLITE_OK
        );
        // SAFETY: the database is open and no callback or error allocation is requested.
        assert_eq!(
            unsafe {
                sql::sqlite3_exec(
                    db.0,
                    command.as_ptr(),
                    None,
                    ptr::null_mut(),
                    ptr::null_mut(),
                )
            },
            sql::SQLITE_OK
        );
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        let trash = super::super::home_directory().unwrap().join(".Trash");
        std::fs::rename(&self.0, trash.join(self.0.file_name().unwrap())).unwrap();
    }
}

#[test]
fn codex_queue_reader_rejects_unrecognized_types_and_primary_keys() {
    let thread = Uuid::new_v4();
    for schema in [
        "id INTEGER, thread_id BLOB",
        "id TEXT, thread_id TEXT",
        "id TEXT, thread_id TEXT PRIMARY KEY",
        "id TEXT, thread_id TEXT, PRIMARY KEY (id, thread_id)",
        "id TEXT PRIMARY KEY, thread_id VARCHAR(36)",
    ] {
        let fixture = Fixture::new();
        fixture.fill(&format!("CREATE TABLE queued_items({schema});"));
        assert_eq!(
            fixture.registry().queue(thread),
            Queue::Unreadable,
            "{schema}"
        );
        assert!(fixture.registry().item(thread, "fixture-item") == QueueItem::Unreadable);
    }
    let malformed = Fixture::new();
    fixture_blob(&malformed, thread);
    assert_eq!(malformed.registry().queue(thread), Queue::Unreadable);

    let fixture = Fixture::new();
    fixture.fill(&format!(
        "CREATE TABLE queued_items(id text PRIMARY KEY, thread_id TEXT, extra BLOB);
        INSERT INTO queued_items VALUES ('fixture-item','{thread}',NULL);"
    ));
    assert_eq!(fixture.registry().queue(thread), Queue::Occupied);
    assert_eq!(fixture.registry().queue(Uuid::new_v4()), Queue::Empty);
    assert!(fixture.registry().item(thread, "fixture-item") == QueueItem::Pending);
    assert!(fixture.registry().item(thread, "other") == QueueItem::Removed);
}

fn fixture_blob(fixture: &Fixture, thread: Uuid) {
    fixture.fill(&format!(
        "CREATE TABLE queued_items(id INTEGER, thread_id BLOB);
        INSERT INTO queued_items VALUES (1,x'{}');",
        thread.simple()
    ));
}

#[test]
fn codex_queue_reader_distinguishes_first_use_from_queue_sidecars_without_main() {
    let thread = Uuid::new_v4();
    let fixture = Fixture::new();
    assert_eq!(fixture.registry().queue(thread), Queue::Empty);
    // An empty queue on first use still obeys note activation and open cooldown.
    assert_first_use_timing();
    for filename in [
        "queue_1.sqlite-wal",
        "queue_1.sqlite-shm",
        "queue_1.sqlite-journal",
        "queue_2.sqlite-wal",
    ] {
        let fixture = Fixture::new();
        std::fs::write(fixture.0.join(filename), b"synthetic sidecar").unwrap();
        assert_eq!(
            fixture.registry().queue(thread),
            Queue::Unreadable,
            "{filename}"
        );
    }
}

fn assert_first_use_timing() {
    let live_at = 12_000;
    assert_eq!(freshness(live_at, live_at, live_at, true), Ok(()));
    assert_eq!(
        freshness(live_at - 1, live_at, live_at, true),
        Err(Refusal::PredatesActivation)
    );
    assert_eq!(OPEN_COOLDOWN_SECONDS, 300);
}

#[test]
fn codex_proof_workspace_uses_the_exact_active_app_thread_row() {
    let fixture = Fixture::new();
    let active = Uuid::new_v4();
    let sibling = Uuid::new_v4();
    let archived = Uuid::new_v4();
    let standalone = Uuid::new_v4();
    let root = fixture.0.display();
    fixture.fill_database(
        "state_5.sqlite",
        &format!(
            "CREATE TABLE threads(id TEXT PRIMARY KEY, source TEXT, archived INTEGER, cwd TEXT);
        INSERT INTO threads VALUES
            ('{active}','vscode',0,'{root}/one'),
            ('{sibling}','vscode',0,'{root}/two'),
            ('{archived}','vscode',1,'{root}/one'),
            ('{standalone}','cli',0,'{root}/one');"
        ),
    );
    std::fs::create_dir(fixture.0.join("one")).unwrap();
    std::fs::create_dir(fixture.0.join("two")).unwrap();
    let registry = fixture.registry();
    assert_eq!(registry.workspace(active), Some(fixture.0.join("one")));
    assert_eq!(registry.workspace(sibling), Some(fixture.0.join("two")));
    for refused in [archived, standalone, Uuid::new_v4()] {
        assert_eq!(registry.workspace(refused), None);
    }
}
