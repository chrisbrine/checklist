mod pages;
mod receipt;

use super::super::{Result, paths::parts, projection::parse, refusal, scoped, sqlite::Database};
use super::KEPT;
use pages::{Page, validate_descriptor_extent};
use receipt::{FirstReply, media_receipt};
use serde_json::Value;

pub(in super::super) struct MediaGate;

impl MediaGate {
    pub(in super::super) fn record(
        db: &Database<'_>,
        id: &str,
        project: &str,
        value: &Value,
    ) -> Result<()> {
        let deletion = value["kind"] == "ticket_object_delete";
        if deletion && value["state"] == "deleting" {
            return Err(refusal("deletion receipt is still deleting"));
        }
        if value["cause"] == "descriptor_page" || id.starts_with("ticket-byte-page:") {
            return validate_descriptor_parent(db, id, project, value);
        }

        let objects = if deletion {
            value.get("objects").map(descriptor_objects).transpose()?
        } else {
            None
        };
        let media = value["cause"] == "media_round_delete";
        let paged = value.get("descriptor_page_generation").is_some();
        if !media && !paged {
            return Ok(());
        }
        if !deletion
            || !matches!(
                value["state"].as_str(),
                Some("pending" | "retained" | "completed" | "canceled")
            )
        {
            return Err(refusal("invalid settled deletion receipt"));
        }
        let objects =
            objects.ok_or_else(|| refusal("settled deletion receipt is missing objects"))?;
        if paged && !objects.is_empty() {
            return Err(refusal("paged deletion receipt contains inline objects"));
        }
        if !paged
            && (value.get("descriptor_page_prefix").is_some()
                || value.get("descriptor_count").is_some())
        {
            return Err(refusal("descriptor header is missing its page generation"));
        }
        let reply = if media {
            validate_kept_header(db, id, &value["deletion"])?;
            Some(media_receipt(db, id, project, value)?)
        } else {
            None
        };
        if paged {
            validate_descriptor_extent(db, id, project, value, reply.as_ref())
        } else {
            validate_inline_reply(value, reply, objects)
        }
    }

    pub(in super::super) fn kept(db: &Database<'_>, key: &str, value: &Value) -> Result<()> {
        let (id, _) = kept_page(key, value)?;
        let parent = storage_job(db, id)?
            .filter(|parent| parent["cause"] == "media_round_delete")
            .ok_or_else(|| refusal("unexplained parentless kept-attachment page"))?;
        if kept_count(&parent["deletion"])? == 0 {
            return Err(refusal(
                "kept-attachment count differs from settled receipt",
            ));
        }
        Ok(())
    }
}

fn validate_descriptor_parent(
    db: &Database<'_>,
    id: &str,
    project: &str,
    value: &Value,
) -> Result<()> {
    let page = Page::read(id, value)?;
    let parent = storage_job(db, page.parent)?
        .filter(|parent| {
            parent["cause"] != "descriptor_page" && !page.parent.starts_with("ticket-byte-page:")
        })
        .ok_or_else(|| refusal("unexplained parentless descriptor page"))?;
    if parent["project_id"] != project || parent["descriptor_page_generation"] != page.generation {
        return Err(refusal(
            "page is outside the settled scoped parent or active generation",
        ));
    }
    Ok(())
}

fn validate_kept_header(db: &Database<'_>, id: &str, audit: &Value) -> Result<()> {
    let kept = kept_count(audit)?;
    if kept == 0 {
        return Ok(());
    }
    if !audit["kept_attachments"]
        .as_array()
        .is_some_and(Vec::is_empty)
    {
        return Err(refusal(
            "kept attachment header contains both inline and paged data",
        ));
    }
    validate_kept_extent(db, id, kept)
}

fn validate_inline_reply(
    value: &Value,
    reply: Option<FirstReply>,
    objects: &[Value],
) -> Result<()> {
    match reply {
        Some(FirstReply::Graph) if !objects.is_empty() => {
            return Err(refusal(
                "nonempty graph receipt requires active descriptor pages",
            ));
        }
        Some(FirstReply::Graph) if value["media_graph_cleanup_state"] != "completed" => {
            return Err(refusal(
                "empty graph receipt requires completed initial cleanup state",
            ));
        }
        Some(FirstReply::Inline(files)) if !same_descriptor_order(&files, objects) => {
            return Err(refusal(
                "media deletion first reply differs from receipt descriptors",
            ));
        }
        _ => {}
    }
    Ok(())
}

