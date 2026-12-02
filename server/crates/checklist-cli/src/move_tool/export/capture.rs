use super::paths::{Directory, Pinned, c_name, hash_stream, parts};
use super::{
    Result,
    inventory::{self, Object},
    refusal, sha256,
    sqlite::{Database, Rows},
};
use serde::de::IgnoredAny;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::{BTreeMap, BTreeSet},
    io::{self, BufReader, Read, Seek},
    os::unix::fs::FileExt,
    path::Path,
};
use time::format_description::well_known::Rfc3339;
use uuid::Uuid;

const MAX_MANIFEST: u64 = 512 * 1024 * 1024;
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

#[derive(Serialize)]
struct ManagedReference {
    family: String,
    source_ref: String,
    representation: String,
    project_id: Option<String>,
    ticket_id: Option<String>,
}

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
        let fence_file = Directory::distinct_file(fence, &root)?;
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
        let capture_time = parse_time(&fence.captured_at)?;
        let manifest_file = root.regular("manifest.json")?;
        let manifest_len = manifest_file.file.metadata()?.len();
        if manifest_len > MAX_MANIFEST {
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
        let manifest: RawManifest =
            serde_json::from_reader(BufReader::new(input.take(manifest_len)))?;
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
        require_no_journals(&root)?;
        root.absent(c".backup-failed.json")?;

        // Swift snapshots normally keep the source identity in SQLite. A
        // packaging procedure can also supply the verified identity sidecar.
        let (identity_file, identity) = match root.regular("checklist-store.identity.json") {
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
        };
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
        verify_schema(db)?;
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

    pub(super) fn managed(
        &self,
        db: &Database<'_>,
        index: &Database<'_>,
        out: &Directory,
    ) -> Result<()> {
        let mut input = &self.manifest_file.file;
        let manifest_len = input.metadata()?.len();
        if manifest_len > MAX_MANIFEST {
            return Err(refusal("capture manifest exceeds its bound"));
        }
        self.manifest_file.check()?;
        input.rewind()?;
        inventory::stage(
            index,
            BufReader::new(input.take(manifest_len)),
            self.manifest.format,
        )?;
        self.manifest_file.check()?;
        let coverage = Coverage(index);
        verify_managed_coverage(db, &coverage)?;
        let managed = out.subdir(c"managed")?;
        index.execute(c"BEGIN")?;
        let mut inventory = index.query("INSERT INTO inventory(body) VALUES (?1)")?;
        let mut objects = index.query("SELECT item.descriptor,item.digest,item.size,
            item.path=(SELECT first.path FROM objects first WHERE first.digest=item.digest ORDER BY first.path LIMIT 1)
            FROM objects item ORDER BY item.path")?;
        let mut absences = index.query("SELECT authority,reason FROM absences ORDER BY id")?;
        let mut missing = index.query("INSERT OR IGNORE INTO missing_paths VALUES (?1)")?;
        while let Some(row) = absences.next()? {
            if matches!(row.text(1)?, "managed_file_loss" | "evidence_cleaned")
                && let Some(path) = capture_absent_path(db, row.text(0)?)?
            {
                missing.bind(1, &path)?;
                missing.run()?;
            }
        }
        while let Some(row) = objects.next()? {
            let object = object_row(&row)?;
            validate_object(&object, index)?;
            let descriptor = &object.descriptor;
            let path = &descriptor.relative_path;
            let mut authorities =
                index.query("SELECT authority FROM authorities WHERE path=?1 ORDER BY ordinal")?;
            authorities.bind(1, path)?;
            let source = format!("managed/{path}");
            let destination = (row.integer(3)? == 1)
                .then(|| managed.create(&c_name(&object.sha256)?))
                .transpose()?;
            let digest = if let Some(link) = &descriptor.link_target {
                let bytes = self.root.link(&source, link.as_bytes())?;
                copy_managed(bytes.as_slice(), destination.as_ref(), object.size)?
            } else {
                let input = self.root.regular(&source)?;
                let digest = copy_managed(&input.file, destination.as_ref(), object.size)?;
                input.check()?;
                digest
            };
            if digest != object.sha256 {
                let authority = authorities
                    .next()?
                    .ok_or_else(|| refusal("missing managed descriptor authority"))?;
                return Err(refusal(format!(
                    "managed content digest differs for reference {}",
                    serde_json::to_string(&reference(db, authority.text(0)?)?.source_ref)?
                )));
            }
            if let Some(destination) = destination {
                destination.sync_all()?;
            }
            let locator = format!("managed/{}", object.sha256);
            let bytes = object.size.to_string();
            while let Some(authority) = authorities.next()? {
                write_inventory(
                    &mut inventory,
                    &Captured {
                        source: reference(db, authority.text(0)?)?,
                        state: "captured",
                        source_locator: path,
                        kind: &descriptor.kind,
                        executable: descriptor.executable,
                        bytes: &bytes,
                        sha256: &object.sha256,
                        locator: &locator,
                    },
                )?;
            }
        }
        let mut absences = index.query("SELECT authority,reason FROM absences ORDER BY id")?;
        while let Some(row) = absences.next()? {
            let reason = row.text(1)?;
            write_inventory(
                &mut inventory,
                &Unavailable {
                    source: reference(db, row.text(0)?)?,
                    state: absence_state(reason)?,
                    reason: Some(reason),
                    locator: (),
                    bytes: (),
                    sha256: (),
                },
            )?;
        }
        let mut external = index.query("SELECT authority FROM external ORDER BY id")?;
        while let Some(row) = external.next()? {
            write_inventory(
                &mut inventory,
                &Unavailable {
                    source: reference(db, row.text(0)?)?,
                    state: "external_reference",
                    reason: None,
                    locator: (),
                    bytes: (),
                    sha256: (),
                },
            )?;
        }
        index.execute(c"COMMIT")?;
        managed.sync()
    }
}

#[derive(Serialize)]
struct Captured<'a> {
    source: ManagedReference,
    state: &'static str,
    source_locator: &'a str,
    kind: &'a str,
    executable: bool,
    bytes: &'a str,
    sha256: &'a str,
    locator: &'a str,
}

