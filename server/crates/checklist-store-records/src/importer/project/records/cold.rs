use super::{Record, opt_pg_text, pg_text, split};
use crate::importer::project::{
    sql_json,
    target::{ReadScalar as _, Target, WriteQuery as _},
};
use crate::importer::{
    Error, Importer, Result, digest_text,
    project::{Page, receipts::legacy_expiry},
};
use checklist_move_json as wire;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn manifest(db: &mut Target<'_>, record: &Record<'_>) -> Result<()> {
    let row = record.body;
    let digest = digest_text(pg_text(&row["digest"])?)?;
    let (inline, payload) = split(db, row).await?;
    sqlx::query(include_str!("statements/manifest_insert.sql"))
        .bind(record.project)
        .bind(record.id)
        .bind(record.revision)
        .bind(pg_text(&row["task_id"])?)
        .bind(opt_pg_text(&row["attempt_id"])?)
        .bind(&digest[..])
        .bind(
            row["acceptance_revision"]
                .as_i64()
                .ok_or(Error::Unproved("manifest acceptance revision"))?,
        )
        .bind(row["policy_revision"].as_i64())
        .bind(super::optional_time(&row["created_at"])?)
        .bind(inline)
        .bind(payload)
        .write(db)
        .await?;
    if let Some(contributors) = row["contributors"].as_array() {
        for (ordinal, contributor) in contributors.iter().enumerate() {
            sqlx::query(
                "INSERT INTO checklist.manifest_contributors (project_id,manifest_id,ordinal,principal,
                    session_id,execution_domain,snapshot) VALUES ($1,$2,$3,$4,$5,$6,$7)",
            ).bind(record.project).bind(record.id).bind(ordinal as i32)
                .bind(opt_pg_text(&contributor["principal"])?).bind(opt_pg_text(&contributor["session_id"])?)
                .bind(opt_pg_text(&contributor["execution_domain"])?).bind(sql_json(contributor))
                .write(db).await?;
        }
    }
    Ok(())
}

pub(super) async fn membership(db: &mut Target<'_>, record: &Record<'_>) -> Result<()> {
    let row = record.body;
    let triage = pg_text(&row["triage_id"])?;
    let task = pg_text(&row["task_id"])?;
    let source = load_exit(db, record.id).await?;
    let empty = Value::Null;
    let exit = source.as_ref().unwrap_or(&empty);
    if !exit.is_null()
        && (exit["project_id"].as_str() != record.project
            || exit["triage_id"] != triage
            || exit["task_id"] != task)
    {
        return Err(Error::Conflict("Triage membership exit scope"));
    }
    let details = json!({"interval":row,"exit":exit});
    sqlx::query(include_str!("statements/membership_insert.sql"))
        .bind(record.project)
        .bind(record.id)
        .bind(record.revision)
        .bind(triage)
        .bind(task)
        .bind(super::optional_time(&row["joined_at"])?)
        .bind(super::optional_time(&exit["exited_at"])?)
        .bind(opt_pg_text(&exit["id"])?)
        .bind(opt_pg_text(&exit["reason"])?)
        .bind(opt_pg_text(&row["actor"])?)
        .bind(sql_json(&details))
        .write(db)
        .await?;
    Ok(())
}

// The exit family is small. Build the lookup once while staging its typed data.
async fn load_exit(db: &mut Target<'_>, interval: &str) -> Result<Option<Value>> {
    if let Some(source) = db.source() {
        return Ok(source
            .find("triage_membership_exit", interval)?
            .map(|mut row| row.body["data"].take()));
    }
    let rows: Vec<String> = sqlx::query_scalar(
        "SELECT d::text FROM pg_temp.move_membership_exits WHERE interval=$1 LIMIT 2",
    )
    .bind(interval)
    .read_all(db)
    .await?;
    if rows.len() > 1 {
        return Err(Error::Conflict("duplicate Triage interval exit"));
    }
    rows.first()
        .map(|text| wire::decode_value(text).map_err(Error::Invalid))
        .transpose()
}

impl Importer {
    pub(in crate::importer::project) async fn project_orchestrations(
        &self,
        db: &mut PgConnection,
    ) -> Result<()> {
        let mismatched: bool = sqlx::query_scalar(include_str!("../sql/membership_projection.sql"))
            .fetch_one(&mut *db)
            .await?;
        if mismatched {
            return Err(Error::Conflict("Triage membership projection"));
        }
        sqlx::query(include_str!("../sql/orchestration_history.sql"))
            .bind(self.bundle.captured_at)
            .execute(&mut *db)
            .await?;
        Ok(())
    }

    pub(super) async fn prepare_memberships(&self, db: &mut PgConnection) -> Result<()> {
        sqlx::query("CREATE TEMP TABLE move_membership_exits (interval text PRIMARY KEY,d jsonb NOT NULL) ON COMMIT DROP")
            .execute(&mut *db).await?;
        Page::new("records/records--triage_membership_exit.ndjson")
            .each(db, async |db, row| {
                prepare_exit(&mut Target::Live(db), &row.body["data"]).await
            })
            .await
    }
}

pub(super) async fn cold(db: &mut Target<'_>, family: &str, source: &Record<'_>) -> Result<()> {
    let sql = match family {
        "review_request" => include_str!("../sql/review_request.sql"),
        "review" => include_str!("../sql/review.sql"),
        "finding" => include_str!("../sql/finding.sql"),
        "batch" => include_str!("../sql/batch.sql"),
        "import_record" => include_str!("../sql/import_record.sql"),
        "direction_disposition" => include_str!("../sql/direction.sql"),
        "handoff" => include_str!("../sql/handoff.sql"),
        "recipient_target" => include_str!("../sql/recipient_target.sql"),
        _ => unreachable!("closed list of typed mappings"),
    };
    let query = sqlx::query(sql)
        .bind(source.id)
        .bind(source.project)
        .bind(source.revision)
        .bind(source.ordinal)
        .bind(sql_json(source.body))
        .bind(family);
    let query = if family == "recipient_target" {
        query.bind(legacy_expiry(&source.body["expires_at"])?)
    } else {
        query
    };
    if family == "batch" {
        if !query.returning(db).await? {
            return Err(Error::Unproved("same-project typed record"));
        }
    } else if query.write(db).await? != 1 {
        return Err(Error::Unproved("same-project typed record"));
    }
    Ok(())
}

pub(super) async fn prepare_exit(db: &mut Target<'_>, details: &Value) -> Result<()> {
    sqlx::query("INSERT INTO pg_temp.move_membership_exits (interval,d) VALUES ($1,$2)")
        .bind(pg_text(&details["membership_id"])?)
        .bind(sql_json(details))
        .write(db)
        .await?;
    Ok(())
}
