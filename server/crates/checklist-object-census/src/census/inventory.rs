use super::{Error, Requirement};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sqlx::PgConnection;
use std::collections::HashSet;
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
    include_str!("../inventory.sql")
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
            .map(|(pos, row)| Ok((pos, row.map(Requirement::decode).transpose()?)))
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
    let targets: Vec<_> = rows
        .iter_mut()
        .filter_map(|(_, row)| row.as_mut())
        .filter(|row| row.object_id.is_some())
        .map(|row| (row.loss_id(project), row))
        .collect();
    if targets.is_empty() {
        return Ok(());
    }
    let keys: Vec<_> = targets.iter().map(|(id, _)| id.as_str()).collect();
    let settled: HashSet<String> = sqlx::query_scalar(include_str!("settled_file_losses.sql"))
        .bind(keys)
        .bind(project)
        .fetch_all(db)
        .await?
        .into_iter()
        .collect();
    for (_, row) in targets.into_iter().filter(|(id, _)| settled.contains(id)) {
        row.settled_loss = Some(Value::Bool(true));
    }
    Ok(())
}
