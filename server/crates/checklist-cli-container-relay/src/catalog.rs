//! The last tool catalog of each workspace of one issuer: `<dir>/catalog.json` (mode 0600).

use serde_json::Value;
use std::{
    collections::BTreeMap,
    fs::{self, File, OpenOptions, Permissions},
    io::{self, ErrorKind, Write},
    os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt},
    path::{Path, PathBuf},
    sync::Mutex,
};

const FILE: &str = "catalog.json";
const MAX_BYTES: u64 = 8 * 1024 * 1024;

type Entries = BTreeMap<String, Vec<Value>>;

/// The stored catalogs of one issuer, shared by all channels of that issuer.
pub struct Catalogs {
    dir: PathBuf,
    entries: Mutex<Entries>,
}

impl Catalogs {
    /// Read `<dir>/catalog.json`. A missing file is empty; a file that is not private
    /// or does not parse is logged and ignored, and the next enrollment replaces it.
    pub fn open(dir: &Path, owner_uid: u32) -> Self {
        let entries = match read(&dir.join(FILE), owner_uid) {
            Ok(entries) => entries,
            Err(error) if error.kind() == ErrorKind::NotFound => Entries::new(),
            Err(error) => {
                eprintln!("checklist-container-host: tool catalog not read: {error}");
                Entries::new()
            }
        };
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
            .and_then(|entries| entries.get(workspace).cloned())
            .unwrap_or_default()
    }

    /// Keep the catalog that an enrollment in `workspace` read. A failed write keeps it
    /// in memory for this host run.
    pub fn remember(&self, workspace: &str, schemas: &[Value]) {
        let Ok(mut entries) = self.entries.lock() else {
            return;
        };
        if entries.get(workspace).is_some_and(|known| known == schemas) {
            return;
        }
        entries.insert(workspace.to_owned(), schemas.to_vec());
        let saved = serde_json::to_vec(&*entries)
            .map_err(io::Error::other)
            .and_then(|bytes| write_private(&self.dir, FILE, &bytes));
        if let Err(error) = saved {
            eprintln!("checklist-container-host: tool catalog not saved: {error}");
        }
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

fn read(path: &Path, owner_uid: u32) -> io::Result<Entries> {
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
}
