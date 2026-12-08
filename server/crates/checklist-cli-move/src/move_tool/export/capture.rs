mod authority;
mod coverage;
mod managed;
mod schema;

use super::{
    Result,
    paths::{Directory, Pinned, hash_stream},
    refusal, sha256,
    sqlite::Database,
};
use serde::Deserialize;
use serde::de::IgnoredAny;
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    io::{self, BufReader, Read, Seek},
    os::unix::fs::FileExt,
    path::Path,
};
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

const SCHEMA: i64 = 6;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Fence {
    format: String,
    version: u32,
    fence_id: Uuid,
    source_incarnation: Uuid,
    source_manifest_sha256: String,
    captured_at: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: u32,
    kind: String,
    #[serde(rename = "operationID")]
    operation_id: String,
    #[serde(rename = "storeID")]
    store_id: String,
    #[serde(rename = "sourceRoot")]
    source_root: String,
    schema: i64,
    #[serde(rename = "databaseSHA256")]
    database_sha256: String,
    #[serde(rename = "databaseSize")]
    database_size: u64,
    #[serde(rename = "objects")]
    _objects: IgnoredAny,
    #[serde(rename = "unavailable")]
    _unavailable: IgnoredAny,
    #[serde(rename = "recordFamilies")]
    record_families: Option<BTreeMap<String, u64>>,
    #[serde(rename = "tableRows")]
    table_rows: Option<BTreeMap<String, u64>>,
    #[serde(rename = "externalReferences")]
    _external_references: IgnoredAny,
    #[serde(rename = "capturedAt")]
    captured_at: Option<String>,
    #[serde(rename = "managedLossProtocol")]
    managed_loss_protocol: Option<u32>,
}

#[derive(Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Identity {
    format_version: u32,
    logical_store_id: Uuid,
    incarnation: Uuid,
    database_generation: u32,
    schema_revision: i64,
    state: String,
}

use checklist_move_json::inventory::SourceRef as ManagedReference;

pub(super) struct Capture {
    pub(super) root: Directory,
    pub(super) database: Pinned,
    fence_file: Pinned,
    manifest_file: Pinned,
    intent_file: Pinned,
    identity_file: Option<Pinned>,
    identity: Option<Identity>,
    manifest: RawManifest,
    manifest_sha256: String,
    fence: Fence,
}

impl Capture {
    pub(super) fn open(root: &Path, fence: &Path, fence_digest: &str) -> Result<Self> {
        let root = Directory::open(root)?;
        let source = open_fence(&root, fence, fence_digest)?;
        Self::with_source(root, source)
    }

    /// Open a completed Swift backup folder that the owner selected for restore.
    /// The owner archive selection supplies the same four source values as an
    /// operator fence, so every identity check below stays the same.
    pub(super) fn open_archive(root: &Path, selection: &Path) -> Result<Self> {
        let root = Directory::open(root)?;
        let source = open_selection(&root, selection)?;
        Self::with_source(root, source)
    }

    fn with_source(root: Directory, (fence_file, fence): (Pinned, Fence)) -> Result<Self> {
        let capture_time = parse_time(&fence.captured_at)?;
        let (manifest_file, manifest, manifest_sha256) =
            open_manifest(&root, &fence, capture_time)?;
        let intent_file = open_intent(&root, &manifest)?;
        require_no_journals(&root)?;
        root.absent(c".backup-failed.json")?;

        let (identity_file, identity) = open_identity_sidecar(&root)?;
        let database = open_database(&root, &manifest)?;
        Ok(Self {
            root,
            database,
            fence_file,
            manifest_file,
            intent_file,
            identity_file,
            identity,
            manifest,
            manifest_sha256,
            fence,
        })
    }

    pub(super) fn check(&self) -> Result<()> {
        self.root.check()?;
        self.fence_file.check()?;
        self.manifest_file.check()?;
        self.intent_file.check()?;
        if let Some(file) = &self.identity_file {
            file.check()?;
        }
        require_no_journals(&self.root)?;
        self.root.absent(c".backup-failed.json")?;
        self.database.check()
    }

