//! Global historical catalog loss is an owner operation over an existing import member.
use super::inventory::CATALOG_INVENTORY_SQL;
use checklist_domain::identity::identifier_valid;
use checklist_object_census::{Family, checked_now, inspect_catalog};
use checklist_object_operations::versions::{Authority, Error, Issuer, Objects};
use serde::Deserialize;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, Transaction};
use uuid::Uuid;

const NOT_SETTLEABLE: Error = Error::Rule("MANAGED_FILE_NOT_SETTLEABLE");
const INSPECTION_FAILED: &str = "MANAGED_FILE_INSPECTION_FAILED";

#[derive(Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub(in crate::object_routes) struct Selection {
    family: Family,
    record_id: String,
    relative_path: String,
    expected_revision: i64,
}

impl Selection {
    pub(super) fn parse(args: Value) -> Result<Self, Error> {
        let input: Self = serde_json::from_value(args).map_err(|_| Error::InvalidInput)?;
        if input.family != Family::HistoricalBackupCatalog
            || !identifier_valid(&input.record_id)
            || !input.record_id.starts_with("backup-historical-catalog:")
            || !input.relative_path.starts_with("objects/backup-catalogs/")
            || input.relative_path.len() > 1024
            || input.expected_revision < 1
        {
            return Err(Error::InvalidInput);
        }
        Ok(input)
    }

    async fn current(&self, db: &mut PgConnection) -> Result<Option<Value>, Error> {
        let row = sqlx::query_as::<_, (String, bool, Option<Uuid>, Option<String>, Value)>(
            CATALOG_INVENTORY_SQL,
        )
        .bind("")
        .bind(1_i64)
        .bind(&self.record_id)
        .fetch_optional(db)
        .await?;
        Ok(row.map(|(_, _, _, _, raw)| raw).filter(|raw| {
            raw["relative_path"] == self.relative_path && raw["catalog_loss_id"].is_string()
        }))
    }
}

#[derive(Clone)]
pub(in crate::object_routes) struct Observation {
    authority: Authority,
    row: Option<Value>,
    checked: Result<(), &'static str>,
}

pub(super) async fn observe(
    mut db: Transaction<'_, Postgres>,
    selection: &Selection,
    objects: &Objects,
    authority: Authority,
) -> Result<Observation, Error> {
    let row = selection.current(&mut db).await?;
    db.commit().await?;
    let checked = match &row {
        Some(value) if value["revision"] == selection.expected_revision => {
            inspect_catalog(objects, value.clone()).await
        }
        _ => Err(INSPECTION_FAILED),
    };
    Ok(Observation {
        authority,
        row,
        checked,
    })
}

pub(super) async fn settle(
    db: &mut PgConnection,
    project: &str,
    issuer: &Issuer<'_>,
    selection: &Selection,
    observation: &Observation,
) -> Result<(Value, bool), Error> {
    if !issuer.owner || issuer.lock(db, project).await? != observation.authority {
        return Err(Error::Forbidden);
    }
    sqlx::query("SELECT checklist.lock_object_retention()")
        .execute(&mut *db)
        .await?;
    let current = selection.current(db).await?.ok_or(NOT_SETTLEABLE)?;
    if current["revision"] != selection.expected_revision
        || observation.row.as_ref() != Some(&current)
    {
        return Err(Error::Conflict);
    }
    observation.checked.map_err(Error::Rule)?;
    let prior = &current["settled_loss"];
    let changed = prior.is_null();
    let found = prior["found_at"]
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(checked_now);
    let mut result = json!({
        "family":selection.family,"record_id":selection.record_id,"project_id":null,
        "task_id":null,"revision":selection.expected_revision,"relative_path":selection.relative_path,
        "settlement_available":false,"state":"settled"
    });
    let loss = loss_for(&result, &current, found);
    if changed {
        insert_settled_loss(db, &current, &observation.authority.principal, &loss).await?;
    }
    result["loss"] = loss;
    Ok((result, changed))
}

async fn insert_settled_loss(
    db: &mut PgConnection,
    current: &Value,
    principal: &str,
    loss: &Value,
) -> Result<(), Error> {
    let inserted = sqlx::query(
        "INSERT INTO checklist.workflow_records (id,family,revision,state,actor,created_at,details)
         VALUES($1,'legacy_managed_loss',1,'historical',$2,clock_timestamp(),$3)
         ON CONFLICT (id) DO NOTHING",
    )
    .bind(current["catalog_loss_id"].as_str())
    .bind(principal)
    .bind(loss)
    .execute(db)
    .await?;
    if inserted.rows_affected() != 1 {
        return Err(Error::Conflict);
    }
    Ok(())
}

fn loss_for(identity: &Value, current: &Value, found: String) -> Value {
    json!({
        "authority":format!("metadata:{}:historical_catalog", current["record_id"].as_str().unwrap_or_default()),
        "family":identity["family"],"record_id":identity["record_id"],"relative_path":identity["relative_path"],
        "project_id":null,"task_id":null,"format":1,"kind":"file","executable":false,
        "found_at":found,"expected_sha256":current["sha256"],"expected_size":current["size"],
        "last_known_sha256":current["sha256"],"last_known_size":current["size"]
    })
}
