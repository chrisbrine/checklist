//! The last tool catalog of each workspace of one issuer: `<dir>/catalog.json` (mode 0600).
//!
//! Equal catalogs share one allocation: the stored catalogs of all workspaces and the
//! catalogs of all enrolled conversations come from `intern`, once per enrollment.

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

#[cfg(test)]
thread_local! {
    /// Whole-catalog comparisons on this thread, so tests can count them per enrollment.
    static DEEP_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The tools of one conversation: the shared catalog that discovery read, then the
/// few tools that the host adds itself. Only the shared part is interned or stored.
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub shared: Arc<[Value]>,
    pub host: Vec<Value>,
}

impl Tools {
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.shared.iter().chain(&self.host)
    }
}

/// The live catalog equal to `schemas`, or `schemas` moved into a new shared one.
fn intern(schemas: Vec<Value>) -> Arc<[Value]> {
    let mut live = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|catalog| catalog.strong_count() > 0);
    let equal = live
        .iter()
        .filter_map(Weak::upgrade)
        .find(|catalog| same_catalog(catalog, &schemas));
    if let Some(catalog) = equal {
        return catalog;
    }
    let catalog = Arc::from(schemas);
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
        && same_definitions(shared, schemas)
}

fn same_definitions(shared: &[Value], schemas: &[Value]) -> bool {
    #[cfg(test)]
    DEEP_COMPARISONS.with(|count| count.set(count.get() + 1));
    shared == schemas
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
            .map(|(workspace, schemas)| (workspace, intern(schemas)))
            .collect();
        Self {
            dir: dir.to_owned(),
            entries: Mutex::new(entries),
        }
    }

    /// The stored catalog of `workspace`, shared and not copied; empty when no
    /// conversation enrolled there yet.
    pub fn get(&self, workspace: &str) -> Arc<[Value]> {
        self.entries
            .lock()
            .ok()
            .and_then(|entries| entries.get(workspace).cloned())
            .unwrap_or_default()
    }

    /// Keep the catalog that an enrollment in `workspace` discovered and return its shared copy.
    pub fn remember(&self, workspace: &str, schemas: Vec<Value>) -> Arc<[Value]> {
        self.store(workspace, schemas, true)
    }

    /// Store `schemas` only if `workspace` has no cached catalog yet (CL-903).
    pub fn remember_if_empty(&self, workspace: &str, schemas: Vec<Value>) -> Arc<[Value]> {
        self.store(workspace, schemas, false)
    }

    fn store(&self, workspace: &str, schemas: Vec<Value>, overwrite: bool) -> Arc<[Value]> {
        let shared = intern(schemas);
        let Ok(mut entries) = self.entries.lock() else { return shared };
        if entries.get(workspace).is_some_and(|k| if overwrite { Arc::ptr_eq(k, &shared) } else { !k.is_empty() }) {
            return shared;
        }
        entries.insert(workspace.to_owned(), Arc::clone(&shared));
        save_entries(&self.dir, &entries);
        shared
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

pub(crate) fn read_private(path: &Path, owner_uid: u32, max_bytes: u64) -> io::Result<Vec<u8>> {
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
    if metadata.len() > max_bytes {
        return Err(io::Error::new(ErrorKind::InvalidData, "catalog too large"));
    }
    fs::read(path)
}

fn read(path: &Path, owner_uid: u32) -> io::Result<BTreeMap<String, Vec<Value>>> {
    let bytes = read_private(path, owner_uid, MAX_BYTES)?;
    serde_json::from_slice(&bytes).map_err(io::Error::other)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::{Catalogs, DEEP_COMPARISONS, FILE, intern};
    use serde_json::{Value, json};
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::PathBuf,
        sync::Arc,
    };
    use uuid::Uuid;

    const WORKSPACE: &str = "/workspaces/project";

    pub(crate) struct Dir(pub(crate) PathBuf);

    /// The whole-catalog comparisons that this thread made so far.
    pub(crate) fn deep_comparisons() -> usize {
        DEEP_COMPARISONS.with(std::cell::Cell::get)
    }

    impl Dir {
        pub(crate) fn new() -> Self {
            let dir = std::env::temp_dir().join(format!("cl-catalog-{}", Uuid::new_v4()));
            fs::create_dir(&dir).unwrap();
            fs::set_permissions(&dir, Permissions::from_mode(0o700)).unwrap();
            Self(dir)
        }

        pub(crate) fn uid(&self) -> u32 {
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
        first.remember(WORKSPACE, schemas.to_vec());
        assert_eq!(*first.get(WORKSPACE), schemas);
        assert!(first.get("/workspaces/other").is_empty());
        let metadata = fs::metadata(dir.0.join(FILE)).unwrap();
        assert_eq!(metadata.mode() & 0o7777, 0o600);
        let restarted = Catalogs::open(&dir.0, uid);
        assert_eq!(*restarted.get(WORKSPACE), schemas);
        restarted.remember(WORKSPACE, schemas[..1].to_vec());
        assert_eq!(*Catalogs::open(&dir.0, uid).get(WORKSPACE), schemas[..1]);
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
            *Catalogs::open(&dir.0, uid).get(WORKSPACE),
            [json!({"name":"x"})]
        );
        fs::write(&path, b"not json").unwrap();
        let catalogs = Catalogs::open(&dir.0, uid);
        assert!(catalogs.get(WORKSPACE).is_empty());
        catalogs.remember(WORKSPACE, vec![json!({"name":"y"})]);
        assert_eq!(
            *Catalogs::open(&dir.0, uid).get(WORKSPACE),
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
        let first = catalogs.remember(WORKSPACE, discovered(&marker));
        assert!(Arc::ptr_eq(&stored(&catalogs, WORKSPACE), &first));
        let path = dir.0.join(FILE);
        fs::remove_file(&path).unwrap();

        // Each enrollment gets the stored catalog itself back for its conversation.
        for _ in 0..3 {
            let enrolled = catalogs.remember(WORKSPACE, discovered(&marker));
            assert!(Arc::ptr_eq(&enrolled, &first));
        }
        assert!(!path.exists(), "an unchanged catalog is not written again");
        assert!(Arc::ptr_eq(&stored(&catalogs, WORKSPACE), &first));

        // Other workspaces and enrolled conversations share the same copy.
        let other = catalogs.remember("/workspaces/other", discovered(&marker));
        assert!(Arc::ptr_eq(&other, &first));
        assert!(Arc::ptr_eq(&stored(&catalogs, "/workspaces/other"), &first));
        assert!(Arc::ptr_eq(&catalogs.get("/workspaces/other"), &first));
        let reopened = Catalogs::open(&dir.0, dir.uid());
        assert!(Arc::ptr_eq(&stored(&reopened, WORKSPACE), &first));

        // A changed catalog replaces the stored one and is written.
        fs::remove_file(&path).unwrap();
        catalogs.remember(WORKSPACE, discovered(&marker)[..1].to_vec());
        assert!(path.exists(), "a changed catalog is written");
        assert_eq!(
            *Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE),
            discovered(&marker)[..1]
        );

        let released = Arc::downgrade(&first);
        drop((first, other, catalogs, reopened));
        assert!(
            released.upgrade().is_none(),
            "a catalog that nothing holds is freed"
        );
    }

    #[test]
    fn only_equal_catalogs_share_one_copy() {
        let marker = Uuid::new_v4().to_string();
        let catalog = discovered(&marker);
        let shared = intern(catalog.clone());
        assert!(Arc::ptr_eq(&shared, &intern(catalog.clone())));
        let mut changed = catalog.clone();
        changed[1]["description"] = json!("changed");
        assert!(!Arc::ptr_eq(&shared, &intern(changed.clone())));
        let reordered = vec![catalog[1].clone(), catalog[0].clone()];
        assert!(!Arc::ptr_eq(&shared, &intern(reordered)));
        assert!(!Arc::ptr_eq(&shared, &intern(catalog[..1].to_vec())));
        assert_eq!(*intern(changed.clone()), changed);
    }

    #[test]
    fn remember_if_empty_seeds_once_and_never_overwrites_capture_catalog() {
        let dir = Dir::new();
        let catalogs = Catalogs::open(&dir.0, dir.uid());
        let no_capture = vec![json!({"name": "task_get"})];
        let with_capture = vec![
            json!({"name": "task_get"}),
            json!({"name": "work_source_capture"}),
        ];
        assert_eq!(
            *catalogs.remember_if_empty(WORKSPACE, no_capture.clone()),
            no_capture
        );
        assert_eq!(*catalogs.get(WORKSPACE), no_capture);
        catalogs.remember(WORKSPACE, with_capture.clone());
        assert_eq!(*catalogs.get(WORKSPACE), with_capture);
        let returned = catalogs.remember_if_empty(WORKSPACE, no_capture.clone());
        assert_eq!(*returned, no_capture);
        assert_eq!(*catalogs.get(WORKSPACE), with_capture);
        assert_eq!(*Catalogs::open(&dir.0, dir.uid()).get(WORKSPACE), with_capture);
    }
}
