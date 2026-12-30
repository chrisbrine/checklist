//! The two JSONL formats consumed by recorded_stage_hold in retire_old_bundles.py.
use super::super::{scratch_stage, trash_stage};
use anyhow::{Context, Result, ensure};
use serde_json::Value;
use std::path::{Path, PathBuf};
use time::{OffsetDateTime, UtcOffset, format_description::well_known::Rfc3339};

pub(super) type Parent = (u64, u64, f64);
pub(super) type Identity = (u64, u64, u32, Option<f64>);

// Settlement keys and prepared receipt destinations compare exact JSON strings.
// Path equality would merge different spellings (e.g. /a/./b and /a/b).
#[derive(PartialEq)]
pub(super) struct Source {
    pub path: String,
    pub identity: Identity,
    pub parent: Option<Parent>,
}

pub(super) struct Intent {
    pub source: Source,
    pub stage: Option<PathBuf>,
    destination: Option<(String, Option<Parent>)>,
}

fn absolute(value: &Value) -> Result<&str> {
    let raw = value.as_str().context("missing recovery path")?;
    let path = Path::new(raw);
    ensure!(
        path.is_absolute() && !raw.contains('\0'),
        "invalid recovery path"
    );
    Ok(raw)
}

fn parent(value: &Value) -> Result<Option<Parent>> {
    let id: Option<Parent> = serde_json::from_value(value.clone())?;
    ensure!(
        id.is_none_or(|(_, _, birth)| birth > 0.0),
        "invalid parent birth"
    );
    Ok(id)
}

fn destination(row: &Value) -> Result<(String, Option<Parent>)> {
    let path = absolute(&row["destination"])?;
    let id = parent(
        row.get("destination_parent")
            .context("missing destination parent")?,
    )?;
    Ok((path.to_owned(), id))
}

impl Intent {
    pub fn parse(row: &Value, scratch: bool) -> Result<Self> {
        let raw = absolute(&row["source"])?;
        let path = Path::new(raw);
        let identity: Identity = serde_json::from_value(row["identity"].clone())?;
        let parent = parent(row.get("source_parent").context("missing source parent")?)?;
        ensure!(
            identity.3.map_or(scratch, |b| b > 0.0),
            "invalid recovery birth"
        );
        let stage = if scratch {
            Some(scratch_path(row, path)?)
        } else {
            ensure!(parent.is_some(), "missing Trash source parent");
            trash_path(row, path)?
        };
        let target = prepared(row, scratch, path, stage.as_deref())?;
        Ok(Self {
            source: Source {
                path: raw.to_owned(),
                identity,
                parent,
            },
            stage,
            destination: target,
        })
    }

    pub fn verify_move(&self, row: &Value) -> Result<()> {
        let dest = destination(row)?;
        let bytes = row.get("logical_bytes").context("missing Trash size")?;
        ensure!(bytes.is_null() || bytes.is_u64(), "invalid Trash size");
        if let Some((path, id)) = &self.destination {
            ensure!(
                dest.0 == *path && (id.is_none() || dest.1 == *id),
                "Trash receipt mismatch"
            );
        }
        Ok(())
    }
}

fn scratch_path(row: &Value, source: &Path) -> Result<PathBuf> {
    let name = row["name"].as_str().context("missing scratch name")?;
    ensure!(
        scratch_stage(name)
            && !name.contains('/')
            && name.ends_with(row["nonce"].as_str().unwrap_or_default()),
        "invalid scratch name"
    );
    let staged = source.with_file_name(name);
    ensure!(
        staged.to_str() == row["path"].as_str(),
        "invalid scratch path"
    );
    Ok(staged)
}

fn trash_path(row: &Value, source: &Path) -> Result<Option<PathBuf>> {
    ensure!(
        matches!(
            row["route"].as_str(),
            Some("bundle" | "build" | "evidence" | "slot")
        ),
        "invalid Trash route"
    );
    if let Some(date) = row.get("recorded_at") {
        let date = date.as_str().context("invalid timestamp")?;
        ensure!(
            OffsetDateTime::parse(date, &Rfc3339)?.offset() == UtcOffset::UTC,
            "invalid timestamp offset"
        );
    }
    let Some(stage) = row.get("staged") else {
        return Ok(None);
    };
    let path = Path::new(absolute(stage)?);
    let name = path
        .file_name()
        .and_then(|v| v.to_str())
        .context("invalid Trash stage")?;
    ensure!(
        path != source && path.parent() == source.parent() && trash_stage(name),
        "invalid Trash stage"
    );
    Ok(Some(path.to_owned()))
}

pub(super) fn unverified(row: &Value) -> Result<()> {
    absolute(&row["destination"])?;
    ensure!(row["reason"].is_string(), "missing unverified reason");
    Ok(())
}

fn prepared(
    row: &Value,
    scratch: bool,
    path: &Path,
    stage: Option<&Path>,
) -> Result<Option<(String, Option<Parent>)>> {
    let mut target = None;
    if row.get("destination").is_some() || row.get("destination_parent").is_some() {
        let dest = destination(row)?;
        let candidate = Path::new(&dest.0);
        ensure!(
            scratch || (candidate != path && Some(candidate) != stage),
            "invalid destination"
        );
        target = Some(dest);
    }
    Ok(target)
}