#[derive(Serialize)]
struct Unavailable<'a> {
    source: ManagedReference,
    state: &'static str,
    #[serde(skip_serializing_if = "Option::is_none")]
    reason: Option<&'a str>,
    locator: (),
    bytes: (),
    sha256: (),
}

fn write_inventory(insert: &mut Rows<'_>, value: &impl Serialize) -> Result<()> {
    insert.bind(1, &serde_jcs::to_string(value)?)?;
    insert.run()
}

fn copy_managed(
    input: impl Read,
    destination: Option<&std::fs::File>,
    size: u64,
) -> Result<String> {
    match destination {
        Some(file) => hash_stream(input, file, size),
        None => hash_stream(input, io::sink(), size),
    }
}

fn object_row(row: &super::sqlite::Row<'_>) -> Result<Object> {
    Ok(Object {
        descriptor: serde_json::from_str(row.text(0)?)?,
        sha256: row.text(1)?.into(),
        size: row.text(2)?.parse()?,
    })
}

fn verify_schema(db: &Database<'_>) -> Result<()> {
    let mut expected = BTreeMap::from([
        ("commands", ("table", "commands")),
        ("cursors", ("table", "cursors")),
        ("events", ("table", "events")),
        ("metadata", ("table", "metadata")),
        ("records", ("table", "records")),
        ("sqlite_sequence", ("table", "sqlite_sequence")),
        ("sqlite_autoindex_commands_1", ("index", "commands")),
        ("sqlite_autoindex_cursors_1", ("index", "cursors")),
        ("sqlite_autoindex_events_1", ("index", "events")),
        ("sqlite_autoindex_metadata_1", ("index", "metadata")),
        ("sqlite_autoindex_records_1", ("index", "records")),
        ("events_scope", ("index", "events")),
        ("records_scope", ("index", "records")),
        ("records_delivery_message", ("index", "records")),
        (
            "records_delivery_recipient_generation",
            ("index", "records"),
        ),
    ]);
    let mut rows = db.query("SELECT name,type,tbl_name FROM sqlite_schema")?;
    while let Some(row) = rows.next()? {
        if expected.remove(row.text(0)?) != Some((row.text(1)?, row.text(2)?)) {
            return Err(refusal("unexpected object in captured SQLite schema"));
        }
    }
    if !expected.is_empty() {
        return Err(refusal("captured SQLite schema is incomplete"));
    }
    // These layout checks establish the rowid and primary-index invariants
    // used by the streaming record walk.
    let mut layout = db.query("PRAGMA main.table_list('records')")?;
    let table = layout
        .next()?
        .ok_or_else(|| refusal("missing records table layout"))?;
    if table.integer(3)? != 5 || table.integer(4)? != 0 || table.integer(5)? != 0 {
        return Err(refusal("unsupported records table layout"));
    }
    let mut columns = db.query("PRAGMA main.table_xinfo('records')")?;
    for (name, kind, primary) in [
        ("id", "TEXT", 1),
        ("project_id", "TEXT", 0),
        ("type", "TEXT", 0),
        ("revision", "INTEGER", 0),
        ("data", "TEXT", 0),
    ] {
        let column = columns
            .next()?
            .ok_or_else(|| refusal("missing records table column"))?;
        if column.text(1)? != name
            || column.text(2)? != kind
            || column.integer(5)? != primary
            || column.integer(6)? != 0
        {
            return Err(refusal("unsupported records table column"));
        }
    }
    let mut index = db.query("PRAGMA main.index_xinfo('sqlite_autoindex_records_1')")?;
    let key = index
        .next()?
        .ok_or_else(|| refusal("missing records primary index"))?;
    if key.text(2)? != "id" || key.integer(3)? != 0 || key.text(4)? != "checklist_storage_v2" {
        return Err(refusal("unsupported records primary index"));
    }
    Ok(())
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

fn absence_state(reason: &str) -> Result<&'static str> {
    match reason {
        "captured_deleted" | "evidence_cleaned" | "original_cleaned" => Ok("cleaned"),
        "managed_file_loss"
        | "original_missing"
        | "unavailable"
        | "damaged"
        | "original_cleanup_pending"
        | "deletion_object_absent" => Ok("settled_missing"),
        "outside_store_root"
        | "output_not_recorded"
        | "rebuildable_source_build_cache"
        | "uncommitted_media_capture_staging_excluded"
        | "pending_not_materialized" => Ok("excluded"),
        _ => Err(refusal("unknown managed absence reason")),
    }
}

