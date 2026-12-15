//! The last tool catalog of each workspace of one issuer: `<dir>/catalog.json` (mode 0600).
//!
//! Equal catalogs share one allocation: the stored catalogs of all workspaces and the
//! catalogs of all enrolled conversations come from `intern`.

use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, PoisonError, Weak},
};

const FILE: &str = "catalog.json";
const MAX_BYTES: u64 = 8 * 1024 * 1024;

type Entries = BTreeMap<String, Arc<[Value]>>;

/// The live shared catalogs of this process. They are weak, so a catalog that no
/// workspace or enrollment holds any more is freed.
static SHARED: Mutex<Vec<Weak<[Value]>>> = Mutex::new(Vec::new());

/// The live catalog equal to `schemas`, or a new shared one that `share` builds.
fn intern_with<T: AsRef<[Value]>>(
    schemas: T,
    share: impl FnOnce(T) -> Arc<[Value]>,
) -> Arc<[Value]> {
    let mut live = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|catalog| catalog.strong_count() > 0);
    let equal = live
        .iter()
        .filter_map(Weak::upgrade)
        .find(|catalog| same_catalog(catalog, schemas.as_ref()));
    if let Some(catalog) = equal {
        return catalog;
    }
    let catalog = share(schemas);
    live.push(Arc::downgrade(&catalog));
    catalog
}

/// Whether two catalogs are equal. Different catalogs almost always differ in their
/// tool count or tool names, which are compared first; whole definitions are compared
/// only for the same tools in the same order.
fn same_catalog(shared: &[Value], schemas: &[Value]) -> bool {
    shared.len() == schemas.len()
        && shared
            .iter()
            .zip(schemas)
            .all(|(known, tool)| known["name"] == tool["name"])
        && shared == schemas
}

/// The shared copy of `schemas`; they are copied only when no live catalog is equal.
fn intern(schemas: &[Value]) -> Arc<[Value]> {
    intern_with(schemas, Arc::from)
}

/// The shared copy of `schemas`; they are moved in when no live catalog is equal.
pub(crate) fn intern_owned(schemas: Vec<Value>) -> Arc<[Value]> {
    intern_with(schemas, Arc::from)
}

/// The stored catalogs of one issuer, shared by all channels of that issuer.
pub struct Catalogs {
    dir: PathBuf,
    entries: Mutex<Entries>,
}

impl Catalogs {
    /// Read `<dir>/catalog.json`. A missing file is empty; a file that is not private
    /// or does not parse is logged and ignored, and the next enrollment replaces it.
    pub fn open(dir: &Path, owner_uid: u32) -> Self {
        let stored = match read(&dir.join(FILE), owner_uid) {
            Ok(stored) => stored,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                eprintln!("checklist-container-host: tool catalog not read: {error}");
                BTreeMap::new()
            }
        };
        let entries = stored
            .into_iter()
            .map(|(workspace, schemas)| (workspace, intern_owned(schemas)))
            .collect();
        Self {
            dir: dir.to_owned(),
            entries: Mutex::new(entries),
        }
    }

    /// The stored catalog of `workspace`; empty when no conversation enrolled there yet.
    pub fn get(&self, workspace: &str) -> Vec<Value> {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(workspace).map(|schemas| schemas.to_vec()))
            .unwrap_or_default()
    }

    /// Keep the catalog that an enrollment in `workspace` discovered. Interning it once
    /// finds the stored copy of an unchanged catalog, which `remember` then recognizes
    /// by its address alone.
    pub fn remember_discovered(&self, workspace: &str, schemas: &[Value]) {
        let shared = intern(schemas);
        self.remember(workspace, &shared);
    }

    /// Keep the catalog that an enrollment in `workspace` read. A failed write keeps it
    /// in memory for this host run. The stored catalog itself is recognized by address;
    /// any other catalog is interned first, and an equal one is not written again.
    pub fn remember(&self, workspace: &str, schemas: &[Value]) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        let known = entries.get(workspace);
        if known.is_some_and(|known| std::ptr::eq(known.as_ref(), schemas)) {
            return;
        }
        let shared = intern(schemas);
        if known.is_some_and(|known| Arc::ptr_eq(known, &shared)) {
            return;
        }
        entries.insert(workspace.to_owned(), shared);
        save_entries(&self.dir, &entries);
    }
}

