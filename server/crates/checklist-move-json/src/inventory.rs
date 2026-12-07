//! Sealed bundle descriptors read by both offline move operators.

use super::Result;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

pub const RECORD_FAMILIES: &str = include_str!("families.txt");
// The source format already limits materialized paths to 500,000.
// A small, fixed registry supplies the remaining record streams.
pub const MAX_FILES: usize = 500_256;

/// Encode the exact label under a registered table name.
pub fn stream_file(table: &str, label: &str) -> String {
    let mut name = String::with_capacity(label.len());
    for byte in label.bytes() {
        match byte {
            b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' => name.push(char::from(byte)),
            _ => write!(name, "~{byte:02x}").expect("writing to a string is infallible"),
        }
    }
    format!("{table}--{name}.ndjson")
}

pub fn stream_path(table: &str, label: &str) -> String {
    format!("records/{}", stream_file(table, label))
}

/// Earlier version 1 bundles omitted trailing namespace colons.
pub fn historical_stream_path(table: &str, label: &str) -> String {
    format!("records/{table}--{}.ndjson", label.trim_end_matches(':'))
}

pub fn metadata_path<'a>(families: &'a [Family], label: &str) -> std::borrow::Cow<'a, str> {
    families
        .iter()
        .find(|family| family.table == "metadata" && family.label == label)
        .and_then(|family| family.path.as_deref())
        .map_or_else(
            || stream_path("metadata", label).into(),
            std::borrow::Cow::Borrowed,
        )
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Family {
    pub table: String,
    pub label: String,
    pub counts: BTreeMap<String, i64>,
    sha256: String,
    pub path: Option<String>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Blob {
    pub path: String,
    bytes: String,
    sha256: String,
    pub record_count: i64,
}

impl Blob {
    pub fn validate(&self) -> Result<()> {
        if self.record_count < 0 || self.bytes()? < self.record_count {
            return Err("file counts");
        }
        self.digest()?;
        Ok(())
    }

    pub fn check_stream(&self, path: &str) -> Result<()> {
        if self.path != path {
            return Err("inventory stream path");
        }
        self.validate()
    }

    pub fn bytes(&self) -> Result<i64> {
        let bytes = super::frame::decimal(&self.bytes)?;
        (bytes >= 0)
            .then_some(bytes)
            .ok_or("negative manifest count")
    }

    pub fn digest(&self) -> Result<[u8; 32]> {
        digest_text(&self.sha256)
    }
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct SourceRef {
    pub family: String,
    pub source_ref: String,
    pub representation: String,
    pub project_id: Option<String>,
    pub ticket_id: Option<String>,
}

#[derive(Clone, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct Managed {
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

impl Family {
    pub fn count(&self) -> Result<i64> {
        self.counts.values().try_fold(0i64, |sum, n| {
            sum.checked_add(*n).ok_or("family count overflow")
        })
    }
}

const EMPTY_DIGEST: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

impl Managed {
    pub fn staging_only(&self) -> bool {
        self.source.family == "metadata"
            || (self.source.family == "storage_job"
                && matches!(
                    self.source.representation.as_str(),
                    "pending_deletion"
                        | "stage:original"
                        | "stage:preview"
                        | "final:preview"
                        | "uncommitted_recovery:original"
                        | "uncommitted_recovery:preview"
                ))
    }
}

pub struct Inventory<'a> {
    pub families: &'a [Family],
    pub files: &'a BTreeMap<String, Blob>,
    pub event_head: i64,
    pub high_water: i64,
}

impl Inventory<'_> {
    pub fn validate<E: From<&'static str>>(
        &self,
        rows: impl IntoIterator<Item = std::result::Result<Managed, E>>,
        ordered: bool,
    ) -> std::result::Result<super::budget::ManagedCharge, E> {
        let mut named_files = BTreeSet::new();
        self.check_families(&mut named_files)?;
        let mut identities = ManagedOrder::new(ordered);
        let mut charge = super::budget::ManagedCharge::default();
        for item in rows {
            let item = item?;
            identities.check(&item)?;
            named_files.extend(self.managed_path(&item)?);
            charge.add(&item)?;
        }
        if named_files.len() != self.files.len() {
            return Err("unreferenced bundle file".into());
        }
        Ok(charge)
    }

    fn check_families<'a>(&'a self, named_files: &mut BTreeSet<&'a str>) -> Result<()> {
        let registered: BTreeSet<_> = RECORD_FAMILIES.split_whitespace().collect();
        let mut remaining = registered.clone();
        let mut families = BTreeSet::new();
        for family in self.families {
            families
                .insert((family.table.as_str(), family.label.as_str()))
                .then_some(())
                .ok_or("duplicate family")?;
            self.check_family(family, &mut remaining, named_files)?;
        }
        if !remaining.is_empty()
            || !families.contains(&("events", "events"))
            || !families.contains(&("sqlite_sequence", "events"))
            || !families.contains(&("cursors", "excluded"))
        {
            return Err("incomplete family inventory");
        }
        Ok(())
    }

    fn check_family<'a>(
        &self,
        family: &'a Family,
        remaining: &mut BTreeSet<&str>,
        named_files: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        match (family.table.as_str(), family.label.as_str()) {
            ("records", label) if remaining.remove(label) => {}
            ("commands", label) if disposition(label) && label != "excluded" => {}
            ("metadata", label)
                if include_str!("metadata.txt")
                    .split_whitespace()
                    .any(|name| name == label) => {}
            ("events" | "sqlite_sequence", "events") | ("cursors", "excluded") => {}
            _ => return Err("unknown family"),
        }
        if family
            .counts
            .iter()
            .any(|(state, count)| !disposition(state) || *count <= 0)
        {
            return Err("family disposition/count");
        }
        let count = family.count()?;
        if let Some(path) = &family.path {
            self.check_family_file(family, path, count, named_files)?;
        } else if (family.table == "events" && self.event_head != 0)
            || (family.table == "sqlite_sequence" && self.high_water != 0)
            || (count != 0 && family.table != "cursors")
            || (family.table == "cursors" && family.counts.keys().any(|key| key != "excluded"))
            || family.sha256 != EMPTY_DIGEST
        {
            return Err("nonempty family without a stream");
        }
        Ok(())
    }

    fn check_family_file<'a>(
        &self,
        family: &Family,
        path: &'a str,
        count: i64,
        named_files: &mut BTreeSet<&'a str>,
    ) -> Result<()> {
        let expected = stream_path(&family.table, &family.label);
        let historical = historical_stream_path(&family.table, &family.label);
        let blob = self.files.get(path).ok_or("missing family file")?;
        if (path != expected && path != historical)
            || family.table == "cursors"
            || blob.record_count != count
            || count == 0
            || blob.sha256 != family.sha256
            || !named_files.insert(path)
        {
            return Err("family/file mismatch");
        }
        Ok(())
    }

    fn managed_path(&self, item: &Managed) -> Result<Option<&str>> {
        match item.state.as_str() {
            "captured" => self.check_captured(item).map(Some),
            "cleaned" | "settled_missing" | "excluded" | "external_reference" => {
                check_unavailable(item).map(|()| None)
            }
            _ => Err("managed state"),
        }
    }

    fn check_captured(&self, item: &Managed) -> Result<&str> {
        let path = item.locator.as_deref().ok_or("managed locator")?;
        let (name, blob) = self
            .files
            .get_key_value(path)
            .ok_or("missing managed file")?;
        if item.source.representation.is_empty()
            || path != format!("managed/{}", blob.sha256)
            || blob.record_count != 0
            || item.bytes.as_deref() != Some(blob.bytes.as_str())
            || item.sha256.as_deref() != Some(blob.sha256.as_str())
            || !matches!(item.kind.as_deref(), Some("file" | "symlink"))
            || item.executable.is_none()
            || item.reason.is_some()
            || !item.source_locator.as_deref().is_some_and(relpath)
        {
            return Err("managed reference/file mismatch");
        }
        Ok(name)
    }
}