fn validate_object(object: &Object, index: &Database<'_>) -> Result<()> {
    let d = &object.descriptor;
    if !is_digest(&object.sha256)
        || d.expected_sha256
            .as_ref()
            .is_some_and(|sha| *sha != object.sha256)
        || d.expected_size.is_some_and(|n| n != object.size)
    {
        return Err(refusal("managed descriptor and content inventory disagree"));
    }
    match (d.kind.as_str(), &d.link_target) {
        ("file", None) => Ok(()),
        ("symlink", Some(_)) if !d.executable => validate_link(&d.relative_path, index),
        _ => Err(refusal("unexpected managed descriptor type")),
    }
}

fn validate_link(initial: &str, index: &Database<'_>) -> Result<()> {
    let base: Vec<_> = initial.split('/').take(4).collect();
    if !matches!(base.as_slice(), ["source-captures", _, _, "source"]) {
        return Err(refusal("captured links must stay within a source capture"));
    }
    let mut path = initial.to_owned();
    let mut visited = BTreeSet::new();
    for _ in 0..=32 {
        if !visited.insert(path.clone()) {
            return Err(refusal("captured link cycle"));
        }
        let mut item = index.query("SELECT descriptor,digest,size FROM objects WHERE path=?1")?;
        item.bind(1, &path)?;
        let Some(item) = item.next()? else {
            if exists(index, "SELECT 1 FROM missing_paths WHERE path=?1", &path)? {
                return Ok(());
            }
            return Err(refusal(
                "captured link target is not in the verified inventory",
            ));
        };
        let item = object_row(&item)?;
        if item.descriptor.kind == "file" {
            return Ok(());
        }
        let target = item
            .descriptor
            .link_target
            .as_deref()
            .ok_or_else(|| refusal("missing captured link text"))?;
        if target.is_empty()
            || target.starts_with('/')
            || target.contains('\0')
            || target.len() > 4096
            || target.len() as u64 != item.size
            || item.descriptor.expected_sha256.as_deref() != Some(&item.sha256)
            || sha256(target.as_bytes()) != item.sha256
        {
            return Err(refusal("unsafe captured link text"));
        }
        let mut components: Vec<_> = path.split('/').collect();
        components.pop();
        for component in target.split('/') {
            match component {
                "" | "." => {}
                ".." if components.len() > base.len() => {
                    components.pop();
                }
                ".." => return Err(refusal("captured link escapes its capture")),
                other => components.push(other),
            }
        }
        if components.len() <= base.len() || !components.starts_with(&base) {
            return Err(refusal("captured link escapes its capture"));
        }
        path = components.join("/");
        parts(&path)?;
    }
    Err(refusal("captured link chain exceeds 32 hops"))
}

