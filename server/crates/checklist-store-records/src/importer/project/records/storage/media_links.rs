use super::Record;
use crate::importer::project::target::{ReadScalar as _, Target, WriteQuery as _};
use crate::importer::{
    Error, Result,
    bundle::{Line, integer},
    digest_text,
    project::source_row,
    project::{Page, opt_pg_text, pg_text},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

const FAMILIES: [&str; 6] = [
    "media_candidate",
    "media_intake_row",
    "media_item_target",
    "media_intake",
    "media_owner_decision",
    "media_round_manifest",
];

pub(super) async fn project(db: &mut PgConnection) -> Result<()> {
    for family in FAMILIES {
        Page::new(stream(family))
            .each(db, async |db, line| {
                project_row(&mut Target::Live(db), family, &Record::new(&line)?).await
            })
            .await?;
    }
    Ok(())
}

pub(in crate::importer::project::records) async fn check_row(
    db: &mut Target<'_>,
    family: &str,
    record: &Record<'_>,
) -> Result<()> {
    if FAMILIES.contains(&family) {
        project_row(db, family, record).await?;
    }
    Ok(())
}

async fn project_row(db: &mut Target<'_>, family: &str, record: &Record<'_>) -> Result<()> {
    let project = record.project.ok_or(Error::Unproved("media project"))?;
    let objects = linked_objects(db, family, project, record).await?;
    insert_links(db, family, project, record.id, objects).await
}

fn stream(family: &str) -> String {
    format!("records/records--{family}.ndjson")
}

async fn source(db: &mut Target<'_>, family: &str, project: &str, id: &str) -> Result<Line> {
    let line = lookup(db, family, id)
        .await?
        .ok_or(Error::Unproved("media source record"))?;
    if Record::new(&line)?.project != Some(project) {
        return Err(Error::Conflict("media source record scope"));
    }
    Ok(line)
}

pub(super) async fn lookup(db: &mut Target<'_>, family: &str, id: &str) -> Result<Option<Line>> {
    source_row(db, "records", family, id).await
}

fn list(value: &Value) -> Result<&[Value]> {
    match value {
        Value::Null => Ok(&[]),
        Value::Array(items) => Ok(items),
        _ => Err(Error::Invalid("media source list")),
    }
}

async fn linked_objects(
    db: &mut Target<'_>,
    family: &str,
    project: &str,
    record: &Record<'_>,
) -> Result<BTreeSet<Uuid>> {
    let body = record.body;
    match family {
        "media_candidate" => candidate_objects(db, project, body).await,
        "media_intake_row" => row_objects(db, project, body).await,
        "media_item_target" => target_objects(db, project, body).await,
        "media_intake" => intake_objects(db, project, record).await,
        "media_owner_decision" => {
            if let Some(target) = opt_pg_text(&body["target_id"])? {
                objects_at_target(db, project, target, body).await
            } else {
                Ok(BTreeSet::new())
            }
        }
        "media_round_manifest" => {
            let mut objects = BTreeSet::new();
            for member in list(&body["items"])? {
                let target = pg_text(&member["target_id"])?;
                objects.extend(objects_at_target(db, project, target, member).await?);
            }
            Ok(objects)
        }
        _ => Err(Error::Invalid("media link family")),
    }
}

async fn candidate_objects(
    db: &mut Target<'_>,
    project: &str,
    candidate: &Value,
) -> Result<BTreeSet<Uuid>> {
    let mut objects = BTreeSet::new();
    for slot in list(&candidate["slots"])? {
        objects.extend(slot_object(db, project, slot).await?);
    }
    Ok(objects)
}

async fn slot_object(db: &mut Target<'_>, project: &str, slot: &Value) -> Result<Option<Uuid>> {
    let Some(attachment) = opt_pg_text(&slot["attachment_id"])? else {
        return Ok(None);
    };
    let digest = digest_text(pg_text(&slot["sha256"])?)?;
    let size = integer(&slot["size"])?;
    // Legacy history can name a cleaned or unavailable original. Only the
    // exact sealed original, still present in this project, becomes an edge.
    let mapped = sqlx::query_scalar(include_str!(
        "statements/slot_object_select_object_references.sql"
    ))
    .bind(project)
    .bind(attachment)
    .bind(&digest[..])
    .bind(size)
    .read(db)
    .await?;
    Ok(mapped.or_else(|| db.source().map(|_| Uuid::nil())))
}

async fn target_objects(
    db: &mut Target<'_>,
    project: &str,
    target: &Value,
) -> Result<BTreeSet<Uuid>> {
    let mut objects = BTreeSet::new();
    for candidate in list(&target["candidate_ids"])? {
        let line = source(db, "media_candidate", project, pg_text(candidate)?).await?;
        let candidate = Record::new(&line)?;
        if !may_show(db, project, target.clone(), &candidate).await? {
            return Err(Error::Conflict("media target candidate item"));
        }
        objects.extend(imported_edges(db, "media_candidate", project, candidate.id).await?);
    }
    Ok(objects)
}

/// A target shows candidates of its own item. A successor's item also keeps those that the target
/// of its predecessor names, item by item back to the candidate's own.
async fn may_show(
    db: &mut Target<'_>,
    project: &str,
    mut target: Value,
    candidate: &Record<'_>,
) -> Result<bool> {
    let mut seen = BTreeSet::new();
    while candidate.body["item_id"] != target["item_id"] {
        let line = source(db, "media_item", project, pg_text(&target["item_id"])?).await?;
        let item = Record::new(&line)?.body;
        let Some(previous) = opt_pg_text(&item["predecessor_target_id"])? else {
            return Ok(false);
        };
        let kept = source(db, "media_item_target", project, previous).await?;
        target = Record::new(&kept)?.body.clone();
        let named = list(&target["candidate_ids"])?.contains(&json!(candidate.id));
        let fresh = seen.insert(previous.to_owned());
        if [
            named,
            fresh,
            target["item_id"] == item["predecessor_item_id"],
        ]
        .contains(&false)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

async fn objects_at_target(
    db: &mut Target<'_>,
    project: &str,
    id: &str,
    witness: &Value,
) -> Result<BTreeSet<Uuid>> {
    let line = source(db, "media_item_target", project, id).await?;
    let target = Record::new(&line)?;
    if witness["item_id"] != target.body["item_id"]
        || (!witness["target_revision"].is_null()
            && integer(&witness["target_revision"])? != target.revision)
        || (!witness["review_basis_signature"].is_null()
            && witness["review_basis_signature"] != target.body["review_basis_signature"])
        || (!witness["candidate_ids"].is_null()
            && witness["candidate_ids"] != target.body["candidate_ids"])
    {
        return Err(Error::Conflict("media target version"));
    }
    imported_edges(db, "media_item_target", project, target.id).await
}

async fn row_objects(db: &mut Target<'_>, project: &str, row: &Value) -> Result<BTreeSet<Uuid>> {
    if row["capture_state"] != "committed" || row["media_kind"] == "text" {
        return Ok(BTreeSet::new());
    }
    let line = source(
        db,
        "media_candidate",
        project,
        pg_text(&row["candidate_id"])?,
    )
    .await?;
    let candidate = Record::new(&line)?.body;
    if candidate["item_id"] != row["item_id"] {
        return Err(Error::Conflict("media intake candidate item"));
    }
    let mut slots = list(&candidate["slots"])?
        .iter()
        .filter(|slot| slot["slot_id"] == row["slot_id"]);
    let slot = slots.next().ok_or(Error::Unproved("media intake slot"))?;
    if slots.next().is_some()
        || !slot["attachment_id"].is_string()
        || slot["sha256"] != row["sha256"]
        || integer(&slot["size"])? != integer(&row["size"])?
    {
        return Err(Error::Conflict("media intake slot proof"));
    }
    Ok(slot_object(db, project, slot).await?.into_iter().collect())
}

async fn intake_objects(
    db: &mut Target<'_>,
    project: &str,
    intake: &Record<'_>,
) -> Result<BTreeSet<Uuid>> {
    let mut objects = BTreeSet::new();
    for id in list(&intake.body["row_ids"])? {
        let id = pg_text(id)?;
        let line = source(db, "media_intake_row", project, id).await?;
        let row = Record::new(&line)?.body;
        if !list(&row["record_references"])?
            .iter()
            .any(|edge| edge["type"] == "media_intake" && edge["id"] == intake.id)
        {
            return Err(Error::Conflict("media intake row owner"));
        }
        objects.extend(imported_edges(db, "media_intake_row", project, id).await?);
    }
    Ok(objects)
}

async fn imported_edges(
    db: &mut Target<'_>,
    family: &str,
    project: &str,
    id: &str,
) -> Result<BTreeSet<Uuid>> {
    let mut mapped: BTreeSet<_> = sqlx::query_scalar(
        "SELECT object_id FROM checklist.object_references
         WHERE project_id=$1 AND ref_kind=$2 AND ref_id=$3 AND representation='original' AND active",
    )
    .bind(project)
    .bind(family)
    .bind(id)
    .read_all(db)
    .await?
    .into_iter().collect();
    if db.source().is_some() {
        mapped.insert(Uuid::nil());
    }
    Ok(mapped)
}

async fn insert_links(
    db: &mut Target<'_>,
    family: &str,
    project: &str,
    id: &str,
    objects: BTreeSet<Uuid>,
) -> Result<()> {
    if objects.is_empty() {
        return Ok(());
    }
    // Only the three native file-owning families participate in live cleanup.
    let active = matches!(
        family,
        "media_candidate" | "media_intake_row" | "media_item_target"
    );
    sqlx::query(include_str!(
        "statements/insert_links_insert_object_references.sql"
    ))
    .bind(objects.into_iter().collect::<Vec<_>>())
    .bind(family)
    .bind(id)
    .bind(active)
    .bind(project)
    .write(db)
    .await?;
    Ok(())
}