fn save_entries(dir: &Path, entries: &Entries) {
    let stored: BTreeMap<&str, &[Value]> = entries
        .iter()
        .map(|(workspace, schemas)| (workspace.as_str(), schemas.as_ref()))
        .collect();
    let saved = serde_json::to_vec(&stored)
        .map_err(io::Error::other)
        .and_then(|bytes| write_private(dir, FILE, &bytes));
    if let Err(error) = saved {
        eprintln!("checklist-container-host: tool catalog not saved: {error}");
    }
}

/// Replace `<dir>/<name>` with `bytes` atomically; the file is mode 0600.
pub fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let next = dir.join(format!("{name}.next"));
    let mut file = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&next)?;
    file.set_permissions(Permissions::from_mode(0o600))?;
    file.write_all(bytes)?;
    file.sync_all()?;
    fs::rename(&next, dir.join(name))?;
    File::open(dir)?.sync_all()
}

fn read(path: &Path, owner_uid: u32) -> io::Result<BTreeMap<String, Vec<Value>>> {
    let metadata = fs::symlink_metadata(path)?;
    if metadata.file_type().is_symlink()
        || metadata.uid() != owner_uid
        || metadata.mode() & 0o7777 != 0o600
    {
        return Err(io::Error::new(
            ErrorKind::InvalidData,
            "catalog is not private",
        ));
    }
    if metadata.len() > MAX_BYTES {
        return Err(io::Error::new(ErrorKind::InvalidData, "catalog too large"));
    }
    serde_json::from_slice(&fs::read(path)?).map_err(io::Error::other)
}