    pub(super) fn verify_identity(&self, db: &Database<'_>) -> Result<()> {
        schema::verify_schema(db)?;
        let mut rows = db.query("PRAGMA user_version")?;
        if rows
            .next()?
            .ok_or_else(|| refusal("missing SQLite schema version"))?
            .integer(0)?
            != self.manifest.schema
        {
            return Err(refusal("SQLite schema differs from capture manifest"));
        }
        let raw = metadata(db, "store_identity")?
            .ok_or_else(|| refusal("missing captured store identity"))?;
        let identity: Identity = serde_json::from_str(&raw)?;
        let store_incarnation = metadata(db, "incarnation")?.and_then(|s| Uuid::parse_str(&s).ok());
        if self
            .identity
            .as_ref()
            .is_some_and(|sidecar| sidecar != &identity)
            || identity.incarnation != self.fence.source_incarnation
            || store_incarnation != Some(identity.incarnation)
            || identity.format_version != 1
            || identity.database_generation != 1
            || identity.schema_revision != self.manifest.schema
            || identity.state != "ready"
            || identity.logical_store_id.is_nil()
            || Uuid::parse_str(&self.manifest.store_id).ok() != Some(identity.logical_store_id)
        {
            return Err(refusal(
                "captured store identity, manifest and source fence disagree",
            ));
        }
        Ok(())
    }

    pub(super) fn family_counts(&self) -> Option<&BTreeMap<String, u64>> {
        self.manifest.record_families.as_ref()
    }

    pub(super) fn table_counts(&self) -> Option<&BTreeMap<String, u64>> {
        self.manifest.table_rows.as_ref()
    }

    pub(super) fn scope(&self) -> Value {
        json!({
            "store_id": self.manifest.store_id,
            "capture_operation_id": self.manifest.operation_id,
            "capture_manifest_sha256": self.manifest_sha256,
            "sqlite_sha256": self.manifest.database_sha256,
            "sqlite_bytes": self.manifest.database_size.to_string(),
        })
    }

    pub(super) fn incarnation(&self) -> Uuid {
        self.fence.source_incarnation
    }
    pub(super) fn fence_id(&self) -> Uuid {
        self.fence.fence_id
    }
    pub(super) fn capture_time(&self) -> &str {
        &self.fence.captured_at
    }
    pub(super) fn schema(&self) -> i64 {
        self.manifest.schema
    }
}

