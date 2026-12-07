use super::target::{ReadScalar as _, Target, WriteQuery as _};
use super::{Page, opt_pg_text, pg_text, source_row, split};
use crate::importer::project::sql_json;
use crate::importer::{
    Error, Importer, Result,
    bundle::{Bundle, Line, timestamp},
    digest_text,
};
use checklist_move_json as wire;
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use std::collections::HashSet;
use time::OffsetDateTime;
use uuid::Uuid;

fn receipt_ordinal(row: &Line, ordinals: &mut HashSet<i64>) -> Result<i64> {
    let ordinal = row
        .ordinal()
        .map_err(Error::Invalid)?
        .ok_or(Error::Invalid("legacy command source ordinal"))?;
    if !ordinals.insert(ordinal) {
        return Err(Error::Conflict("duplicate legacy command source ordinal"));
    }
    Ok(ordinal)
}

mod operations;
mod retention;

pub(super) use retention::Marks;

impl Importer {
    pub(super) async fn project_receipts(&self, tx: &mut Transaction<'_, Postgres>) -> Result<()> {
        let marks = Marks::read(&mut Target::Live(tx)).await?;
        sqlx::query(
            "CREATE TEMP TABLE move_receipt_names (id uuid PRIMARY KEY,name text COLLATE \"C\" NOT NULL)
             ON COMMIT DROP",
        ).execute(&mut **tx).await?;
        let mut command_ordinals = HashSet::new();
        for path in self
            .bundle
            .families
            .iter()
            .filter(|f| f.table == "commands")
            .filter_map(|f| f.path.as_deref())
        {
            Page::new(path)
                .each(tx, async |db, row| {
                    project_receipt(
                        &mut Target::Live(db),
                        &row,
                        &marks,
                        &mut command_ordinals,
                        self.bundle.incarnation,
                    )
                    .await
                })
                .await?;
        }
        Ok(())
    }

    pub(super) async fn project_backup_history(&self, db: &mut PgConnection) -> Result<()> {
        Page::new(self.bundle.metadata_path("backup-generation:"))
            .each(db, async |db, row| {
                project_backup_generation(&mut Target::Live(db), &row, self.bundle.captured_at)
                    .await
            })
            .await?;
        Page::new(self.bundle.metadata_path("backup-historical-catalog:"))
            .each(db, async |db, row| {
                project_backup_catalog(&mut Target::Live(db), &row).await
            })
            .await
    }
}

pub(super) async fn project_receipt(
    target: &mut Target<'_>,
    row: &Line,
    marks: &Marks,
    ordinals: &mut HashSet<i64>,
    incarnation: Uuid,
) -> Result<()> {
    let ordinal = receipt_ordinal(row, ordinals)?;
    let source = ReceiptFields::read(row)?;
    if let Some(original) = source.reported_command.filter(|id| *id != source.command) {
        operations::check_error_identity(target, &source, original).await?;
    }
    reserve(target, source.command).await?;
    let (inline, parts, deadline) = if source.expired {
        (None, None, None)
    } else {
        let deadline = marks.deadline(Some(ordinal))?;
        let (inline, parts) = split(target, source.result).await?;
        (inline, parts, deadline)
    };
    sqlx::query(include_str!(
        "statements/project_receipt_insert_commands.sql"
    ))
    .bind(source.principal)
    .bind(source.command)
    .bind(source.scope)
    .bind(source.method)
    .bind(source.legacy_digest)
    .bind(incarnation)
    .bind(source.state)
    .bind(inline)
    .bind(parts)
    .bind(source.outcome)
    .bind(source.committed)
    .bind(deadline)
    .write(target)
    .await
    .map(|_| ())
}

struct ReceiptFields<'a> {
    command: &'a str,
    principal: &'a str,
    reported_command: Option<&'a str>,
    result: &'a Value,
    scope: Option<&'a str>,
    method: Option<&'a str>,
    legacy_digest: &'a str,
    outcome: Option<&'a str>,
    expired: bool,
    state: &'static str,
    committed: bool,
}

