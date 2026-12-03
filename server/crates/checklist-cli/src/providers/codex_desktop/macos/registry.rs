//! A read-only view of the enrolled account's supported Codex registry files.

use super::super::{QueueItem, policy::Queue};
use libsqlite3_sys as sql;
use std::{
    ffi::{CStr, CString},
    io,
    os::unix::{ffi::OsStrExt, fs::MetadataExt},
    path::{Path, PathBuf},
    ptr,
};
use uuid::Uuid;

const STATE_QUERY: &CStr = c"SELECT source,archived,rollout_path,
    id IN (SELECT id FROM threads WHERE source='vscode' COLLATE BINARY AND archived=0 AND updated_at>=?2
           ORDER BY updated_at DESC LIMIT 64)
    FROM threads WHERE id=?1 COLLATE BINARY LIMIT 2";
const QUEUE_QUERY: &CStr = c"SELECT 1 FROM queued_items WHERE thread_id=?1 COLLATE BINARY LIMIT 1";
const ITEM_QUERY: &CStr = c"SELECT 1 FROM queued_items WHERE thread_id=?1 COLLATE BINARY AND id=?2 COLLATE BINARY LIMIT 2";

pub(super) struct ThreadRow {
    pub(super) source: String,
    pub(super) archived: bool,
    pub(super) selected: bool,
    pub(super) rollout: Option<PathBuf>,
}

pub(super) struct Registry {
    pub(super) root: PathBuf,
    pub(super) uid: u32,
}

impl Registry {
    pub(super) fn thread(&self, id: Uuid, now: i64) -> Option<ThreadRow> {
        let id_text = id.to_string();
        self.read("state", 5, |db| {
            db.require_table("threads")?;
            let statement = db.query(STATE_QUERY)?;
            statement.text(1, &id_text)?;
            statement.number(2, now.saturating_sub(14 * 86_400))?;
            if !statement.next()? {
                return Err(Failure::Missing);
            }
            let source = statement.read_text(0)?;
            let archived = statement.read_number(1)? != 0;
            let path = PathBuf::from(statement.read_text(2)?);
            let selected = statement.read_number(3)? == 1;
            let suffix = format!("-{id}.jsonl");
            let rollout = (path.starts_with(self.root.join("sessions"))
                && path
                    .components()
                    .all(|part| !matches!(part, std::path::Component::ParentDir))
                && path
                    .file_name()
                    .is_some_and(|name| name.as_bytes().ends_with(suffix.as_bytes())))
            .then_some(path);
            if statement.next()? {
                return Err(Failure::Unsafe);
            }
            Ok(ThreadRow {
                source,
                archived,
                selected,
                rollout,
            })
        })
        .ok()
    }

    pub(super) fn queue(&self, thread: Uuid) -> Queue {
        match self.read("queue", 1, |db| {
            db.require_queue_schema()?;
            let statement = db.query(QUEUE_QUERY)?;
            statement.text(1, &thread.to_string())?;
            statement.next()
        }) {
            Ok(false) | Err(Failure::Missing) => Queue::Empty,
            Ok(true) => Queue::Occupied,
            Err(_) => Queue::Unreadable,
        }
    }

    pub(super) fn item(&self, thread: Uuid, item: &str) -> QueueItem {
        match self.read("queue", 1, |db| {
            db.require_queue_schema()?;
            let statement = db.query(ITEM_QUERY)?;
            statement.text(1, &thread.to_string())?;
            statement.text(2, item)?;
            let present = statement.next()?;
            if present && statement.next()? {
                return Err(Failure::Unsafe);
            }
            Ok(present)
        }) {
            Ok(true) => QueueItem::Pending,
            Ok(false) => QueueItem::Removed,
            Err(Failure::Locked) => QueueItem::Locked,
            Err(_) => QueueItem::Unreadable,
        }
    }

