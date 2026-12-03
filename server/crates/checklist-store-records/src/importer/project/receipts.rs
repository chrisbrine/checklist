use super::{Page, opt_pg_text, pg_text, split};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Line, timestamp},
    digest_text,
};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

mod operations;

impl Importer {
    pub(super) async fn project_receipts(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        sqlx::query(
            "CREATE TEMP TABLE move_receipt_names (id uuid PRIMARY KEY,name text COLLATE \"C\" NOT NULL)
             ON COMMIT DROP",
        ).execute(&mut **tx).await?;
        for family in self
            .bundle
            .families
            .iter()
            .filter(|f| f.table == "commands")
        {
            let Some(path) = &family.path else {
                continue;
            };
            self.project_receipt_stream(tx, path).await?;
        }
        Ok(())
    }

    async fn project_receipt_stream(
        &self,
        tx: &mut Transaction<'_, Postgres>,
        path: &str,
    ) -> Result<()> {
        let mut page = Page::new(path);
        while let Some(lines) = page.next(tx).await? {
            for row in lines {
                self.project_receipt(tx, &row).await?;
            }
        }
        Ok(())
    }

    async fn project_receipt(&self, tx: &mut Transaction<'_, Postgres>, row: &Line) -> Result<()> {
        let command = pg_text(&row.key[1])?;
        let principal = pg_text(&row.key[0])?;
        reserve(tx, command).await?;
        let result = &row.body["result"];
        let scope = opt_pg_text(&result["project_id"])?;
        let method = opt_pg_text(&result["method"])?;
        let reported_command = opt_pg_text(&result["command_id"])?;
        if reported_command.is_some_and(|id| id != command) {
            return Err(Error::Conflict("saved command identity"));
        }
        let legacy_digest = pg_text(&row.body["legacy_digest"])?;
        let outcome = opt_pg_text(&result["error"]["code"])?;
        let expired = row.disposition == "tombstoned";
        let (state, committed) = if expired {
            ("expired", result["pruned"] == true)
        } else if outcome.is_some() {
            ("failed", false)
        } else {
            ("succeeded", true)
        };
        if !expired && !result["error"].is_null() && outcome.is_none() {
            return Err(Error::Unproved("legacy error receipt code"));
        }
        let (inline, parts) = if expired {
            (None, None)
        } else {
            split(tx, result).await?
        };
        sqlx::query(
                        "INSERT INTO checklist.commands
                            (principal,command_id,project_id,method,legacy_digest,incarnation,state,result,
                             payload_id,outcome_code,semantic_committed,replay_until)
                         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,$9,$10,$11,
                                 CASE WHEN $7='expired' THEN NULL ELSE clock_timestamp() + interval '30 days' END)",
                    ).bind(principal).bind(command).bind(scope).bind(method).bind(legacy_digest)
                        .bind(self.bundle.incarnation).bind(state).bind(inline).bind(parts).bind(outcome)
                        .bind(committed).execute(&mut **tx).await?;
        Ok(())
    }

    pub(super) async fn project_backup_history(&self, db: &mut PgConnection) -> Result<()> {
        let mut page = Page::new("records/metadata--backup-generation.ndjson");
        while let Some(rows) = page.next(db).await? {
            for row in rows {
                self.project_backup_generation(db, &row).await?;
            }
        }
        Ok(())
    }

    async fn project_backup_generation(&self, db: &mut PgConnection, row: &Line) -> Result<()> {
        let id = pg_text(&row.key[0])?
            .strip_prefix("backup-generation:")
            .ok_or(Error::Invalid("backup generation key"))?;
        let source = &row.body["value"];
        if source["operation_id"] != id {
            return Err(Error::Conflict("backup generation identity"));
        }
        let created = optional_time(&source["created_at"])?
            .or(optional_time(&source["completed_at"])?)
            .unwrap_or(self.bundle.captured_at);
        let source_digest = opt_pg_text(&source["manifest_sha256"])?
            .map(digest_text)
            .transpose()?;
        let mut details = source.clone();
        details["historical_backup"] = true.into();
        sqlx::query(
                    "INSERT INTO checklist.backup_generations (id,revision,state,created_at,completed_at,
                        manifest_sha256,applied_event_head,object_count,logical_bytes,pinned,details)
                     VALUES ($1,1,'historical',$2,$3,$4,$5,$6,$7,$8,$9)",
                ).bind(id).bind(created).bind(optional_time(&source["completed_at"])?)
                    .bind(source_digest.as_ref().map(|sha| &sha[..]))
                    .bind(source["applied_event_head"].as_i64()).bind(source["object_count"].as_i64())
                    .bind(source["logical_bytes"].as_i64()).bind(source["pinned"] == true)
                    .bind(&details).execute(&mut *db).await?;
        Ok(())
    }
}