enum ManagedOrder {
    Sorted(Option<String>),
    Historical(BTreeSet<String>),
}

impl ManagedOrder {
    fn new(ordered: bool) -> Self {
        if ordered {
            Self::Sorted(None)
        } else {
            Self::Historical(BTreeSet::new())
        }
    }

    fn check(&mut self, item: &Managed) -> Result<()> {
        let key = managed_key(&item.source, item.source_locator.as_deref())?;
        let unique = match self {
            Self::Sorted(previous) => {
                let ordered = previous.as_ref().is_none_or(|previous| previous < &key);
                *previous = Some(key);
                ordered
            }
            Self::Historical(keys) => keys.insert(key),
        };
        unique
            .then_some(())
            .ok_or("invalid, duplicate or unordered managed reference")
    }
}

pub fn managed_key(source: &SourceRef, locator: Option<&str>) -> Result<String> {
    let (project, ticket) = (source.project_id.as_deref(), source.ticket_id.as_deref());
    if source.family.is_empty()
        || source.source_ref.is_empty()
        || !managed_text(source)
        || ticket.is_some() && project.is_none()
    {
        return Err("invalid or duplicate managed reference");
    }
    let deletion_path = match (source.family.as_str(), source.representation.as_str()) {
        ("storage_job", "pending_deletion") => locator,
        _ => None,
    };
    serde_json::to_string(&(
        &source.family,
        &source.source_ref,
        &source.representation,
        project,
        ticket,
        deletion_path,
    ))
    .map_err(|_| "managed reference identity")
}

fn managed_text(source: &SourceRef) -> bool {
    [&source.family, &source.source_ref, &source.representation]
        .into_iter()
        .chain(source.project_id.iter())
        .chain(source.ticket_id.iter())
        .all(|text| !text.contains('\0'))
}

fn check_unavailable(item: &Managed) -> Result<()> {
    if item.locator.is_some()
        || item.bytes.is_some()
        || item.sha256.is_some()
        || item.kind.is_some()
        || item.source_locator.is_some()
        || item.executable.is_some()
        || (item.state == "external_reference") != item.reason.is_none()
    {
        return Err("unavailable reference contains a locator");
    }
    Ok(())
}

fn disposition(state: &str) -> bool {
    matches!(
        state,
        "retained" | "redacted" | "excluded" | "tombstoned" | "status_only"
    )
}

fn relpath(path: &str) -> bool {
    !path.contains(['\\', '\0'])
        && path
            .split('/')
            .all(|s| !s.is_empty() && s != "." && s != "..")
}

pub fn digest_text(input: &str) -> Result<[u8; 32]> {
    let mut bytes = [0; 32];
    let mut pairs = input.as_bytes().chunks_exact(2);
    if pairs.len() != bytes.len() || !pairs.remainder().is_empty() {
        return Err("SHA-256");
    }
    for (value, pair) in bytes.iter_mut().zip(&mut pairs) {
        let digit = |b| match b {
            b'0'..=b'9' => Ok(b - b'0'),
            b'a'..=b'f' => Ok(b - b'a' + 10),
            _ => Err("SHA-256"),
        };
        *value = digit(pair[0])? * 16 + digit(pair[1])?;
    }
    Ok(bytes)
}
