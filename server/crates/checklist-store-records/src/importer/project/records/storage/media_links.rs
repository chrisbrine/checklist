use super::Record;
use crate::importer::{
    Error, Result,
    bundle::{Line, integer},
    canonical, digest_text,
    project::read_projected_line,
    project::{Page, opt_pg_text, pg_text},
};
use serde_json::Value;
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
        let mut page = Page::new(stream(family));
        while let Some(lines) = page.next(db).await? {
            for line in lines {
                let record = Record::new(&line)?;
                let project = record.project.ok_or(Error::Unproved("media project"))?;
                let objects = linked_objects(db, family, project, &record).await?;
                insert_links(db, family, project, record.id, objects).await?;
            }
        }
    }
    Ok(())
}

fn stream(family: &str) -> String {
    format!("records/records--{family}.ndjson")
}

async fn source(db: &mut PgConnection, family: &str, project: &str, id: &str) -> Result<Line> {
    let row: Vec<u8> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows WHERE part=$1 AND identity=$2",
    )
    .bind(stream(family))
    .bind(canonical(&("records", [id]))?)
    .fetch_optional(db)
    .await?
    .ok_or(Error::Unproved("media source record"))?;
    let line = read_projected_line(&row)?;
    if Record::new(&line)?.project != Some(project) {
        return Err(Error::Conflict("media source record scope"));
    }
    Ok(line)
}

fn list(value: &Value) -> Result<&[Value]> {
    match value {
        Value::Null => Ok(&[]),
        Value::Array(items) => Ok(items),
        _ => Err(Error::Invalid("media source list")),
    }
}

async fn linked_objects(
    db: &mut PgConnection,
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
    db: &mut PgConnection,
    project: &str,
    candidate: &Value,
) -> Result<BTreeSet<Uuid>> {
    let mut objects = BTreeSet::new();
    for slot in list(&candidate["slots"])? {
        objects.extend(slot_object(db, project, slot).await?);
    }
    Ok(objects)
}

async fn slot_object(db: &mut PgConnection, project: &str, slot: &Value) -> Result<Option<Uuid>> {
    let Some(attachment) = opt_pg_text(&slot["attachment_id"])? else {
        return Ok(None);
    };
    let digest = digest_text(pg_text(&slot["sha256"])?)?;
    let size = integer(&slot["size"])?;
    // Legacy history can name a cleaned or unavailable original. Only the
    // exact sealed original, still present in this project, becomes an edge.
    Ok(sqlx::query_scalar(
        "SELECT o.id FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
         WHERE r.project_id=$1 AND r.ref_id=$2 AND r.ref_kind='attachment' AND r.representation='original'
           AND r.active AND o.state='available' AND o.sha256=$3 AND o.size=$4",
    )
    .bind(project)
    .bind(attachment)
    .bind(&digest[..])
    .bind(size)
    .fetch_optional(db)
    .await?)
}

async fn target_objects(
    db: &mut PgConnection,
    project: &str,
    target: &Value,
) -> Result<BTreeSet<Uuid>> {
    let mut objects = BTreeSet::new();
    for candidate in list(&target["candidate_ids"])? {
        let line = source(db, "media_candidate", project, pg_text(candidate)?).await?;
        let candidate = Record::new(&line)?;
        if candidate.body["item_id"] != target["item_id"] {
            return Err(Error::Conflict("media target candidate item"));
        }
        objects.extend(imported_edges(db, "media_candidate", project, candidate.id).await?);
    }
    Ok(objects)
}

async fn objects_at_target(
    db: &mut PgConnection,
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

async fn row_objects(db: &mut PgConnection, project: &str, row: &Value) -> Result<BTreeSet<Uuid>> {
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
    db: &mut PgConnection,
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
    db: &mut PgConnection,
    family: &str,
    project: &str,
    id: &str,
) -> Result<BTreeSet<Uuid>> {
    Ok(sqlx::query_scalar(
        "SELECT object_id FROM checklist.object_references
         WHERE project_id=$1 AND ref_kind=$2 AND ref_id=$3 AND representation='original' AND active",
    )
    .bind(project)
    .bind(family)
    .bind(id)
    .fetch_all(db)
    .await?
    .into_iter()
    .collect())
}

async fn insert_links(
    db: &mut PgConnection,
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
    sqlx::query(
        "INSERT INTO checklist.object_references
           (object_id,ref_kind,ref_id,representation,project_id,ticket_id,active,linked_at)
         SELECT id,$2,$3,'original',project_id,ticket_id,$4,created_at FROM checklist.objects
         WHERE id=ANY($1) AND project_id=$5",
    )
    .bind(objects.into_iter().collect::<Vec<_>>())
    .bind(family)
    .bind(id)
    .bind(active)
    .bind(project)
    .execute(db)
    .await?;
    Ok(())
}