    fn read<T>(
        &self,
        stem: &str,
        version: u32,
        query: impl FnOnce(&Database) -> Result<T, Failure>,
    ) -> Result<T, Failure> {
        let folder = std::fs::symlink_metadata(&self.root).map_err(|_| Failure::Unsafe)?;
        if !folder.is_dir() || folder.uid() != self.uid || folder.mode() & 0o022 != 0 {
            return Err(Failure::Unsafe);
        }
        let prefix = format!("{stem}_");
        let names = std::fs::read_dir(&self.root).map_err(|_| Failure::Unsafe)?;
        for (index, entry) in names.enumerate().take(8193) {
            if index == 8192 {
                return Err(Failure::Unsafe);
            }
            let entry = entry.map_err(|_| Failure::Unsafe)?;
            let name = entry.file_name();
            if name
                .to_str()
                .and_then(|name| name.strip_prefix(&prefix))
                .and_then(|name| name.split_once(".sqlite"))
                .filter(|(_, suffix)| matches!(*suffix, "" | "-wal" | "-shm" | "-journal"))
                .and_then(|(version, _)| version.parse::<u32>().ok())
                .is_some_and(|n| n > version)
            {
                return Err(Failure::Unsafe);
            }
        }
        let path = self.root.join(format!("{stem}_{version}.sqlite"));
        let before = match std::fs::symlink_metadata(&path) {
            Ok(metadata) if safe_file(&metadata, self.uid) => Some(metadata),
            Err(error) if error.kind() == io::ErrorKind::NotFound => None,
            Ok(_) => return Err(Failure::Unsafe),
            Err(_) => return Err(Failure::Unsafe),
        };
        for suffix in ["-wal", "-shm", "-journal"] {
            let sidecar = self.root.join(format!("{stem}_{version}.sqlite{suffix}"));
            match std::fs::symlink_metadata(sidecar) {
                Ok(metadata) if before.is_none() || !safe_file(&metadata, self.uid) => {
                    return Err(Failure::Unsafe);
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => {
                    return Err(Failure::Unsafe);
                }
                _ => {}
            }
        }
        let Some(before) = before else {
            let current = self.require_same_root(&folder)?;
            if current.mtime() != folder.mtime() || current.mtime_nsec() != folder.mtime_nsec() {
                return Err(Failure::Unsafe);
            }
            return match std::fs::symlink_metadata(&path) {
                Err(error) if error.kind() == io::ErrorKind::NotFound => Err(Failure::Missing),
                _ => Err(Failure::Unsafe),
            };
        };
        let db = Database::open(&path)?;
        // The schema checks and row lookup must read the same SQLite snapshot.
        db.query(c"BEGIN")?.next()?;
        let value = query(&db)?;
        let after = std::fs::symlink_metadata(&path).map_err(|_| Failure::Unsafe)?;
        if !safe_file(&after, self.uid)
            || after.ino() != before.ino()
            || after.dev() != before.dev()
        {
            return Err(Failure::Unsafe);
        }
        self.require_same_root(&folder)?;
        Ok(value)
    }

    fn require_same_root(&self, before: &std::fs::Metadata) -> Result<std::fs::Metadata, Failure> {
        let current = std::fs::symlink_metadata(&self.root).map_err(|_| Failure::Unsafe)?;
        if !current.is_dir()
            || current.ino() != before.ino()
            || current.dev() != before.dev()
            || current.uid() != self.uid
            || current.mode() & 0o022 != 0
        {
            return Err(Failure::Unsafe);
        }
        Ok(current)
    }
}

fn safe_file(file: &std::fs::Metadata, uid: u32) -> bool {
    file.is_file() && file.uid() == uid && file.mode() & 0o022 == 0
}

enum Failure {
    Missing,
    Locked,
    Unsafe,
}

fn check(code: i32) -> Result<(), Failure> {
    match code & 255 {
        sql::SQLITE_OK => Ok(()),
        sql::SQLITE_LOCKED | sql::SQLITE_BUSY => Err(Failure::Locked),
        _ => Err(Failure::Unsafe),
    }
}

struct Database(*mut sql::sqlite3);

impl Database {
    fn open(path: &Path) -> Result<Self, Failure> {
        let path = CString::new(path.as_os_str().as_bytes()).map_err(|_| Failure::Unsafe)?;
        let mut database = Self(ptr::null_mut());
        // SAFETY: the path and output storage live through the call. SQLite
        // gives us an owned handle on success and some errors.
        let code = unsafe {
            sql::sqlite3_open_v2(
                path.as_ptr(),
                &mut database.0,
                sql::SQLITE_OPEN_READONLY
                    | sql::SQLITE_OPEN_NOFOLLOW
                    | sql::SQLITE_OPEN_PRIVATECACHE,
                ptr::null(),
            )
        };
        check(code)?;
        // SAFETY: this handle is open and exclusively accessed by this method.
        unsafe {
            sql::sqlite3_limit(database.0, sql::SQLITE_LIMIT_LENGTH, 256 * 1024);
            check(sql::sqlite3_db_config(
                database.0,
                sql::SQLITE_DBCONFIG_TRUSTED_SCHEMA,
                0_i32,
                ptr::null_mut::<i32>(),
            ))?;
            if sql::sqlite3_db_readonly(database.0, c"main".as_ptr()) != 1 {
                return Err(Failure::Unsafe);
            }
        }
        Ok(database)
    }

    fn require_table(&self, table: &str) -> Result<(), Failure> {
        let statement = self.query(
            c"SELECT 1 FROM pragma_table_list WHERE schema='main' AND name=?1 AND type='table'",
        )?;
        statement.text(1, table)?;
        if statement.next()? && !statement.next()? {
            Ok(())
        } else {
            Err(Failure::Unsafe)
        }
    }