fn open_fence(root: &Directory, fence: &Path, fence_digest: &str) -> Result<(Pinned, Fence)> {
    let fence_file = Directory::distinct_file(fence, root)?;
    fence_file.lock()?;
    let fence_bytes = fence_file.bounded(4096)?;
    if !is_digest(fence_digest) || sha256(&fence_bytes) != fence_digest {
        return Err(refusal("source fence does not match the approved digest"));
    }
    let fence: Fence = serde_json::from_slice(&fence_bytes)?;
    if fence.format != "checklist-source-fence"
        || fence.version != 1
        || fence.fence_id.is_nil()
        || fence.source_incarnation.is_nil()
        || !is_digest(&fence.source_manifest_sha256)
    {
        return Err(refusal("unsupported source fence"));
    }
    Ok((fence_file, fence))
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Selection {
    format: String,
    version: u32,
    selection_id: Uuid,
    source_incarnation: Uuid,
    source_manifest_sha256: String,
    captured_at: String,
}

fn open_selection(root: &Directory, selection: &Path) -> Result<(Pinned, Fence)> {
    let file = Directory::distinct_file(selection, root)?;
    let selection: Selection = serde_json::from_slice(&file.bounded(4096)?)?;
    if selection.format != "checklist-archive-selection"
        || selection.version != 1
        || selection.selection_id.is_nil()
        || selection.source_incarnation.is_nil()
        || !is_digest(&selection.source_manifest_sha256)
    {
        return Err(refusal("unsupported owner archive selection"));
    }
    let fence = Fence {
        format: selection.format,
        version: selection.version,
        fence_id: selection.selection_id,
        source_incarnation: selection.source_incarnation,
        source_manifest_sha256: selection.source_manifest_sha256,
        captured_at: selection.captured_at,
    };
    Ok((file, fence))
}

fn open_manifest(
    root: &Directory,
    fence: &Fence,
    capture_time: time::OffsetDateTime,
) -> Result<(Pinned, RawManifest, String)> {
    let manifest_file = root.regular("manifest.json")?;
    let manifest_len = manifest_file.file.metadata()?.len();
    if manifest_len > checklist_move_json::limits::get("capture_manifest_bytes") as u64 {
        return Err(refusal("capture manifest exceeds its bound"));
    }
    let mut input = &manifest_file.file;
    let manifest_sha256 = hash_stream(input, io::sink(), manifest_len)?;
    if manifest_sha256 != fence.source_manifest_sha256 {
        return Err(refusal(
            "capture manifest does not match the approved fence",
        ));
    }
    input.rewind()?;
    let manifest: RawManifest = serde_json::from_reader(BufReader::new(input.take(manifest_len)))?;
    manifest_file.check()?;
    if !matches!(manifest.format, 1..=3)
        || manifest.kind != "checklist-store-snapshot"
        || manifest.schema != SCHEMA
        || !is_digest(&manifest.database_sha256)
        || manifest.database_size == 0
        || !matches!(manifest.managed_loss_protocol, None | Some(1))
    {
        return Err(refusal("unsupported verified Swift snapshot"));
    }
    if let Some(time) = &manifest.captured_at
        && parse_time(time)? != capture_time
    {
        return Err(refusal("fence time differs from capture time"));
    }
    Ok((manifest_file, manifest, manifest_sha256))
}

fn open_intent(root: &Directory, manifest: &RawManifest) -> Result<Pinned> {
    Uuid::parse_str(&manifest.operation_id)
        .map_err(|_| refusal("invalid snapshot operation ID"))?;
    let intent_file = root.regular("intent.json")?;
    let intent: BTreeMap<String, String> = serde_json::from_slice(&intent_file.bounded(4096)?)?;
    let expected = BTreeMap::from([
        ("format".into(), manifest.format.to_string()),
        ("kind".into(), manifest.kind.clone()),
        ("operation_id".into(), manifest.operation_id.clone()),
        ("store_id".into(), manifest.store_id.clone()),
        ("source_root".into(), manifest.source_root.clone()),
    ]);
    if intent != expected {
        return Err(refusal(
            "Swift snapshot intent differs from the verified manifest",
        ));
    }
    Ok(intent_file)
}

fn open_identity_sidecar(root: &Directory) -> Result<(Option<Pinned>, Option<Identity>)> {
    // Swift snapshots normally keep the source identity in SQLite. A
    // packaging procedure can also supply the verified identity sidecar.
    Ok(match root.regular("checklist-store.identity.json") {
        Ok(file) => {
            let identity: Identity = serde_json::from_slice(&file.bounded(4096)?)?;
            (Some(file), Some(identity))
        }
        Err(e)
            if e.downcast_ref::<io::Error>()
                .is_some_and(|e| e.kind() == io::ErrorKind::NotFound) =>
        {
            (None, None)
        }
        Err(e) => return Err(e),
    })
}

fn open_database(root: &Directory, manifest: &RawManifest) -> Result<Pinned> {
    let database = root.regular("database.sqlite")?;
    let mut header = [0_u8; 20];
    database.file.read_exact_at(&mut header, 0)?;
    if &header[..16] != b"SQLite format 3\0" || header[18..20] != [1, 1] {
        return Err(refusal(
            "capture must have a normalized rollback-mode SQLite header",
        ));
    }
    let digest = hash_stream(&database.file, io::sink(), manifest.database_size)?;
    if digest != manifest.database_sha256 {
        return Err(refusal("SQLite digest differs from the verified capture"));
    }
    database.check()?;
    Ok(database)
}

fn require_no_journals(root: &Directory) -> Result<()> {
    for journal in [
        c"database.sqlite-wal",
        c"database.sqlite-shm",
        c"database.sqlite-journal",
    ] {
        root.absent(journal)?;
    }
    Ok(())
}

fn parse_time(value: &str) -> Result<time::OffsetDateTime> {
    Ok(time::OffsetDateTime::parse(value, &Rfc3339)?)
}

pub(super) fn is_digest(value: &str) -> bool {
    value.len() == 64
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

pub(super) fn metadata(db: &Database<'_>, key: &str) -> Result<Option<String>> {
    let mut query = db.query("SELECT value FROM metadata WHERE key=?1")?;
    query.bind(1, key)?;
    query
        .next()?
        .map(|row| row.text(0).map(str::to_owned))
        .transpose()
}