pub(super) fn metadata(db: &Database<'_>, key: &str) -> Result<Option<String>> {
    let mut query = db.query("SELECT value FROM metadata WHERE key=?1")?;
    query.bind(1, key)?;
    query
        .next()?
        .map(|row| row.text(0).map(str::to_owned))
        .transpose()
}

fn record(db: &Database<'_>, id: &str, family: &str) -> Result<Option<(Option<String>, Value)>> {
    let mut query = db.query("SELECT project_id,data FROM records WHERE id=?1 AND type=?2")?;
    query.bind(1, id)?;
    query.bind(2, family)?;
    query
        .next()?
        .map(|row| -> Result<_> {
            Ok((
                row.maybe_text(0)?.map(str::to_owned),
                super::projection::parse(row.text(1)?)?,
            ))
        })
        .transpose()
}

/// Resolve opaque IDs, including IDs containing colons, against the same
/// snapshot. An authority suffix is data, never a filesystem locator.
fn resolve(db: &Database<'_>, authority: &str) -> Result<(ManagedReference, Value)> {
    let (family, tail) = authority
        .split_once(':')
        .ok_or_else(|| refusal("invalid managed authority"))?;
    if family == "metadata" {
        let (key, representation) = tail
            .rsplit_once(':')
            .ok_or_else(|| refusal("invalid historical catalog authority"))?;
        if key.starts_with("backup-historical-catalog:")
            && representation == "historical_catalog"
            && let Some(value) = metadata(db, key)?
        {
            return Ok((
                ManagedReference {
                    family: family.into(),
                    source_ref: key.into(),
                    representation: representation.into(),
                    project_id: None,
                    ticket_id: None,
                },
                super::projection::parse(&value)?,
            ));
        }
    } else if matches!(
        family,
        "attachment"
            | "project"
            | "source_capture"
            | "manifest"
            | "storage_job"
            | "source_execution"
    ) {
        let mut ends = tail.match_indices(':').map(|(i, _)| i).collect::<Vec<_>>();
        ends.push(tail.len());
        for end in ends.into_iter().rev() {
            let id = &tail[..end];
            let representation = tail.get(end + 1..).unwrap_or("");
            if let Some((project_id, data)) = record(db, id, family)? {
                let ticket_id = if data["cause"] == "media_round_delete" {
                    None
                } else {
                    data["task_id"].as_str().map(str::to_owned)
                };
                return Ok((
                    ManagedReference {
                        family: family.into(),
                        source_ref: id.into(),
                        representation: representation.into(),
                        project_id,
                        ticket_id,
                    },
                    data,
                ));
            }
        }
    }
    Err(refusal(
        "managed inventory authority has no recognized scoped source",
    ))
}

