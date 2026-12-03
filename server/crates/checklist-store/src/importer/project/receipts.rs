use super::{Page, opt_pg_text, pg_text, split};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Line, timestamp},
    digest, digest_text, hex,
};
use serde_json::Value;
use sqlx::{PgConnection, Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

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
            let mut page = Page::new(path);
            while let Some(lines) = page.next(tx).await? {
                for row in lines {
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
                }
            }
        }
        Ok(())
    }

    pub(super) async fn project_backup_history(&self, db: &mut PgConnection) -> Result<()> {
        let mut page = Page::new("records/metadata--backup-generation.ndjson");
        while let Some(rows) = page.next(db).await? {
            for row in rows {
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
            }
        }
        Ok(())
    }

    pub(super) async fn project_operations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<()> {
        let mut page = Page::new("records/metadata--command-operation.ndjson");
        while let Some(lines) = page.next(tx).await? {
            for row in lines {
                self.project_operation(tx, &row).await?;
            }
        }
        Ok(())
    }

    async fn project_operation(&self, db: &mut PgConnection, row: &Line) -> Result<()> {
        let source = &row.body["value"];
        let principal = pg_text(&source["principal"])?;
        let command = pg_text(&source["command_id"])?;
        let intent_digest = pg_text(&source["digest"])?;
        digest_text(intent_digest)?;
        let operation = stable_uuid(principal, command);
        if pg_text(&source["operation_id"])? != operation.to_string()
            || pg_text(&row.key[0])? != format!("command-operation:{operation}")
        {
            return Err(Error::Conflict("operation identity"));
        }
        let method = pg_text(&source["method"])?;
        let project = opt_pg_text(&source["project_id"])?;
        let incarnation = parse_uuid(&source["incarnation"])?;
        let scope = if source["purge_uses_store_epoch"] == true || project.is_none() {
            "store"
        } else {
            "project"
        };
        let state = pg_text(&source["state"])?;
        let terminal = optional_time(&source["finished_at"])?;
        let created = optional_time(&source["created_at"])?
            .or(terminal)
            .unwrap_or(self.bundle.captured_at);
        let started = optional_time(&source["started_at"])?;
        let input = Operation {
            id: operation,
            principal,
            command,
            intent_digest,
            method,
            project,
            incarnation,
            scope,
            state,
            terminal,
            created,
        };
        let mut receipt = read_receipt(db, principal, command).await?;
        if receipt.is_none() {
            insert_anchor(db, row, &input).await?;
            receipt = read_receipt(db, principal, command).await?;
        }
        let original = receipt.ok_or(Error::Unproved("operation command parent"))?;
        input.check_parent(&original)?;
        let committed = self.operation_committed(db, &input, row, &original).await?;
        let (state, interruption, uncertain) = if committed {
            ("succeeded", None, false)
        } else {
            match state {
                "queued" | "running" => (
                    "failed",
                    Some("OPERATION_RESTORED"),
                    state == "running" || source["outcome_unknown"] == true,
                ),
                "failed" => {
                    let code = match source["error"]["code"].as_str() {
                        Some(code @ ("OPERATION_INTERRUPTED" | "OPERATION_RESTORED")) => Some(code),
                        Some(_) if source["error_result_command_id"].is_null() => {
                            return Err(Error::Unproved(
                                "inline terminal method envelope has no typed target code",
                            ));
                        }
                        _ => None,
                    };
                    ("failed", code, source["outcome_unknown"] == true)
                }
                "succeeded" => {
                    return Err(Error::Unproved("operation's original terminal success"));
                }
                _ => return Err(Error::Invalid("operation state")),
            }
        };
        let private_slot = self.project_error_slot(db, source, &input).await?;
        if state == "failed" && interruption.is_none() && private_slot.is_none() {
            return Err(Error::Unproved("operation error receipt"));
        }
        let finished = terminal.unwrap_or(self.bundle.captured_at);
        let deadline = if interruption.is_some() {
            Some(
                optional_time(&source["error_expires_at"])?
                    .unwrap_or(finished + time::Duration::days(30)),
            )
        } else {
            None
        };
        let expires = optional_time(&source["result_expires_at"])?;
        sqlx::query(
            "UPDATE checklist.commands SET method=$3,project_id=$4,incarnation=$5,
                      replay_until=COALESCE($6,replay_until),
                      semantic_committed=CASE WHEN state='expired' THEN $7 ELSE semantic_committed END
             WHERE principal=$1 AND command_id=$2",
        ).bind(principal).bind(command).bind(method).bind(project).bind(incarnation)
            .bind(expires).bind(committed).execute(&mut *db).await?;

        sqlx::query(
            "INSERT INTO checklist.operations
                (id,principal,command_id,project_id,revision,method,incarnation,legacy_intent_digest,
                 state,outcome_unknown,error_command_id,interruption_code,interruption_replay_until,
                 removal_scope,created_at,started_at,terminal_at)
             VALUES ($1,$2,$3,$4,1,$5,$6,$7,$8,$9,$10,$11,$12,$13,$14,$15,$16)",
        ).bind(operation).bind(principal).bind(command).bind(project).bind(method)
            .bind(incarnation).bind(intent_digest).bind(state).bind(uncertain).bind(private_slot)
            .bind(interruption).bind(deadline).bind(input.scope).bind(created).bind(started).bind(finished)
            .execute(db).await?;
        Ok(())
    }

    async fn operation_committed(
        &self,
        db: &mut PgConnection,
        input: &Operation<'_>,
        row: &Line,
        parent: &Saved,
    ) -> Result<bool> {
        let proof = &row.body["backup_commit_proof"];
        if input.method == "backup_create" && input.state == "failed" && !proof.is_null() {
            if input.incarnation != self.bundle.incarnation
                || parent.incarnation != input.incarnation
                || parse_uuid(&proof["source_incarnation"])? != self.bundle.incarnation
                || proof["method"] != "backup_create"
                || proof["semantic_commit"] != true
                || proof["principal"] != input.principal
                || proof["command_id"] != input.command
                || proof["intent_digest"] != input.intent_digest
                || proof["project_id"].as_str() != input.project
            {
                return Err(Error::Conflict(
                    "backup commit proof belongs to another intent or incarnation",
                ));
            }
            let backup = pg_text(&proof["backup_id"])?;
            let manifest = pg_text(&proof["manifest_sha256"])?;
            digest_text(manifest)?;
            let event = pg_text(&proof["event_id"])?;
            let actual: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT FROM checklist.events WHERE id=$1 AND kind='backup_created'
                 AND actor=$2 AND project_id::text IS NOT DISTINCT FROM $3 AND payload->>'command_id'=$4
                 AND payload->>'operation_id'=$5 AND payload->>'manifest_sha256'=$6)",
            ).bind(event).bind(input.principal).bind(input.project).bind(input.command)
                .bind(backup).bind(manifest).fetch_one(&mut *db).await?;
            let generation = read_metadata(
                db,
                "backup-generation",
                &format!("backup-generation:{backup}"),
            )
            .await?
            .ok_or(Error::Unproved("backup commit generation"))?;
            let result_matches = if parent.state == "expired" {
                proof["command_disposition"] == "tombstoned" && proof["receipt"]["pruned"] == true
            } else {
                parent.result.as_ref() == Some(&proof["receipt"]) && parent.state == "succeeded"
            };
            if !actual
                || !result_matches
                || generation["operation_id"] != backup
                || generation["manifest_sha256"] != manifest
                || generation["state"] != "complete"
                || (!generation["incarnation"].is_null()
                    && parse_uuid(&generation["incarnation"])? != self.bundle.incarnation)
            {
                return Err(Error::Conflict(
                    "backup receipt, event or generation does not corroborate commit",
                ));
            }
            return Ok(true);
        }
        Ok(input.state == "succeeded"
            && input.incarnation == self.bundle.incarnation
            && parent.committed
            && matches!(parent.state.as_str(), "succeeded" | "expired"))
    }

    async fn project_error_slot<'a>(
        &self,
        db: &mut PgConnection,
        source: &'a Value,
        input: &Operation<'_>,
    ) -> Result<Option<&'a str>> {
        let slot = opt_pg_text(&source["error_result_command_id"])?;
        let Some(slot) = slot else {
            return Ok(None);
        };
        if slot != stable_uuid(input.principal, &format!("error:{}", input.id)).to_string() {
            return Err(Error::Conflict("operation error slot"));
        }
        let slot_digest = hex(&digest(
            format!("operation-error:{}", input.intent_digest).as_bytes(),
        ));
        let retirement = optional_time(&source["error_expires_at"])?;
        if let Some(receipt) = read_receipt(db, input.principal, slot).await? {
            if receipt.digest != slot_digest
                || !matches!(receipt.state.as_str(), "failed" | "expired")
                || receipt
                    .scope
                    .as_deref()
                    .is_some_and(|project| Some(project) != input.project)
            {
                return Err(Error::Conflict("operation error slot receipt"));
            }
            sqlx::query(
                "UPDATE checklist.commands SET receipt_kind='operation_error',project_id=$3,method=$4,
                    incarnation=$5,semantic_committed=false,replay_until=COALESCE($6,replay_until)
                 WHERE principal=$1 AND command_id=$2",
            ).bind(input.principal).bind(slot).bind(input.project).bind(input.method).bind(input.incarnation)
                .bind(retirement).execute(&mut *db).await?;
        } else {
            // A prior private link can survive retirement of its command body.
            // Preserve that identity as expired. It never becomes public replay.
            reserve(db, slot).await?;
            sqlx::query(
                "INSERT INTO checklist.commands (principal,command_id,project_id,method,legacy_digest,incarnation,
                    state,receipt_kind,replay_until)
                 VALUES ($1,$2,$3,$4,$5,$6,'expired','operation_error',$7)",
            ).bind(input.principal).bind(slot).bind(input.project).bind(input.method).bind(slot_digest)
                .bind(input.incarnation).bind(retirement).execute(&mut *db).await?;
        }
        Ok(Some(slot))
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