impl<'a> ReceiptFields<'a> {
    fn read(row: &'a Line) -> Result<Self> {
        let command = pg_text(&row.key[1])?;
        let principal = pg_text(&row.key[0])?;
        let result = &row.body["result"];
        let scope = opt_pg_text(&result["project_id"])?;
        let method = opt_pg_text(&result["method"])?;
        let reported_command = opt_pg_text(&result["command_id"])?;
        let legacy_digest = pg_text(&row.body["legacy_digest"])?;
        let outcome = opt_pg_text(&result["error"]["code"])?;
        let expired = row.disposition == "tombstoned";
        let pruned = result["pruned"] == true;
        let retired_read = result["attachment_read_expired"] == true;
        if expired && (reported_command.is_some() || pruned == retired_read) {
            return Err(Error::Unproved("legacy command tombstone marker"));
        }
        let (state, committed) = if expired {
            ("expired", pruned)
        } else if outcome.is_some() {
            ("failed", false)
        } else {
            ("succeeded", true)
        };
        if !expired && !result["error"].is_null() && outcome.is_none() {
            return Err(Error::Unproved("legacy error receipt code"));
        }
        Ok(Self {
            command,
            principal,
            reported_command,
            result,
            scope,
            method,
            legacy_digest,
            outcome,
            expired,
            state,
            committed,
        })
    }
}

fn saved_source_receipt(source: ReceiptFields<'_>, incarnation: Uuid) -> Saved {
    Saved {
        digest: source.legacy_digest.into(),
        state: source.state.into(),
        committed: source.committed,
        scope: source.scope.map(str::to_owned),
        method: source.method.map(str::to_owned),
        incarnation,
        result: (!source.expired).then(|| source.result.clone()),
        result_json: None,
    }
}

pub(super) async fn check_metadata(
    target: &mut Target<'_>,
    family: &str,
    row: &Line,
    bundle: &Bundle,
) -> Result<()> {
    match family {
        "backup-generation:" => project_backup_generation(target, row, bundle.captured_at).await,
        "backup-historical-catalog:" => project_backup_catalog(target, row).await,
        "command_retention_marks" => Marks::parse(&row.body["value"]).map(|_| ()),
        "command-operation:" => operations::project_operation(target, row, bundle).await,
        _ => Ok(()),
    }
}

async fn project_backup_generation(
    db: &mut Target<'_>,
    row: &Line,
    captured_at: OffsetDateTime,
) -> Result<()> {
    let id = pg_text(&row.key[0])?
        .strip_prefix("backup-generation:")
        .ok_or(Error::Invalid("backup generation key"))?;
    let source = &row.body["value"];
    if source["operation_id"] != id {
        return Err(Error::Conflict("backup generation identity"));
    }
    let created = optional_time(&source["created_at"])?
        .or(optional_time(&source["completed_at"])?)
        .unwrap_or(captured_at);
    let source_digest = opt_pg_text(&source["manifest_sha256"])?
        .map(digest_text)
        .transpose()?;
    let mut details = source.clone();
    details["historical_backup"] = true.into();
    sqlx::query(include_str!(
        "statements/project_backup_generation_insert.sql"
    ))
    .bind(id)
    .bind(created)
    .bind(optional_time(&source["completed_at"])?)
    .bind(source_digest.as_ref().map(|sha| &sha[..]))
    .bind(source["applied_event_head"].as_i64())
    .bind(source["object_count"].as_i64())
    .bind(source["logical_bytes"].as_i64())
    .bind(source["pinned"] == true)
    .bind(sql_json(&details))
    .write(db)
    .await?;
    Ok(())
}

async fn project_backup_catalog(db: &mut Target<'_>, row: &Line) -> Result<()> {
    let key = pg_text(&row.key[0])?;
    let body = &row.body["value"];
    if !key.starts_with("backup-historical-catalog:") || !body.is_object() {
        return Err(Error::Invalid("historical backup catalog receipt"));
    }
    let (inline, payload) = split(db, body).await?;
    sqlx::query(
        "INSERT INTO checklist.internal_receipts (id,family,revision,state,details,payload_id)
         VALUES ($1,'legacy_backup_catalog',1,'historical',COALESCE($2,'{}'::jsonb),$3)",
    )
    .bind(key)
    .bind(inline)
    .bind(payload)
    .write(db)
    .await?;
    Ok(())
}

pub(super) async fn read_metadata(
    db: &mut Target<'_>,
    label: &str,
    key: &str,
) -> Result<Option<Value>> {
    Ok(source_row(db, "metadata", label, key)
        .await?
        .map(|mut row| row.body["value"].take()))
}