fn reference(db: &Database<'_>, authority: &str) -> Result<ManagedReference> {
    resolve(db, authority).map(|(reference, _)| reference)
}

fn capture_absent_path(db: &Database<'_>, authority: &str) -> Result<Option<String>> {
    let (reference, value) = resolve(db, authority)?;
    let capture = match reference.family.as_str() {
        "manifest" => &value["evidence"]["source_capture"],
        "source_capture" => &value,
        _ => return Ok(None),
    };
    let Some((id, file)) = reference.representation.split_once(':') else {
        return Ok(None);
    };
    let Some(base) = capture["snapshot_path"].as_str() else {
        return Ok(None);
    };
    let Some(index) = base
        .split('/')
        .collect::<Vec<_>>()
        .iter()
        .rposition(|part| *part == "source-captures")
    else {
        return Ok(None);
    };
    if capture["id"] != id
        || !capture["files"].as_array().is_some_and(|files| {
            files
                .iter()
                .any(|entry| entry["path"] == file && entry["kind"] == "file")
        })
    {
        return Ok(None);
    }
    let relative = base.split('/').skip(index).collect::<Vec<_>>().join("/") + "/" + file;
    parts(&relative)?;
    Ok(Some(relative))
}

/// The sealed Swift inventory supplies settlement and relocation evidence.
/// Check that it also covers the mandatory representations in the SQL rows.
struct Coverage<'a>(&'a Database<'a>);

fn exists(db: &Database<'_>, sql: &str, key: &str) -> Result<bool> {
    let mut query = db.query(sql)?;
    query.bind(1, key)?;
    Ok(query.next()?.is_some())
}

impl Coverage<'_> {
    fn absence(&self, authority: &str) -> Result<Option<String>> {
        let mut row = self
            .0
            .query("SELECT reason FROM absences WHERE authority=?1 LIMIT 1")?;
        row.bind(1, authority)?;
        row.next()?.map(|row| Ok(row.text(0)?.into())).transpose()
    }

    fn require(
        &self,
        authority: &str,
        path: &str,
        facts: &Value,
        exclusions: &[&str],
    ) -> Result<()> {
        let mut found = self.0.query("SELECT o.descriptor,o.digest,o.size FROM present p JOIN objects o ON o.path=p.path WHERE p.authority=?1")?;
        found.bind(1, authority)?;
        if let Some(row) = found.next()? {
            let found = object_row(&row)?;
            let descriptor = &found.descriptor;
            let known_path = !path.starts_with('/');
            if (known_path && descriptor.relative_path != path)
                || facts["sha256"]
                    .as_str()
                    .is_some_and(|hash| hash != found.sha256)
                || facts["size"]
                    .as_u64()
                    .is_some_and(|size| size != found.size)
                || facts["kind"]
                    .as_str()
                    .is_some_and(|kind| kind != descriptor.kind)
                || facts["target"]
                    .as_str()
                    .is_some_and(|target| descriptor.link_target.as_deref() != Some(target))
            {
                return Err(refusal(
                    "managed representation disagrees with its SQLite reference",
                ));
            }
        } else if !self
            .absence(authority)?
            .as_deref()
            .is_some_and(|reason| exclusions.contains(&reason))
        {
            return Err(refusal(
                "required managed representation lacks capture or settlement evidence",
            ));
        }
        Ok(())
    }

    fn source_capture(&self, authority: &str, capture: &Value) -> Result<()> {
        let id = req_text(capture, "id")?;
        let path = req_text(capture, "snapshot_path")?;
        let Some(files) = capture["files"].as_array() else {
            return Err(refusal("missing source capture files"));
        };
        let outside = self.absence(authority)?.as_deref() == Some("outside_store_root")
            && path.starts_with('/');
        for file in files {
            let name = req_text(file, "path")?;
            if parts(name)?.is_empty() {
                return Err(refusal("empty captured path"));
            }
            let reference = format!("{authority}:{id}:{name}");
            if file["kind"] == "deleted" {
                if self.absence(&reference)?.as_deref() != Some("captured_deleted") {
                    return Err(refusal(
                        "deleted source file lacks its captured disposition",
                    ));
                }
            } else if !outside {
                self.require(
                    &reference,
                    &format!("{path}/{name}"),
                    file,
                    &["managed_file_loss", "evidence_cleaned"],
                )?;
            }
        }
        Ok(())
    }
}

