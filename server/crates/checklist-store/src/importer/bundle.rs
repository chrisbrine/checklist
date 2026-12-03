use super::{Digest, Error, Result, digest, digest_text, files::Root, hex};
use ring::digest::{Context, SHA256};
use serde::{Deserialize, Serialize};
use serde_json::{Value, value::RawValue};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs::File,
    io::{BufRead, BufReader, Read},
    path::Path,
};
use time::{OffsetDateTime, format_description::well_known::Rfc3339};
use uuid::Uuid;

const MAX_MANIFEST: u64 = 128 * 1024 * 1024;
const MAX_LINE: usize = 16 * 1024 * 1024;
const EMPTY_DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawManifest {
    format: String,
    version: u32,
    schema_version: i64,
    source_fingerprint: String,
    source_snapshot_id: String,
    source_fence_id: Uuid,
    source_incarnation: Uuid,
    captured_at: String,
    exporter_build: String,
    event_head: String,
    sqlite_event_high_water: String,
    families: Box<RawValue>,
    files: Box<RawValue>,
    managed_inventory: Box<RawValue>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Family {
    pub table: String,
    pub label: String,
    pub counts: BTreeMap<String, i64>,
    sha256: String,
    pub path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Blob {
    pub path: String,
    bytes: String,
    sha256: String,
    pub record_count: i64,
}

impl Blob {
    pub(super) fn bytes(&self) -> Result<i64> {
        decimal(&self.bytes).and_then(nonnegative)
    }

    pub(super) fn digest(&self) -> Result<Digest> {
        digest_text(&self.sha256)
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct SourceRef {
    pub family: String,
    pub source_ref: String,
    pub representation: String,
    pub project_id: Option<String>,
    pub ticket_id: Option<String>,
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Managed {
    pub source: SourceRef,
    pub state: String,
    pub locator: Option<String>,
    pub bytes: Option<String>,
    pub sha256: Option<String>,
    pub source_locator: Option<String>,
    pub kind: Option<String>,
    pub executable: Option<bool>,
    pub reason: Option<String>,
}

pub(super) struct Bundle {
    pub root: Root,
    pub manifest: Digest,
    pub snapshot: Digest,
    pub fingerprint: Digest,
    pub fence: Uuid,
    pub incarnation: Uuid,
    pub captured_at: OffsetDateTime,
    pub event_head: i64,
    pub high_water: i64,
    pub families: Vec<Family>,
    pub files: BTreeMap<String, Blob>,
    pub managed: Vec<Managed>,
    pub manifest_bytes: i64,
}

impl Bundle {
    pub(super) fn open(path: &Path, expected: Digest) -> Result<Self> {
        let root = Root::open(path)?;
        let mut bytes = Vec::new();
        root.file("manifest.json")?
            .take(MAX_MANIFEST + 1)
            .read_to_end(&mut bytes)?;
        if bytes.len() as u64 > MAX_MANIFEST || digest(&bytes) != expected {
            return Err(Error::Conflict("manifest digest"));
        }
        let raw: RawManifest = super::parse(&bytes)?;
        let captured_at = timestamp(&raw.captured_at)?;
        let snapshot = digest_text(&raw.source_snapshot_id)?;
        let event_head = decimal(&raw.event_head).and_then(nonnegative)?;
        let high_water = decimal(&raw.sqlite_event_high_water).and_then(nonnegative)?;
        let fingerprint = digest_text(&raw.source_fingerprint)?;
        if raw.format != "checklist-move"
            || raw.version != 1
            || raw.schema_version != 6
            || raw.source_fence_id.is_nil()
            || raw.source_incarnation.is_nil()
            || raw.exporter_build.is_empty()
            || raw.exporter_build.len() > 128
            || !raw
                .exporter_build
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
            || snapshot != raw.seal()
        {
            return Err(Error::Invalid("manifest envelope or source snapshot seal"));
        }
        let mut files = BTreeMap::new();
        for blob in super::parse::<Vec<Blob>>(raw.files.get().as_bytes())? {
            if blob.record_count < 0 || blob.bytes()? < blob.record_count {
                return Err(Error::Invalid("file counts"));
            }
            blob.digest()?;
            if files.insert(blob.path.clone(), blob).is_some() {
                return Err(Error::Invalid("duplicate file descriptor"));
            }
        }
        let families = super::parse(raw.families.get().as_bytes())?;
        let managed = super::parse(raw.managed_inventory.get().as_bytes())?;
        let bundle = Self {
            root,
            manifest: expected,
            snapshot,
            fingerprint,
            fence: raw.source_fence_id,
            incarnation: raw.source_incarnation,
            captured_at,
            event_head,
            high_water,
            families,
            files,
            managed,
            manifest_bytes: bytes.len() as i64,
        };
        bundle.check_inventory()?;
        Ok(bundle)
    }

    fn check_inventory(&self) -> Result<()> {
        let registered: BTreeSet<_> = include_str!("families.txt").split_whitespace().collect();
        let mut remaining = registered.clone();
        let mut families = BTreeSet::new();
        let mut named_files = BTreeSet::new();
        for family in &self.families {
            if !families.insert((family.table.as_str(), family.label.as_str())) {
                return Err(Error::Invalid("duplicate family"));
            }
            match (family.table.as_str(), family.label.as_str()) {
                ("records", label) if remaining.remove(label) => {}
                ("commands", label) if disposition(label) && label != "excluded" => {}
                ("metadata", label)
                    if include_str!("metadata.txt")
                        .split_whitespace()
                        .any(|name| name == label) => {}
                ("events" | "sqlite_sequence", "events") | ("cursors", "excluded") => {}
                _ => return Err(Error::Invalid("unknown family")),
            }
            for (state, count) in &family.counts {
                if !disposition(state) || *count <= 0 {
                    return Err(Error::Invalid("family disposition/count"));
                }
            }
            let count = family.count()?;
            if let Some(path) = &family.path {
                let expected = format!(
                    "records/{}--{}.ndjson",
                    family.table,
                    family.label.trim_end_matches(':')
                );
                let blob = self
                    .files
                    .get(path)
                    .ok_or(Error::Invalid("missing family file"))?;
                if path != &expected
                    || family.table == "cursors"
                    || blob.record_count != count
                    || count == 0
                    || blob.sha256 != family.sha256
                    || !named_files.insert(path.as_str())
                {
                    return Err(Error::Invalid("family/file mismatch"));
                }
            } else if (family.table == "events" && self.event_head != 0)
                || (family.table == "sqlite_sequence" && self.high_water != 0)
                || (count != 0 && family.table != "cursors")
                || (family.table == "cursors" && family.counts.keys().any(|key| key != "excluded"))
                || family.sha256 != EMPTY_DIGEST
            {
                return Err(Error::Invalid("nonempty family without a stream"));
            }
        }
        if !remaining.is_empty()
            || !families.contains(&("events", "events"))
            || !families.contains(&("sqlite_sequence", "events"))
            || !families.contains(&("cursors", "excluded"))
        {
            return Err(Error::Invalid("incomplete family inventory"));
        }
        let mut seen_refs = BTreeSet::new();
        for item in &self.managed {
            let source = &item.source;
            if source.family.is_empty()
                || source.source_ref.is_empty()
                || (source.ticket_id.is_some() && source.project_id.is_none())
                || !seen_refs.insert((
                    &source.family,
                    &source.source_ref,
                    &source.representation,
                    &source.project_id,
                    &source.ticket_id,
                ))
            {
                return Err(Error::Invalid("invalid or duplicate managed reference"));
            }
            match item.state.as_str() {
                "captured" => {
                    let path = item
                        .locator
                        .as_deref()
                        .ok_or(Error::Invalid("managed locator"))?;
                    let blob = self
                        .files
                        .get(path)
                        .ok_or(Error::Invalid("missing managed file"))?;
                    if source.representation.is_empty()
                        || path != format!("managed/{}", blob.sha256)
                        || blob.record_count != 0
                        || item.bytes.as_deref() != Some(blob.bytes.as_str())
                        || item.sha256.as_deref() != Some(blob.sha256.as_str())
                        || !matches!(item.kind.as_deref(), Some("file" | "symlink"))
                        || item.executable.is_none()
                        || item.reason.is_some()
                        || !item.source_locator.as_deref().is_some_and(relpath)
                    {
                        return Err(Error::Invalid("managed reference/file mismatch"));
                    }
                    named_files.insert(path);
                }
                "cleaned" | "settled_missing" | "excluded" | "external_reference" => {
                    if item.locator.is_some()
                        || item.bytes.is_some()
                        || item.sha256.is_some()
                        || item.kind.is_some()
                        || item.source_locator.is_some()
                        || item.executable.is_some()
                        || (item.state == "external_reference") != item.reason.is_none()
                    {
                        return Err(Error::Invalid("unavailable reference contains a locator"));
                    }
                }
                _ => return Err(Error::Invalid("managed state")),
            }
        }
        if named_files.len() != self.files.len() {
            return Err(Error::Invalid("unreferenced bundle file"));
        }
        Ok(())
    }
}

impl RawManifest {
    fn seal(&self) -> Digest {
        // The exporter emits these six keys in this order with no whitespace.
        // Embed their exact sealed JSON instead of reserializing large inventories.
        let mut hash = Context::new(&SHA256);
        hash.update(b"{\"families\":");
        hash.update(self.families.get().as_bytes());
        hash.update(b",\"files\":");
        hash.update(self.files.get().as_bytes());
        hash.update(b",\"managed_inventory\":");
        hash.update(self.managed_inventory.get().as_bytes());
        hash.update(format!(
            ",\"source_fence_id\":\"{}\",\"source_fingerprint\":\"{}\",\"source_incarnation\":\"{}\"}}",
            self.source_fence_id, self.source_fingerprint, self.source_incarnation,
        ).as_bytes());
        super::finish(hash)
    }
}

impl Family {
    pub(super) fn count(&self) -> Result<i64> {
        self.counts.values().try_fold(0i64, |sum, n| {
            sum.checked_add(*n)
                .ok_or(Error::Invalid("family count overflow"))
        })
    }
}

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Line {
    pub key: Vec<Value>,
    pub revision: Value,
    pub disposition: String,
    pub source_ordinal: Value,
    pub source_epic_payload: Value,
    pub body: Value,
}

pub(super) enum Order {
    Text(Vec<String>),
    Event(i64),
}

impl Line {
    pub(super) fn read(family: &Family, raw: &[u8]) -> Result<Self> {
        let line: Self = super::parse(raw)?;
        line.order(family)?;
        if !line.body.is_object()
            || raw.last() != Some(&b'\n')
            || !super::canonical(&line)?.eq(&raw[..raw.len() - 1])
            || !family.counts.contains_key(&line.disposition)
        {
            return Err(Error::Invalid("noncanonical family line or disposition"));
        }
        match family.table.as_str() {
            "records" => {
                let data = &line.body["data"];
                if !data.is_object()
                    || data["id"] != line.key[0]
                    || data["revision"] != line.revision
                    || integer(&line.revision)? <= 0
                    || data["project_id"] != line.body["project_id"]
                {
                    return Err(Error::Invalid("record identity or revision"));
                }
                let ordered = matches!(
                    family.label.as_str(),
                    "project"
                        | "status"
                        | "tag"
                        | "group"
                        | "task"
                        | "message"
                        | "request"
                        | "delivery"
                ) || (family.label == "storage_job"
                    && data["cause"] == "media_round_delete");
                if ordered == line.source_ordinal.is_null() {
                    return Err(Error::Invalid("source ordinal policy"));
                }
                line.ordinal()?;
            }
            "commands" => {
                if line.disposition != family.label
                    || Uuid::parse_str(text_key(&line.key[1])?).is_err()
                    || !line.body["result"].is_object()
                {
                    return Err(Error::Invalid("legacy command envelope"));
                }
                digest_text(text_key(&line.body["legacy_digest"])?)?;
            }
            "metadata" => {
                let name = text_key(&line.key[0])?;
                if family.label.ends_with(':') {
                    if name.strip_prefix(&family.label).is_none_or(str::is_empty) {
                        return Err(Error::Invalid("metadata key is in the wrong family"));
                    }
                } else if name != family.label {
                    return Err(Error::Invalid("metadata key is in the wrong family"));
                }
                if !line
                    .body
                    .as_object()
                    .is_some_and(|body| body.contains_key("value"))
                    || (line.disposition == "excluded" && !line.body["value"].is_null())
                {
                    return Err(Error::Invalid("excluded metadata contains data"));
                }
            }
            "events" => {
                if integer(&line.key[0])? <= 0
                    || !timestamp(text_key(&line.body["occurred_at"])?)?
                        .offset()
                        .is_utc()
                {
                    return Err(Error::Invalid("event sequence or UTC time"));
                }
                text_key(&line.body["actor"])?;
                text_key(&line.body["kind"])?;
            }
            "sqlite_sequence" => {
                if line.key[0] != "events" || decimal(text_key(&line.body["seq"])?)? < 0 {
                    return Err(Error::Invalid("event allocation sequence"));
                }
            }
            _ => return Err(Error::Invalid("unexpected row family")),
        }
        if !matches!(family.table.as_str(), "records" | "events")
            && !line.source_epic_payload.is_null()
        {
            return Err(Error::Invalid("unexpected Epic payload proof"));
        }
        if matches!(family.table.as_str(), "records" | "events")
            && !matches!(
                line.source_epic_payload.as_str(),
                Some("valid" | "invalid_payload" | "payload_too_large")
            )
        {
            return Err(Error::Invalid("missing Epic payload proof"));
        }
        if family.table != "records" && (!line.source_ordinal.is_null() || !line.revision.is_null())
        {
            return Err(Error::Invalid("unexpected row order or revision"));
        }
        Ok(line)
    }

    pub(super) fn order(&self, family: &Family) -> Result<Order> {
        if self.key.len()
            != if matches!(family.table.as_str(), "commands" | "events") {
                2
            } else {
                1
            }
        {
            return Err(Error::Invalid("row key length"));
        }
        if family.table == "events" {
            text_key(&self.key[1])?;
            return Ok(Order::Event(integer(&self.key[0])?));
        }
        self.key
            .iter()
            .map(|key| Ok(text_key(key)?.to_owned()))
            .collect::<Result<Vec<_>>>()
            .map(Order::Text)
    }

    pub(super) fn ordinal(&self) -> Result<Option<i64>> {
        if self.source_ordinal.is_null() {
            return Ok(None);
        }
        decimal(text_key(&self.source_ordinal)?).map(Some)
    }

    pub(super) fn identity(&self, family: &Family) -> Result<Vec<u8>> {
        super::canonical(&(&family.table, &self.key))
    }
}

impl Order {
    pub(super) fn precedes(&self, next: &Self) -> bool {
        match (self, next) {
            (Self::Text(a), Self::Text(b)) => a < b,
            (Self::Event(a), Self::Event(b)) => a < b,
            _ => false,
        }
    }
}

pub(super) fn next(input: &mut BufReader<File>, line: &mut Vec<u8>) -> Result<bool> {
    line.clear();
    let read = input.take((MAX_LINE + 1) as u64).read_until(b'\n', line)?;
    if read > MAX_LINE {
        return Err(Error::Invalid("family line exceeds the import limit"));
    }
    Ok(read != 0)
}

pub(super) fn verify_file(file: &mut File, blob: &Blob) -> Result<()> {
    let size = blob.bytes()? as u64;
    if file.metadata()?.len() != size {
        return Err(Error::Conflict("managed source bytes"));
    }
    let mut hash = Context::new(&SHA256);
    let mut input = file.take(size + 1);
    let mut buffer = vec![0; 128 * 1024];
    loop {
        let read = input.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    if input.limit() != 1 || super::finish(hash) != blob.digest()? {
        return Err(Error::Conflict("managed source bytes"));
    }
    Ok(())
}

fn relpath(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..")
}

fn disposition(state: &str) -> bool {
    matches!(
        state,
        "retained" | "redacted" | "excluded" | "tombstoned" | "status_only"
    )
}

pub(super) fn text_key(value: &Value) -> Result<&str> {
    value
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or(Error::Invalid("required text"))
}

pub(super) fn decimal(text: &str) -> Result<i64> {
    let number: i64 = text
        .parse()
        .map_err(|_| Error::Invalid("decimal integer"))?;
    if number.to_string() != text {
        return Err(Error::Invalid("noncanonical decimal integer"));
    }
    Ok(number)
}

pub(super) fn integer(value: &Value) -> Result<i64> {
    value.as_i64().map_or_else(|| decimal(text_key(value)?), Ok)
}

fn nonnegative(value: i64) -> Result<i64> {
    if value >= 0 {
        Ok(value)
    } else {
        Err(Error::Invalid("negative count"))
    }
}

pub(super) fn timestamp(text: &str) -> Result<OffsetDateTime> {
    OffsetDateTime::parse(text, &Rfc3339).map_err(|_| Error::Invalid("invalid timestamp"))
}

/// Identity of a verified staged managed blob, separate from its source path.
pub(super) fn blob_key(target: Uuid, manifest: Digest, object: Digest) -> String {
    format!(
        "system/imports/{target}/{}/{}",
        hex(&manifest),
        hex(&object)
    )
}