async fn reserve(db: &mut Target<'_>, id: &str) -> Result<()> {
    let uuid = Uuid::parse_str(id).map_err(|_| Error::Invalid("legacy command UUID"))?;
    let dry_exact = db
        .source()
        .is_none_or(|source| source.reserve_command(uuid, id));
    let exact: bool = sqlx::query_scalar(include_str!(
        "statements/reserve_with_move_receipt_names.sql"
    ))
    .bind(uuid)
    .bind(id)
    .read_one(db, dry_exact)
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
    #[sqlx(skip)]
    pub result: Option<Value>,
    result_json: Option<String>,
}

pub(super) async fn read_receipt(
    db: &mut Target<'_>,
    principal: &str,
    command: &str,
) -> Result<Option<Saved>> {
    if let Some(source) = db.source() {
        let incarnation = source.bundle.incarnation;
        let Some(row) = source.command(principal, command)? else {
            return Ok(None);
        };
        let fields = ReceiptFields::read(&row)?;
        return Ok(Some(saved_source_receipt(fields, incarnation)));
    }
    let receipt = sqlx::query_as(include_str!("statements/read_receipt_select_commands.sql"))
        .bind(principal)
        .bind(command)
        .fetch_optional(db.live().expect("live move source"))
        .await?;
    receipt
        .map(|mut receipt: Saved| {
            receipt.result = receipt
                .result_json
                .take()
                .as_deref()
                .map(wire::decode_value)
                .transpose()?;
            Ok(receipt)
        })
        .transpose()
}

pub(super) fn optional_time(value: &Value) -> Result<Option<OffsetDateTime>> {
    if value.is_null() {
        Ok(None)
    } else {
        timestamp(pg_text(value)?).map(Some)
    }
}

/// These Swift records stored Date.timeIntervalSince1970. Their JSON details
/// keep the original decimal token. Only the typed expiry is rounded.
pub(super) fn legacy_expiry(value: &Value) -> Result<Option<OffsetDateTime>> {
    let Some(seconds) = value.as_f64() else {
        return optional_time(value);
    };
    if !seconds.is_finite() {
        return Err(Error::Invalid("legacy expiry timestamp"));
    }
    let micros = (seconds * 1_000_000.0).round() as i128;
    OffsetDateTime::from_unix_timestamp_nanos(micros.saturating_mul(1000))
        .map(Some)
        .map_err(|_| Error::Invalid("legacy expiry timestamp"))
}

#[cfg(test)]
mod tests {
    use super::{Error, HashSet, Line, ReceiptFields, receipt_ordinal};
    use serde_json::{Value, json};

    #[test]
    fn command_row_ids_are_unique_within_their_own_namespace() {
        let mut seen = HashSet::new();
        let mut row = Line {
            key: Vec::new(),
            revision: Value::Null,
            disposition: "retained".into(),
            source_ordinal: json!("4"),
            source_epic_payload: Value::Null,
            body: Value::Null,
        };
        let record_order = 4;
        assert_eq!(receipt_ordinal(&row, &mut seen).unwrap(), record_order);
        row.disposition = "tombstoned".into();
        assert!(matches!(
            receipt_ordinal(&row, &mut seen),
            Err(Error::Conflict("duplicate legacy command source ordinal"))
        ));
    }

    #[test]
    fn tombstone_marker_distinguishes_attachment_expiry_from_proved_prune() {
        let mut row = Line {
            key: vec![json!("owner"), json!("command")],
            revision: Value::Null,
            disposition: "tombstoned".into(),
            source_ordinal: json!("1"),
            source_epic_payload: Value::Null,
            body: json!({"legacy_digest": "1".repeat(64)}),
        };
        for (result, expected) in [
            (json!({"pruned":true}), Some(true)),
            (json!({"attachment_read_expired":true}), Some(false)),
            (json!({}), None),
            (json!({"pruned":true, "command_id":"command"}), None),
            (json!({"pruned":true, "attachment_read_expired":true}), None),
        ] {
            row.body["result"] = result;
            assert_eq!(
                ReceiptFields::read(&row).map(|receipt| (receipt.state, receipt.committed)),
                expected
                    .map(|committed| ("expired", committed))
                    .ok_or(Error::Unproved("legacy command tombstone marker"))
            );
        }
    }
}
