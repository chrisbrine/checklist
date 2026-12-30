use checklist_store_admission::read_receipt_payload;
use checklist_store_core::Error;
use checklist_store_projects::Fault;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

use super::{document::Document, layout::MEDIA, record};

pub(super) async fn detached_rows(
    db: &mut PgConnection,
    project: &str,
    document: &mut Document,
) -> Result<(), Fault> {
    let mut after = None::<(String, String)>;
    loop {
        let rows: Vec<(String, String, Value, Option<Uuid>)> =
            sqlx::query_as(include_str!("../export_detached.sql"))
                .bind(project)
                .bind(after.as_ref().map(|row| row.0.as_str()))
                .bind(after.as_ref().map(|row| row.1.as_str()))
                .fetch_all(&mut *db)
                .await?;
        if rows.is_empty() {
            break;
        }
        for (id, family, mut row, payload_id) in rows {
            after = Some((id, family.clone()));
            let payload = match payload_id {
                Some(id) if family != "import_receipt" => Some(read_receipt_payload(db, id).await?),
                _ => None,
            };
            let fields = detached_fields(&family, &mut row, payload)?;
            document.row(&family, record(&row, fields))?;
        }
    }
    Ok(())
}

fn merge_details(row: &mut Value, payload: Option<Value>) -> Result<(), Error> {
    if let Some(Value::Object(mut payload)) = payload {
        let details = row["details"].as_object_mut().ok_or(Error::Conflict)?;
        // Detached bodies carry exact values. Inline fields are the index or
        // the portion of an older migrated record that fit in its row.
        details.append(&mut payload);
    } else if payload.is_some() {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn detached_fields(
    family: &str,
    row: &mut Value,
    payload: Option<Value>,
) -> Result<&'static [&'static str], Error> {
    let fields: &[&str] = match family {
        "manifest" => {
            if let Some(evidence) = payload {
                row["details"]["evidence"] = evidence;
            }
            &[
                "task_id",
                "attempt_id",
                "digest",
                "acceptance_revision",
                "policy_revision",
                "created_at",
                "contributors",
            ][..]
        }
        "policy_revision" | "project_context_revision" | "taxonomy_revision" => {
            merge_details(row, payload)?;
            let field = if family == "project_context_revision" {
                "project_revision"
            } else {
                family
            };
            row["details"][field] = row["version"].clone();
            &["created_at"]
        }
        family if MEDIA.contains(&family) => {
            merge_details(row, payload)?;
            backfill_media_details(row);
            &["type_id", "round_id", "item_id", "task_id", "state"]
        }
        "profiles" => {
            merge_details(row, payload)?;
            &["created_at"]
        }
        "import_receipt" => {
            strip_import_receipt_details(row);
            &["state", "actor", "created_at"]
        }
        _ => workflow_fields(family, row, payload)?,
    };
    Ok(fields)
}

fn backfill_media_details(row: &mut Value) {
    for (field, column) in [("created_at", "authored_at"), ("origin", "origin")] {
        if row["details"].get(field).is_none() && !row[column].is_null() {
            row["details"][field] = row[column].clone();
        }
    }
}

fn strip_import_receipt_details(row: &mut Value) {
    if let Some(details) = row["details"].as_object_mut() {
        for name in ["post_digest", "import_event", "previous_project"] {
            details.remove(name);
        }
    }
}

fn workflow_fields(
    family: &str,
    row: &mut Value,
    payload: Option<Value>,
) -> Result<&'static [&'static str], Error> {
    merge_details(row, payload)?;
    if let Some(parent) = row.get("parent_id").filter(|id| id.is_string()) {
        let name = match family {
            "task_session" => "session_id",
            "finding_resolution" => "finding_id",
            "batch_claim" | "batch_disposition" => "batch_id",
            "checkpoint" | "source_capture" | "source_execution" => "attempt_id",
            _ => "parent_id",
        };
        row["details"][name] = parent.clone();
    }
    Ok(match family {
        "source_capture" => {
            if row["details"].get("captured_at").is_none() && !row["created_at"].is_null() {
                row["details"]["captured_at"] = row["created_at"].clone();
            }
            &["task_id", "state", "actor"]
        }
        "finding_resolution" | "batch_disposition" => {
            if let Some(disposition) = row.get("state").filter(|value| value.is_string()) {
                row["details"]["disposition"] = disposition.clone();
            }
            &["task_id", "actor", "created_at"]
        }
        _ => &["task_id", "state", "actor", "created_at"],
    })
}