fn verify_managed_coverage(db: &Database<'_>, coverage: &Coverage<'_>) -> Result<()> {
    let mut rows = db.query("SELECT type,id,data FROM records
        INDEXED BY sqlite_autoindex_records_1 WHERE type IN ('attachment','project','source_execution','source_capture','manifest') ORDER BY id")?;
    while let Some(row) = rows.next()? {
        let family = row.text(0)?;
        let id = row.text(1)?;
        let data = super::projection::parse(row.text(2)?)?;
        let authority = format!("{family}:{id}");
        let check = match family {
            "attachment" => check_attachment(coverage, &authority, &data),
            "project" if data.get("icon_path").is_some() || data.get("icon_asset").is_some() => {
                coverage.require(
                    &format!("{authority}:icon"),
                    req_text(&data, "icon_path")?,
                    &data["icon_asset"],
                    &["outside_store_root", "managed_file_loss"],
                )
            }
            "source_execution" if data.get("output_path").is_some() => coverage.require(
                &format!("{authority}:output"),
                req_text(&data, "output_path")?,
                &json!({"sha256":data["output_sha256"]}),
                &["outside_store_root", "managed_file_loss"],
            ),
            "source_capture" => coverage.source_capture(&authority, &data),
            "manifest" if data["evidence"].get("source_capture").is_some() => {
                coverage.source_capture(&authority, &data["evidence"]["source_capture"])
            }
            _ => Ok(()),
        };
        check.map_err(|error| super::scoped(family, id, &super::public_error(error.as_ref())))?;
    }
    Ok(())
}

fn check_attachment(coverage: &Coverage<'_>, authority: &str, data: &Value) -> Result<()> {
    match data["mode"].as_str() {
        Some("external_reference")
            if exists(
                coverage.0,
                "SELECT 1 FROM external WHERE authority=?1",
                authority,
            )? =>
        {
            return Ok(());
        }
        Some("managed") => (),
        _ => {
            return Err(refusal(
                "attachment has no recognized captured representation",
            ));
        }
    }
    let original = format!("{authority}:original");
    let availability = req_text(data, "availability")?;
    if availability == "available"
        || exists(
            coverage.0,
            "SELECT 1 FROM present WHERE authority=?1",
            &original,
        )?
    {
        let path = req_text(data, "path")?;
        let allowed_absences = if path.starts_with('/') {
            &[
                "outside_store_root",
                "managed_file_loss",
                "evidence_cleaned",
            ][..]
        } else {
            &["managed_file_loss", "evidence_cleaned"][..]
        };
        coverage.require(
            &original,
            path,
            &json!({"sha256":data["sha256"],"size":data["size"]}),
            allowed_absences,
        )?;
    } else if coverage.absence(authority)?.as_deref() != Some(availability) {
        return Err(refusal("attachment absence lacks its captured disposition"));
    }
    if data.get("preview_path").is_some() {
        coverage.require(
            &format!("{authority}:preview"),
            req_text(data, "preview_path")?,
            &Value::Null,
            &[
                "outside_store_root",
                "managed_file_loss",
                "evidence_cleaned",
            ],
        )?;
    }
    Ok(())
}

fn req_text<'a>(data: &'a Value, key: &str) -> Result<&'a str> {
    data[key]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| refusal(format!("missing managed {key}")))
}