    fn require_queue_schema(&self) -> Result<(), Failure> {
        self.require_table("queued_items")?;
        let columns =
            self.query(c"SELECT name,type,pk FROM pragma_table_info('queued_items','main')")?;
        let mut id = false;
        let mut thread = false;
        while columns.next()? {
            let primary = columns.read_number(2)?;
            match columns.read_text(0)?.as_str() {
                "id" if primary == 1 => id = columns.read_text(1)?.eq_ignore_ascii_case("TEXT"),
                "thread_id" if primary == 0 => {
                    thread = columns.read_text(1)?.eq_ignore_ascii_case("TEXT");
                }
                _ if primary != 0 => return Err(Failure::Unsafe),
                _ => {}
            }
        }
        if id && thread {
            Ok(())
        } else {
            Err(Failure::Unsafe)
        }
    }

    fn query(&self, command: &CStr) -> Result<Statement<'_>, Failure> {
        let mut statement = Statement {
            raw: ptr::null_mut(),
            _db: self,
        };
        // SAFETY: all strings are static SQL. The handle outlives its statement.
        check(unsafe {
            sql::sqlite3_prepare_v2(
                self.0,
                command.as_ptr(),
                -1,
                &mut statement.raw,
                ptr::null_mut(),
            )
        })?;
        // SAFETY: the prepared statement is valid.
        if unsafe { sql::sqlite3_stmt_readonly(statement.raw) } != 1 {
            return Err(Failure::Unsafe);
        }
        Ok(statement)
    }
}

impl Drop for Database {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: statements borrow the database and have already been finalized.
            unsafe { sql::sqlite3_close(self.0) };
        }
    }
}

struct Statement<'a> {
    raw: *mut sql::sqlite3_stmt,
    _db: &'a Database,
}

impl Statement<'_> {
    fn text(&self, index: i32, value: &str) -> Result<(), Failure> {
        let length = i32::try_from(value.len()).map_err(|_| Failure::Unsafe)?;
        // SAFETY: SQLite's TRANSIENT option copies the string at bind time.
        check(unsafe {
            sql::sqlite3_bind_text(
                self.raw,
                index,
                value.as_ptr().cast(),
                length,
                sql::SQLITE_TRANSIENT(),
            )
        })
    }

    fn number(&self, index: i32, value: i64) -> Result<(), Failure> {
        // SAFETY: the statement is still alive and is used on this thread only.
        check(unsafe { sql::sqlite3_bind_int64(self.raw, index, value) })
    }

    fn next(&self) -> Result<bool, Failure> {
        // SAFETY: the statement is valid and the calls are sequential.
        match unsafe { sql::sqlite3_step(self.raw) } {
            sql::SQLITE_ROW => Ok(true),
            sql::SQLITE_DONE => Ok(false),
            code => check(code).map(|()| false),
        }
    }

    fn read_text(&self, index: i32) -> Result<String, Failure> {
        // SAFETY: the query has a current row with this column index.
        if unsafe { sql::sqlite3_column_type(self.raw, index) } != sql::SQLITE_TEXT {
            return Err(Failure::Unsafe);
        }
        // SAFETY: SQLite keeps the returned bytes alive until step or finalize.
        // The result string copies only the exact validated column.
        let value = unsafe {
            let text = sql::sqlite3_column_text(self.raw, index);
            let bytes = usize::try_from(sql::sqlite3_column_bytes(self.raw, index))
                .map_err(|_| Failure::Unsafe)?;
            if text.is_null() {
                return Err(Failure::Unsafe);
            }
            std::slice::from_raw_parts(text, bytes)
        };
        if value.contains(&0) {
            return Err(Failure::Unsafe);
        }
        Ok(std::str::from_utf8(value)
            .map_err(|_| Failure::Unsafe)?
            .to_owned())
    }

    fn read_number(&self, index: i32) -> Result<i64, Failure> {
        // SAFETY: the query has a current row with this column index.
        if unsafe { sql::sqlite3_column_type(self.raw, index) } != sql::SQLITE_INTEGER {
            return Err(Failure::Unsafe);
        }
        Ok(unsafe { sql::sqlite3_column_int64(self.raw, index) })
    }
}

impl Drop for Statement<'_> {
    fn drop(&mut self) {
        if !self.raw.is_null() {
            // SAFETY: this is the owning wrapper for the prepared statement.
            unsafe { sql::sqlite3_finalize(self.raw) };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Fixture(PathBuf);

    impl Fixture {
        fn new() -> Self {
            let root = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../target")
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
            let path = self.0.join("queue_1.sqlite");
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
}
