//! The last tool catalog of each workspace of one issuer: `<dir>/catalog.json` (mode 0600).

use checklist_client::commands::Digest;
use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::{Arc, Mutex, OnceLock, Weak},
};

const FILE: &str = "catalog.json";
const MAX_BYTES: u64 = 8 * 1024 * 1024;

type SchemaDigest = [u8; 32];
type Entries = BTreeMap<String, StoredCatalog>;

struct StoredCatalog {
    digest: SchemaDigest,
    schemas: Arc<[Value]>,
}

fn schema_pool() -> &'static Mutex<BTreeMap<SchemaDigest, Weak<[Value]>>> {
    static POOL: OnceLock<Mutex<BTreeMap<SchemaDigest, Weak<[Value]>>>> = OnceLock::new();
    POOL.get_or_init(Default::default)
}

fn schema_digest(schemas: &[Value]) -> SchemaDigest {
    let bytes = serde_json::to_vec(schemas).expect("tool schemas always serialize");
    let mut digest = [0u8; 32];
    digest.copy_from_slice(Digest::hash(&bytes).as_bytes());
    digest
}

fn intern_with(digest: SchemaDigest, build: impl FnOnce() -> Arc<[Value]>) -> Arc<[Value]> {
    let mut pool = schema_pool()
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    if let Some(shared) = pool.get(&digest).and_then(Weak::upgrade) {
        return shared;
    }
    pool.retain(|_, weak| weak.strong_count() > 0);
    let shared = build();
    pool.insert(digest, Arc::downgrade(&shared));
    shared
}

pub(crate) fn intern_owned(schemas: Vec<Value>) -> Arc<[Value]> {
    let digest = schema_digest(&schemas);
    intern_with(digest, || Arc::from(schemas))
}

fn intern_slice(digest: SchemaDigest, schemas: &[Value]) -> Arc<[Value]> {
    intern_with(digest, || Arc::from(schemas))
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
        let raw = match read(&dir.join(FILE), owner_uid) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(error) => {
                eprintln!("checklist-container-host: tool catalog not read: {error}");
                BTreeMap::new()
            }
        };
        let entries = raw
            .into_iter()
            .map(|(workspace, schemas)| {
                let digest = schema_digest(&schemas);
                let schemas = intern_with(digest, || Arc::from(schemas));
                (workspace, StoredCatalog { digest, schemas })
            })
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
            .and_then(|entries| entries.get(workspace).map(|entry| entry.schemas.to_vec()))
            .unwrap_or_default()
    }

    /// Keep the catalog that an enrollment in `workspace` read. A failed write keeps it
    /// in memory for this host run.
    pub fn remember(&self, workspace: &str, schemas: &[Value]) {
        if self.matches_pointer(workspace, schemas) {
            return;
        }
        let digest = schema_digest(schemas);
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries
            .get(workspace)
            .is_some_and(|known| known.digest == digest)
        {
            return;
        }
        let shared = intern_slice(digest, schemas);
        entries.insert(
            workspace.to_owned(),
            StoredCatalog {
                digest,
                schemas: shared,
            },
        );
        save_entries(&self.dir, &entries);
    }

    fn matches_pointer(&self, workspace: &str, schemas: &[Value]) -> bool {
        self.entries.lock().ok().is_some_and(|entries| {
            entries
                .get(workspace)
                .is_some_and(|known| std::ptr::eq(known.schemas.as_ref(), schemas))
        })
    }
}

fn save_entries(dir: &Path, entries: &Entries) {
    let wire: BTreeMap<&str, &[Value]> = entries
        .iter()
        .map(|(workspace, entry)| (workspace.as_str(), entry.schemas.as_ref()))
        .collect();
    let saved = serde_json::to_vec(&wire)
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
    use super::{Catalogs, FILE};
    use serde_json::json;
    use std::{
        fs::{self, Permissions},
        os::unix::fs::{MetadataExt, PermissionsExt},
        path::PathBuf,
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

    fn shared_of(catalogs: &Catalogs, workspace: &str) -> std::sync::Arc<[serde_json::Value]> {
        let entries = catalogs.entries.lock().unwrap();
        std::sync::Arc::clone(&entries[workspace].schemas)
    }

    #[test]
    fn identical_catalogs_share_arc_across_workspaces_and_skip_redundant_writes() {
        let dir = Dir::new();
        let uid = dir.uid();
        let marker = Uuid::new_v4().to_string();
        let schemas = vec![
            json!({"name": "ticket_get", "description": marker, "annotations": {"readOnlyHint": true}}),
            json!({"name": "task_create", "annotations": {"readOnlyHint": false}}),
        ];

        let catalogs = Catalogs::open(&dir.0, uid);
        catalogs.remember("/workspaces/alpha", &schemas);
        catalogs.remember("/workspaces/beta", &schemas.clone());
        let (alpha, beta) = (
            shared_of(&catalogs, "/workspaces/alpha"),
            shared_of(&catalogs, "/workspaces/beta"),
        );
        assert!(std::sync::Arc::ptr_eq(&alpha, &beta));

        let broker_shared = super::intern_owned(schemas.clone());
        assert!(std::sync::Arc::ptr_eq(&alpha, &broker_shared));

        let path = dir.0.join(FILE);
        fs::remove_file(&path).unwrap();
        catalogs.remember("/workspaces/alpha", &alpha);
        assert!(!path.exists(), "identical Arc pointer must skip rewrite");
        catalogs.remember("/workspaces/alpha", &schemas);
        assert!(!path.exists(), "identical digest must skip rewrite");

        catalogs.remember("/workspaces/alpha", &schemas[..1]);
        assert!(path.exists(), "changed catalog must persist to disk");

        let reopened = Catalogs::open(&dir.0, uid);
        assert!(std::sync::Arc::ptr_eq(
            &shared_of(&reopened, "/workspaces/alpha"),
            &shared_of(&catalogs, "/workspaces/alpha"),
        ));

        let weak = std::sync::Arc::downgrade(&broker_shared);
        drop((broker_shared, alpha, beta, catalogs, reopened));
        assert!(
            weak.upgrade().is_none(),
            "interner must release weak entry once all strong refs drop"
        );
    }
}
