//! Read 6: `EarlierFiles` (`/v1/projects/{p}/tickets/{t}/earlier-files`).
//! Returns metadata only for unlinked attachments; zero file bytes, digests, or versions.

use crate::{
    RecordReply, RecordScope,
    fence::PreparedRead,
    format::{clean_timestamp, opt_non_empty},
};
use checklist_domain::protocol::dto::EarlierFile;
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct EarlierFileRow {
    id: String,
    project_id: String,
    task_id: String,
    revision: i64,
    name: String,
    size: Option<i64>,
    description: Option<String>,
    added_at: Option<String>,
    unlinked_at: Option<String>,
    project_archived: bool,
    mode: String,
    availability: String,
    object_removed: bool,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &RecordScope<'_>,
    prep: &PreparedRead<'_>,
) -> Result<RecordReply, Error> {
    let rows: Vec<EarlierFileRow> = prep
        .page
        .fetch_scoped(
            db,
            sqlx::query_as(include_str!("sql/earlier_files.sql")),
            scope,
            false,
        )
        .await?;
    prep.page
        .finish(scope, rows, project_earlier_file, prep.etags())
}

fn project_earlier_file(row: EarlierFileRow) -> Value {
    let (can_restore, reason) = restore_eligibility(&row);
    let file = EarlierFile {
        id: row.id,
        project_id: row.project_id,
        task_id: row.task_id,
        revision: row.revision.max(1).to_string(),
        name: row.name,
        size: row.size.filter(|s| *s >= 0).map(|s| s.to_string()),
        description: opt_non_empty(row.description.as_deref()),
        added_at: clean_timestamp(row.added_at.as_deref()),
        unlinked_at: clean_timestamp(row.unlinked_at.as_deref()),
        can_restore,
        reason: reason.map(str::to_owned),
    };
    json!(file)
}

fn restore_eligibility(row: &EarlierFileRow) -> (bool, Option<&'static str>) {
    if row.project_archived {
        return (false, Some("Project is archived"));
    }
    if row.mode == "external_reference" {
        return (
            false,
            Some("External file references cannot be restored once unlinked"),
        );
    }
    if matches!(row.availability.as_str(), "original_cleaned" | "cleaned") || row.object_removed {
        return (false, Some("Removed during retention cleanup"));
    }
    if row.availability != "available" {
        return (false, Some("File is no longer available"));
    }
    (true, None)
}
