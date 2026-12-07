use super::{Error, Requirement};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use uuid::Uuid;

#[derive(Clone, Debug, Default, Deserialize, PartialEq, Eq, Serialize)]
pub struct Seek {
    pub source: usize,
    pub id: String,
    pub active: bool,
    pub object: Option<Uuid>,
    pub representation: Option<String>,
}

pub const INVENTORY_SQL: &str = concat!(
    include_str!("../capture-authority.sql"),
    include_str!("../inventory.sql"),
);

pub struct InventoryPage {
    pub(super) rows: Vec<(Seek, Option<Requirement>)>,
    pub(super) more: bool,
}

impl InventoryPage {
    pub async fn load(
        db: &mut PgConnection,
        project: &str,
        rows: Vec<(Seek, Option<Value>)>,
        more: bool,
    ) -> Result<Self, Error> {
        let mut rows = rows
            .into_iter()
            .map(|(position, row)| Ok((position, row.map(Requirement::decode).transpose()?)))
            .collect::<Result<Vec<_>, Error>>()?;
        load_losses(db, project, &mut rows).await?;
        Ok(Self { rows, more })
    }
}

async fn load_losses(
    db: &mut PgConnection,
    project: &str,
    rows: &mut [(Seek, Option<Requirement>)],
) -> Result<(), Error> {
    let requirements = rows.iter_mut().filter_map(|(_, row)| row.as_mut());
    let targets: Vec<_> = requirements
        .filter(|row| row.object_id.is_some())
        .map(|row| (row.loss_id(project), row))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let keys: Vec<_> = targets.iter().map(|(id, _)| id.as_str()).collect();
    let settled: Vec<String> = sqlx::query_scalar(
        "SELECT id::text FROM checklist.internal_receipts
         WHERE id=ANY($1::text[]) AND project_id=$2 AND family='managed_file_loss'
           AND state='settled' AND details->'loss' IS NOT NULL",
    )
    .bind(keys)
    .bind(project)
    .fetch_all(db)
    .await?;
    for (id, row) in targets {
        if settled.contains(&id) {
            row.settled_loss = Some(Value::Bool(true));
        }
    }
    Ok(())
}