#[cfg(test)]
mod tests {
    use super::{Catalogs, FILE, intern, intern_owned};
    use serde_json::{Value, json};
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::PathBuf,
        sync::Arc,
    };
    use uuid::Uuid;

    const WORKSPACE: &str = "/workspaces/project";

    struct Dir(PathBuf);

    impl Dir {
        fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("cl-catalog-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }

        fn uid(&self) -> u32 {
            fs::metadata(&self.0).unwrap().uid()
        }
    }

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn an_enrollment_catalog_is_listed_again_after_a_host_restart() {
        let dir = Dir::new();
        let uid = dir.uid();
        let first = Catalogs::open(&dir.0, uid);
        assert!(first.get(WORKSPACE).is_empty());
        let schemas = [json!({"name":"ticket_get"}), json!({"name":"ticket_list"})];
        first.remember(WORKSPACE, &schemas);
        assert_eq!(first.get(WORKSPACE), schemas);
        assert!(first.get("/workspaces/other").is_empty());
        let metadata = fs::metadata(dir.0.join(FILE)).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        let restarted = Catalogs::open(&dir.0, uid);
        assert_eq!(restarted.get(WORKSPACE), schemas);
        restarted.remember(WORKSPACE, &schemas[..1]);
        assert_eq!(Catalogs::open(&dir.0, uid).get(WORKSPACE), schemas[..1]);
    }

    #[test]
    fn a_catalog_file_that_is_not_private_or_not_json_is_ignored() {
        let dir = Dir::new();
        let uid = dir.uid();
        let path = dir.0.join(FILE);
        fs::write(
            &path,
            serde_json::to_vec(&json!({WORKSPACE:[{"name":"x"}]})).unwrap(),
        )
        .unwrap();
        fs::set_permissions(&path, Permissions::from_mode(0o644)).unwrap();
        assert!(Catalogs::open(&dir.0, uid).get(WORKSPACE).is_empty());
        fs::set_permissions(&path, Permissions::from_mode(0o600)).unwrap();
        assert_eq!(
            Catalogs::open(&dir.0, uid).get(WORKSPACE),
            [json!({"name":"x"})]
        );
        fs::write(&path, b"not json").unwrap();
        let catalogs = Catalogs::open(&dir.0, uid);
        assert!(catalogs.get(WORKSPACE).is_empty());
        catalogs.remember(WORKSPACE, &[json!({"name":"y"})]);
        assert_eq!(
            Catalogs::open(&dir.0, uid).get(WORKSPACE),
            [json!({"name":"y"})]
        );
    }

    fn stored(catalogs: &Catalogs, workspace: &str) -> Arc<[Value]> {
        Arc::clone(&catalogs.entries.lock().unwrap()[workspace])
    }

    /// A catalog as discovery parses it: a new `Vec` on every enrollment.
    fn discovered(marker: &str) -> Vec<Value> {
        vec![
            json!({"name": "task_get", "description": marker, "annotations": {"readOnlyHint": true}}),
            json!({"name": "task_create", "annotations": {"readOnlyHint": false}}),
        ]
    }

    #[test]
    fn enrollments_that_discover_an_unchanged_catalog_share_it_without_a_rewrite() {
        let dir = Dir::new();
        let catalogs = Catalogs::open(&dir.0, dir.uid());
        let marker = Uuid::new_v4().to_string();
        catalogs.remember_discovered(WORKSPACE, &discovered(&marker));
        let first = stored(&catalogs, WORKSPACE);
        let path = dir.0.join(FILE);
        fs::remove_file(&path).unwrap();

        // The interned copy that `remember` receives is the stored catalog itself.
        assert!(Arc::ptr_eq(&intern(&discovered(&marker)), &first));
        for _ in 0..3 {
            catalogs.remember_discovered(WORKSPACE, &discovered(&marker));
        }
        assert!(!path.exists(), "an unchanged catalog is not written again");
        assert!(Arc::ptr_eq(&stored(&catalogs, WORKSPACE), &first));

        // Other workspaces and enrolled conversations share the same copy.
        catalogs.remember_discovered("/workspaces/other", &discovered(&marker));
        assert!(Arc::ptr_eq(&stored(&catalogs, "/workspaces/other"), &first));
        assert!(Arc::ptr_eq(&intern_owned(discovered(&marker)), &first));
        let reopened = Catalogs::open(&dir.0, dir.uid());
        assert!(Arc::ptr_eq(&stored(&reopened, WORKSPACE), &first));

        // A changed catalog replaces the stored one and is written.
        fs::remove_file(&path).unwrap();
        catalogs.remember_discovered(WORKSPACE, &discovered(&marker)[..1]);
        assert!(path.exists(), "a changed catalog is written");
        assert_eq!(
            Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE),
            discovered(&marker)[..1]
        );

        let released = Arc::downgrade(&first);
        drop((first, catalogs, reopened));
        assert!(
            released.upgrade().is_none(),
            "a catalog that nothing holds is freed"
        );
    }

    #[test]
    fn only_equal_catalogs_share_one_copy() {
        let marker = Uuid::new_v4().to_string();
        let catalog = discovered(&marker);
        let shared = intern_owned(catalog.clone());
        assert!(Arc::ptr_eq(&shared, &intern(&catalog)));
        let mut changed = catalog.clone();
        changed[1]["description"] = json!("changed");
        assert!(!Arc::ptr_eq(&shared, &intern(&changed)));
        let reordered = [catalog[1].clone(), catalog[0].clone()];
        assert!(!Arc::ptr_eq(&shared, &intern(&reordered)));
        assert!(!Arc::ptr_eq(&shared, &intern(&catalog[..1])));
        assert_eq!(*intern(&changed), changed);
    }
}