fn storage_job(db: &Database<'_>, id: &str) -> Result<Option<Value>> {
    let mut rows = db.query("SELECT data FROM records WHERE id=?1 AND type='storage_job'")?;
    rows.bind(1, id)?;
    rows.next()?.map(|row| parse(row.text(0)?)).transpose()
}

fn kept_page<'a>(key: &'a str, value: &Value) -> Result<(&'a str, usize)> {
    let (id, offset) = key
        .strip_prefix(KEPT)
        .and_then(|rest| rest.rsplit_once(':'))
        .ok_or_else(|| refusal("invalid kept-attachment page key"))?;
    let offset: usize = offset.parse()?;
    let items = value
        .as_array()
        .ok_or_else(|| refusal("kept-attachment page must be an array"))?;
    if id.is_empty()
        || key != format!("{KEPT}{id}:{offset:08}")
        || items.is_empty()
        || items.len() > 64
        || !items.iter().all(Value::is_object)
    {
        return Err(refusal("invalid kept-attachment page"));
    }
    Ok((id, items.len()))
}

fn kept_count(audit: &Value) -> Result<usize> {
    audit
        .get("kept_attachment_count")
        .map(|_| count(audit, "kept_attachment_count"))
        .transpose()
        .map(Option::unwrap_or_default)
}

fn validate_kept_extent(db: &Database<'_>, id: &str, expected: usize) -> Result<()> {
    let prefix = format!("{KEPT}{id}:");
    let mut rows =
        db.query("SELECT key,value FROM metadata WHERE key>=?1 AND key<?2 ORDER BY key")?;
    rows.bind(1, &prefix)?;
    rows.bind(2, &format!("{prefix}~"))?;
    let mut next = 0_usize;
    while let Some(row) = rows.next()? {
        let key = row.text(0)?;
        if key != format!("{prefix}{next:08}") {
            return Err(scoped(
                "metadata",
                key,
                "non-contiguous kept-attachment page",
            ));
        }
        let (_, len) = kept_page(key, &parse(row.text(1)?)?)?;
        next = next
            .checked_add(len)
            .ok_or_else(|| refusal("kept-attachment count overflow"))?;
    }
    if next != expected {
        return Err(refusal(
            "missing active descriptor or kept-attachment pages",
        ));
    }
    Ok(())
}

fn descriptor_objects(value: &Value) -> Result<&[Value]> {
    let objects = value
        .as_array()
        .ok_or_else(|| refusal("missing deletion descriptors"))?;
    for object in objects {
        if !object.is_object() || representation(object).is_none() {
            return Err(refusal("invalid deletion descriptor"));
        }
        match object.get("relative_path") {
            Some(path) => validate_path(path, "relative_path")?,
            // Swift records unavailable and external objects without a locator.
            None if object["state"] == "retained" => (),
            None => return Err(refusal("missing descriptor relative_path")),
        }
        for field in ["capture_path", "cache_path"] {
            if let Some(path) = object.get(field) {
                validate_path(path, field)?;
            }
        }
    }
    Ok(objects)
}

fn validate_path(value: &Value, field: &str) -> Result<()> {
    let error = || refusal(format!("unsafe descriptor {field}"));
    let path = value
        .as_str()
        .filter(|path| !path.is_empty())
        .ok_or_else(error)?;
    parts(path).map_err(|_| error())?;
    Ok(())
}

fn representation(value: &Value) -> Option<&str> {
    match value.get("representation") {
        Some(value) => value.as_str().filter(|value| !value.is_empty()),
        None => Some("original"),
    }
}

fn same_descriptor_order(files: &[Value], objects: &[Value]) -> bool {
    files.len() == objects.len()
        && files.iter().zip(objects).all(|(file, object)| {
            file.is_object()
                && file.get("relative_path") == object.get("relative_path")
                && representation(file) == representation(object)
        })
}

fn count(value: &Value, field: &str) -> Result<usize> {
    value[field]
        .as_u64()
        .and_then(|n| usize::try_from(n).ok())
        .ok_or_else(|| refusal(format!("invalid {field}")))
}
