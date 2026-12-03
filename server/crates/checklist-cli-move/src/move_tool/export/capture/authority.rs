use super::super::{Result, paths::parts, refusal, sqlite::Database};
use super::{ManagedReference, metadata};
use serde_json::Value;

fn record(db: &Database<'_>, id: &str, family: &str) -> Result<Option<(Option<String>, Value)>> {
    let mut query = db.query("SELECT project_id,data FROM records WHERE id=?1 AND type=?2")?;
    query.bind(1, id)?;
    query.bind(2, family)?;
    query
        .next()?
        .map(|row| -> Result<_> {
            Ok((
                row.maybe_text(0)?.map(str::to_owned),
                super::super::projection::parse(row.text(1)?)?,
            ))
        })
        .transpose()
}

/// Resolve opaque IDs, including IDs containing colons, against the same
/// snapshot. An authority suffix is data, never a filesystem locator.
fn resolve(db: &Database<'_>, authority: &str) -> Result<Resolved> {
    let (family, tail) = authority
        .split_once(':')
        .ok_or_else(|| refusal("invalid managed authority"))?;
    let resolved = match family {
        "metadata" => resolve_catalog(db, family, tail)?,
        "attachment" | "project" | "source_capture" | "manifest" | "storage_job"
        | "source_execution" => resolve_record(db, family, tail)?,
        _ => None,
    };
    resolved.ok_or_else(|| refusal("managed inventory authority has no recognized scoped source"))
}

type Resolved = (ManagedReference, Value);

fn resolve_catalog(db: &Database<'_>, family: &str, tail: &str) -> Result<Option<Resolved>> {
    let (key, representation) = tail
        .rsplit_once(':')
        .ok_or_else(|| refusal("invalid historical catalog authority"))?;
    if key.starts_with("backup-historical-catalog:")
        && representation == "historical_catalog"
        && let Some(value) = metadata(db, key)?
    {
        return Ok(Some((
            ManagedReference {
                family: family.into(),
                source_ref: key.into(),
                representation: representation.into(),
                project_id: None,
                ticket_id: None,
            },
            super::super::projection::parse(&value)?,
        )));
    }
    Ok(None)
}

fn resolve_record(db: &Database<'_>, family: &str, tail: &str) -> Result<Option<Resolved>> {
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
            return Ok(Some((
                ManagedReference {
                    family: family.into(),
                    source_ref: id.into(),
                    representation: representation.into(),
                    project_id,
                    ticket_id,
                },
                data,
            )));
        }
    }
    Ok(None)
}

pub(super) fn reference(db: &Database<'_>, authority: &str) -> Result<ManagedReference> {
    resolve(db, authority).map(|(reference, _)| reference)
}

pub(super) fn capture_absent_path(db: &Database<'_>, authority: &str) -> Result<Option<String>> {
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