pub(super) async fn read_metadata(
    db: &mut PgConnection,
    label: &str,
    key: &str,
) -> Result<Option<Value>> {
    let identity = crate::importer::canonical(&("metadata", [key]))?;
    let body: Option<Vec<u8>> = sqlx::query_scalar(
        "SELECT line FROM checklist.move_import_rows WHERE part=$1 AND identity=$2",
    )
    .bind(format!("records/metadata--{label}.ndjson"))
    .bind(identity)
    .fetch_optional(db)
    .await?;
    body.map(|raw| crate::importer::parse::<Line>(&raw).map(|mut row| row.body["value"].take()))
        .transpose()
}

async fn reserve(db: &mut PgConnection, id: &str) -> Result<()> {
    let uuid = Uuid::parse_str(id).map_err(|_| Error::Invalid("legacy command UUID"))?;
    let exact: bool = sqlx::query_scalar(
        "WITH seen AS (
            INSERT INTO pg_temp.move_receipt_names (id,name) VALUES ($1,$2)
            ON CONFLICT (id) DO UPDATE SET name=excluded.name
            WHERE move_receipt_names.name=excluded.name RETURNING id
         ), reserved AS (
            INSERT INTO checklist.legacy_command_ids SELECT id FROM seen ON CONFLICT DO NOTHING
         ) SELECT EXISTS (SELECT FROM seen)",
    )
    .bind(uuid)
    .bind(id)
    .fetch_one(db)
    .await?;
    if !exact {
        return Err(Error::Conflict("differently spelled legacy command UUID"));
    }
    Ok(())
}

#[derive(sqlx::FromRow)]
pub(super) struct Saved {
    pub digest: String,
    pub state: String,
    pub committed: bool,
    pub scope: Option<String>,
    method: Option<String>,
    incarnation: Uuid,
    pub result: Option<Value>,
    payload_id: Option<Uuid>,
}

pub(super) async fn read_receipt(
    db: &mut PgConnection,
    principal: &str,
    command: &str,
) -> Result<Option<Saved>> {
    let receipt: Option<Saved> = sqlx::query_as(
        "SELECT legacy_digest AS digest,state,semantic_committed AS committed,project_id::text AS scope,
                method,incarnation,result::jsonb AS result,payload_id
         FROM checklist.commands WHERE principal=$1 AND command_id=$2",
    ).bind(principal).bind(command).fetch_optional(&mut *db).await?;
    let Some(mut receipt) = receipt else {
        return Ok(None);
    };
    if let Some(payload) = receipt.payload_id {
        let bytes: Vec<u8> = sqlx::query_scalar(
            "SELECT string_agg(data,''::bytea ORDER BY ordinal) FROM checklist.payload_parts WHERE payload_id=$1",
        ).bind(payload).fetch_one(db).await?;
        receipt.result = Some(crate::importer::parse(&bytes)?);
    }
    Ok(Some(receipt))
}

pub(super) fn optional_time(value: &Value) -> Result<Option<OffsetDateTime>> {
    if value.is_null() {
        Ok(None)
    } else {
        timestamp(pg_text(value)?).map(Some)
    }
}
