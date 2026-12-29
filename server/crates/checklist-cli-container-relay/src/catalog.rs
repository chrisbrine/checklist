//! Workspace catalogs in `<dir>/catalog.json` (0600); equal catalogs share one `Arc`.
use crate::declared::VersionedStore;
use checklist_client::commands::mcp::WORKSPACE_ADAPTED;
use serde_json::Value;
use std::collections::BTreeMap;
#[cfg(unix)]
use std::fs::{self, File, OpenOptions, Permissions};
#[cfg(unix)]
use std::io::{Read, Write};
use std::io::{self, ErrorKind};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
use std::path::Path;
use std::sync::{Arc, Mutex, PoisonError, Weak};
#[cfg(unix)]
use uuid::Uuid;

const FILE: &str = "catalog.json";
const MAX_BYTES: u64 = 8 * 1024 * 1024;
#[cfg(target_os = "macos")]
const OPEN_FLAGS: (i32, i32) = (0x0104, 62);
#[cfg(all(
    target_os = "linux",
    any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc64"
    )
))]
const OPEN_FLAGS: (i32, i32) = (0o104_000, 40);
#[cfg(all(
    target_os = "linux",
    not(any(
        target_arch = "aarch64",
        target_arch = "arm",
        target_arch = "powerpc64"
    ))
))]
const OPEN_FLAGS: (i32, i32) = (0o404_000, 40);
type Entries = BTreeMap<String, Arc<[Value]>>;
static SHARED: Mutex<Vec<Weak<[Value]>>> = Mutex::new(Vec::new());
#[cfg(test)]
thread_local! {
    static DEEP_COMPARISONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogMode {
    Full,
    PreserveCapture,
}
#[derive(Clone, Debug, Default)]
pub struct Tools {
    pub shared: Arc<[Value]>,
    pub host: Vec<Value>,
    pub folder: Option<crate::FolderNotice>,
}
impl Tools {
    pub fn iter(&self) -> impl Iterator<Item = &Value> {
        self.shared.iter().chain(&self.host)
    }
}
fn intern(schemas: Vec<Value>) -> Arc<[Value]> {
    let mut live = SHARED.lock().unwrap_or_else(PoisonError::into_inner);
    live.retain(|c| c.strong_count() > 0);
    let mut up = live.iter().filter_map(Weak::upgrade);
    if let Some(c) = up.find(|c| same_catalog(c, &schemas)) {
        return c;
    }
    let catalog = Arc::from(schemas);
    live.push(Arc::downgrade(&catalog));
    catalog
}
fn same_catalog(shared: &[Value], schemas: &[Value]) -> bool {
    let names = shared.iter().map(|t| &t["name"]);
    if shared.len() != schemas.len() || !names.eq(schemas.iter().map(|t| &t["name"])) {
        return false;
    }
    #[cfg(test)]
    DEEP_COMPARISONS.with(|c| c.set(c.get() + 1));
    shared == schemas
}
#[derive(Clone)]
pub struct Catalogs {
    store: VersionedStore<Entries>,
}
impl Catalogs {
    pub fn open(dir: &Path, owner_uid: u32) -> Self {
        let stored = match read(&dir.join(FILE), owner_uid) {
            Ok(s) => s,
            Err(e) if e.kind() == ErrorKind::NotFound => BTreeMap::new(),
            Err(e) => {
                eprintln!("checklist-container-host: tool catalog not read: {e}");
                BTreeMap::new()
            }
        };
        let entries = stored.into_iter().map(|(w, s)| (w, intern(s))).collect();
        Self {
            store: VersionedStore::new(dir, entries),
        }
    }
    pub fn get(&self, ws: &str) -> Arc<[Value]> {
        self.store
            .entries
            .lock()
            .ok()
            .and_then(|e| e.get(ws).cloned())
            .unwrap_or_default()
    }
    pub fn remember(&self, ws: &str, schemas: Vec<Value>) -> Arc<[Value]> {
        self.remember_with_mode(ws, schemas, CatalogMode::Full)
    }
    pub fn remember_with_mode(&self, ws: &str, s: Vec<Value>, mode: CatalogMode) -> Arc<[Value]> {
        let (own, dirty) = self.stage_remember(ws, s, mode);
        if let Some((v, snap)) = dirty {
            self.store
                .persist_sync(FILE, "tool catalog", v, || encode_catalog(&snap));
        }
        own
    }
    pub async fn remember_async(&self, ws: &str, s: Vec<Value>, mode: CatalogMode) -> Arc<[Value]> {
        let (own, dirty) = self.stage_remember(ws, s, mode);
        if let Some((v, snap)) = dirty {
            let _ = self
                .store
                .persist_bg(FILE, "tool catalog", v, move || encode_catalog(&snap))
                .await;
        }
        own
    }
    fn stage_remember(
        &self,
        ws: &str,
        s: Vec<Value>,
        m: CatalogMode,
    ) -> (Arc<[Value]>, Option<(u64, Entries)>) {
        let own = intern(s);
        let Ok(mut entries) = self.store.entries.lock() else {
            return (own, None);
        };
        let prev = entries.get(ws);
        let kept = match prev {
            Some(p) if m == CatalogMode::PreserveCapture && !p.is_empty() => {
                intern(merge_catalog(p, &own))
            }
            _ => Arc::clone(&own),
        };
        if prev.is_some_and(|k| Arc::ptr_eq(k, &kept)) {
            return (own, None);
        }
        entries.insert(ws.to_owned(), kept);
        (own, Some((self.store.next_version(), entries.clone())))
    }
}
fn merge_catalog(existing: &[Value], fresh: &[Value]) -> Vec<Value> {
    let mut old = BTreeMap::new();
    for t in existing {
        if let Some(n) = t["name"].as_str() {
            old.insert(n, t);
        }
    }
    let mut out = Vec::with_capacity(fresh.len());
    for tool in fresh {
        let name = tool["name"]
            .as_str()
            .filter(|n| WORKSPACE_ADAPTED.contains(n));
        let prior = name.and_then(|n| old.get(n).copied());
        let adapted = prior.filter(|t| is_ws_adapted(t) && !is_ws_adapted(tool));
        out.push(adapted.unwrap_or(tool).clone());
    }
    if let Some(cap) = old.get("work_source_capture")
        && needs_capture(&out)
    {
        out.push((*cap).clone());
    }
    out
}
pub(crate) fn needs_capture(tools: &[Value]) -> bool {
    let has = |n: &str| tools.iter().any(|t| t["name"] == n);
    !has("work_source_capture") && has("work_submit") && has("attachment_add") && has("task_get")
}
fn is_ws_adapted(tool: &Value) -> bool {
    let props = &tool["inputSchema"]["properties"];
    match tool["name"].as_str() {
        Some("attachment_add") => props["mode"]["enum"]
            .as_array()
            .is_some_and(|v| v.iter().any(|m| m == "external_reference")),
        Some("media_intake_preview") => props["sources"]["items"]["oneOf"].is_array(),
        Some("import_preview" | "import_commit") => props.get("path").is_some(),
        _ => false,
    }
}
fn encode_catalog(entries: &Entries) -> serde_json::Result<Vec<u8>> {
    let stored: BTreeMap<&str, &[Value]> = entries
        .iter()
        .map(|(w, s)| (w.as_str(), s.as_ref()))
        .collect();
    serde_json::to_vec(&stored)
}
#[cfg(unix)]
pub fn write_private(dir: &Path, name: &str, bytes: &[u8]) -> io::Result<()> {
    let temp = dir.join(format!(".{name}.{}", Uuid::new_v4()));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&temp)?;
    let res = (|| {
        file.set_permissions(Permissions::from_mode(0o600))?;
        file.write_all(bytes)?;
        file.sync_all()?;
        drop(file);
        fs::rename(&temp, dir.join(name))?;
        File::open(dir)?.sync_all()
    })();
    if res.is_err() {
        let _ = fs::remove_file(&temp);
    }
    res
}