struct Operation<'a> {
    id: Uuid,
    principal: &'a str,
    command: &'a str,
    intent_digest: &'a str,
    method: &'a str,
    project: Option<&'a str>,
    incarnation: Uuid,
    scope: &'a str,
    state: &'a str,
    terminal: Option<OffsetDateTime>,
    created: OffsetDateTime,
}

impl Operation<'_> {
    fn check_parent(&self, parent: &Saved) -> Result<()> {
        if parent.digest != self.intent_digest
            || parent
                .scope
                .as_deref()
                .is_some_and(|id| Some(id) != self.project)
            || parent
                .method
                .as_deref()
                .is_some_and(|method| method != self.method)
        {
            return Err(Error::Conflict("operation command parent"));
        }
        Ok(())
    }
}

async fn insert_anchor(db: &mut PgConnection, row: &Line, input: &Operation<'_>) -> Result<()> {
    let proof = &row.body["command_anchor"];
    if proof["principal"] != input.principal
        || proof["command_id"] != input.command
        || proof["intent_digest"] != input.intent_digest
        || proof["method"] != input.method
        || proof["operation_id"] != input.id.to_string()
        || proof["project_id"].as_str() != input.project
        || parse_uuid(&proof["source_incarnation"])? != input.incarnation
        || proof["semantic_commit"] != false
    {
        return Err(Error::Unproved("exact operation command anchor"));
    }
    reserve(db, input.command).await?;
    sqlx::query(
        "INSERT INTO checklist.commands (principal,command_id,project_id,method,legacy_digest,
             incarnation,admitted_at,terminal_at,state,semantic_committed)
         VALUES ($1,$2,$3,$4,$5,$6,$7,$8,'accepted',false)",
    )
    .bind(input.principal)
    .bind(input.command)
    .bind(input.project)
    .bind(input.method)
    .bind(input.intent_digest)
    .bind(input.incarnation)
    .bind(input.created)
    .bind(input.terminal)
    .execute(db)
    .await?;
    Ok(())
}

fn parse_uuid(value: &Value) -> Result<Uuid> {
    Uuid::parse_str(pg_text(value)?).map_err(|_| Error::Invalid("source UUID"))
}

fn stable_uuid(principal: &str, key: &str) -> Uuid {
    let proof = digest(format!("{principal}\0{key}").as_bytes());
    Uuid::from_bytes(proof[..16].try_into().expect("UUID length"))
}

pub(super) fn optional_time(value: &Value) -> Result<Option<OffsetDateTime>> {
    if value.is_null() {
        Ok(None)
    } else {
        timestamp(pg_text(value)?).map(Some)
    }
}
