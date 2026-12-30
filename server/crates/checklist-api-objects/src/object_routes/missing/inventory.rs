use checklist_object_census::{INVENTORY_SQL, InventoryPage, Seek};
use checklist_object_operations::versions::Error;
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

const SOURCES: &[&str] = &[
    "originals",
    "attachment",
    "project",
    "project_icon",
    "source_execution",
    "attachment_import",
    "storage_job",
    "source_capture",
    "manifest",
    "expected_icon",
    "expected_import",
    "expected_workflow",
];
const MAX_CANDIDATES: usize = 48;
pub(super) const CATALOG_INVENTORY_SQL: &str = include_str!("catalog.sql");

#[derive(sqlx::FromRow)]
struct Candidate {
    id: String,
    active: bool,
    object: Option<Uuid>,
    representation: Option<String>,
    requirement: Option<Value>,
}

pub(super) async fn read(
    db: &mut PgConnection,
    project: &str,
    original: bool,
    include_global: bool,
    start: Seek,
) -> Result<InventoryPage, Error> {
    let end = if original {
        1
    } else {
        SOURCES.len() + usize::from(include_global)
    };
    if start.source >= end {
        return Err(Error::Rule("CURSOR_RESET"));
    }
    let mut rows = Vec::with_capacity(MAX_CANDIDATES);
    let mut seek = start;
    while seek.source < end && rows.len() < MAX_CANDIDATES {
        let limit = MAX_CANDIDATES - rows.len();
        let batch = candidates(db, project, &seek, limit).await?;
        seek = Seek {
            source: seek.source + 1,
            ..Seek::default()
        };
        for candidate in batch {
            rows.push((
                Seek {
                    source: seek.source - 1,
                    id: candidate.id,
                    active: candidate.active,
                    object: candidate.object,
                    representation: candidate.representation,
                },
                candidate.requirement,
            ));
        }
    }
    let more = rows.len() == MAX_CANDIDATES;
    InventoryPage::load(db, project, rows, more).await
}

async fn candidates(
    db: &mut PgConnection,
    project: &str,
    seek: &Seek,
    limit: usize,
) -> Result<Vec<Candidate>, Error> {
    let Some(source) = SOURCES.get(seek.source) else {
        return Ok(sqlx::query_as(CATALOG_INVENTORY_SQL)
            .bind(&seek.id)
            .bind(limit as i64)
            .bind(None::<&str>)
            .fetch_all(db)
            .await?);
    };
    Ok(sqlx::query_as(INVENTORY_SQL)
        .bind(project)
        .bind(source)
        .bind(&seek.id)
        .bind(seek.object.unwrap_or_default())
        .bind(seek.representation.as_deref().unwrap_or_default())
        .bind(limit as i64)
        .bind(seek.active)
        .fetch_all(db)
        .await?)
}

#[cfg(test)]
mod tests;