#[cfg(windows)]
pub use checklist_client::transport::win32::dacl::write_private_file as write_private;

#[cfg(unix)]
pub(crate) fn read_private(path: &Path, owner_uid: u32, max_bytes: u64) -> io::Result<Vec<u8>> {
    let (flags, eloop) = OPEN_FLAGS;
    let not_priv = || io::Error::new(ErrorKind::InvalidData, "catalog is not private");
    let map_err = |e: io::Error| {
        if e.raw_os_error() == Some(eloop) {
            not_priv()
        } else {
            e
        }
    };
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(flags)
        .open(path)
        .map_err(map_err)?;
    let m = file.metadata()?;
    if !m.is_file() || m.uid() != owner_uid || m.mode() & 0o7777 != 0o600 {
        return Err(not_priv());
    }
    let too_big = || io::Error::new(ErrorKind::InvalidData, "catalog too large");
    if m.len() > max_bytes {
        return Err(too_big());
    }
    let mut bytes = Vec::new();
    file.take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    (bytes.len() as u64 <= max_bytes)
        .then_some(bytes)
        .ok_or_else(too_big)
}

#[cfg(windows)]
pub(crate) fn read_private(path: &Path, _owner_uid: u32, max_bytes: u64) -> io::Result<Vec<u8>> {
    checklist_client::transport::win32::dacl::read_private_file(path, max_bytes)
}
fn read(path: &Path, uid: u32) -> io::Result<BTreeMap<String, Vec<Value>>> {
    serde_json::from_slice(&read_private(path, uid, MAX_BYTES)?).map_err(io::Error::other)
}
#[cfg(test)]
pub(crate) mod tests;
