use super::{ReceiptFields, Saved, optional_time, read_metadata, read_receipt, reserve};
use crate::importer::project::target::{ReadScalar as _, Target, WriteQuery as _};
use crate::importer::{
    Error, Importer, Result,
    bundle::{Bundle, Line},
    digest, digest_text, hex,
    project::{Page, opt_pg_text, pg_text},
};
use checklist_move_json::same_payload;
use serde_json::Value;
use sqlx::{Postgres, Transaction};
use time::OffsetDateTime;
use uuid::Uuid;

#[cfg(test)]
#[path = "operation_error_tests.rs"]
mod operation_error_tests;

impl Importer {
    pub(in crate::importer::project) async fn project_operations(
        &self,
        tx: &mut Transaction<'_, Postgres>,
    ) -> Result<()> {
        Page::new(self.bundle.metadata_path("command-operation:"))
            .each(tx, async |db, row| {
                project_operation(&mut Target::Live(db), &row, &self.bundle).await
            })
            .await
    }
}

pub(super) async fn project_operation(
    db: &mut Target<'_>,
    row: &Line,
    bundle: &Bundle,
) -> Result<()> {
    let source = &row.body["value"];
    let input = Operation::read(row, bundle.captured_at)?;
    let original = operation_parent(db, row, &input).await?;
    let (committed, successful) = operation_outcome(db, &input, row, &original, bundle).await?;
    let (state, interruption, uncertain) = saved_operation_state(input.state, source, successful)?;
    let private_slot = project_error_slot(db, source, &input).await?;
    if state == "failed" && interruption.is_none() && private_slot.is_none() {
        return Err(Error::Unproved("operation error receipt"));
    }
    let terminal = input.terminal;
    let finished = terminal.unwrap_or(bundle.captured_at);
    let deadline = if interruption.is_some() {
        optional_time(&source["error_expires_at"])?
            .or(terminal.and_then(|at| at.checked_add(time::Duration::days(30))))
    } else {
        None
    };
    let expires = optional_time(&source["result_expires_at"])?;
    input.update_command(db, expires, committed).await?;

    sqlx::query(include_str!("statements/project_operation_insert.sql"))
        .bind(input.id)
        .bind(input.principal)
        .bind(input.command)
        .bind(input.project)
        .bind(input.method)
        .bind(input.incarnation)
        .bind(input.intent_digest)
        .bind(state)
        .bind(uncertain)
        .bind(private_slot)
        .bind(interruption)
        .bind(deadline)
        .bind(input.scope)
        .bind(input.created)
        .bind(input.started)
        .bind(finished)
        .write(db)
        .await?;
    Ok(())
}

async fn operation_parent(db: &mut Target<'_>, row: &Line, input: &Operation<'_>) -> Result<Saved> {
    let Some(original) = read_receipt(db, input.principal, input.command).await? else {
        insert_anchor(db, row, input).await?;
        return Ok(input.anchor());
    };
    input.check_parent(&original)?;
    Ok(original)
}

async fn operation_outcome(
    db: &mut Target<'_>,
    input: &Operation<'_>,
    row: &Line,
    parent: &Saved,
    bundle: &Bundle,
) -> Result<(bool, bool)> {
    let proof = &row.body["backup_commit_proof"];
    if !proof.is_null() {
        validate_backup_commit(db, input, parent, proof, bundle.incarnation).await?;
        return Ok((true, true));
    }
    let same_success = input.state == "succeeded" && input.incarnation == bundle.incarnation;
    let committed = same_success
        && parent.committed
        && matches!(parent.state.as_str(), "succeeded" | "expired");
    // The attachment tombstone preserves status without asserting a semantic commit.
    let retired_read =
        same_success && input.method == "attachment_read" && parent.state == "expired";
    Ok((committed, committed || retired_read))
}

async fn validate_backup_commit(
    db: &mut Target<'_>,
    input: &Operation<'_>,
    parent: &Saved,
    proof: &Value,
    incarnation: Uuid,
) -> Result<()> {
    if input.method != "backup_create"
        || input.state != "failed"
        || input.incarnation != incarnation
        || parent.incarnation != input.incarnation
        || parse_uuid(&proof["source_incarnation"])? != incarnation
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
    let actual: bool = sqlx::query_scalar(include_str!(
        "statements/operation_committed_select_events.sql"
    ))
    .bind(event)
    .bind(input.principal)
    .bind(input.project)
    .bind(input.command)
    .bind(backup)
    .bind(manifest)
    .read_one(db, true)
    .await?;
    let generation = read_metadata(
        db,
        "backup-generation",
        &format!("backup-generation:{backup}"),
    )
    .await?
    .ok_or(Error::Unproved("backup commit generation"))?;
    let result_matches =
        committed_receipt(parent, &proof["receipt"], &proof["command_disposition"])?;
    if !actual
        || !result_matches
        || generation["operation_id"] != backup
        || generation["manifest_sha256"] != manifest
        || generation["state"] != "complete"
        || (!generation["incarnation"].is_null()
            && parse_uuid(&generation["incarnation"])? != incarnation)
    {
        return Err(Error::Conflict(
            "backup receipt, event or generation does not corroborate commit",
        ));
    }
    Ok(())
}

fn committed_receipt(parent: &Saved, receipt: &Value, disposition: &Value) -> Result<bool> {
    match (parent.state.as_str(), parent.result.as_ref()) {
        ("expired", _) => Ok(*disposition == "tombstoned" && receipt["pruned"] == true),
        ("succeeded", Some(result)) => Ok(same_payload(result, receipt)?),
        _ => Ok(false),
    }
}

pub(super) async fn check_error_identity(
    db: &mut Target<'_>,
    receipt: &ReceiptFields<'_>,
    original: &str,
) -> Result<()> {
    let operation_id = stable_uuid(receipt.principal, original);
    let key = format!("command-operation:{operation_id}");
    read_metadata(db, "command-operation:", &key)
        .await?
        .as_ref()
        .is_some_and(|source| proves_error_identity(receipt, original, operation_id, source))
        .then_some(())
        .ok_or(Error::Conflict("saved command identity"))
}

fn proves_error_identity(
    receipt: &ReceiptFields<'_>,
    original: &str,
    operation_id: Uuid,
    source: &Value,
) -> bool {
    let Some(intent) = source["digest"].as_str() else {
        return false;
    };
    original.len() == 36
        && Uuid::parse_str(original).is_ok()
        && digest_text(intent).is_ok()
        && receipt.state == "failed"
        && receipt.reported_command == Some(original)
        && source["operation_id"] == operation_id.to_string()
        && source["principal"] == receipt.principal
        && source["command_id"] == original
        && source["error_result_command_id"] == receipt.command
        && receipt.command == error_slot_id(receipt.principal, operation_id)
        && receipt.legacy_digest == error_slot_digest(intent)
}

fn error_slot_id(principal: &str, operation_id: Uuid) -> String {
    stable_uuid(principal, &format!("error:{operation_id}")).to_string()
}

fn error_slot_digest(intent: &str) -> String {
    hex(&digest(format!("operation-error:{intent}").as_bytes()))
}

async fn project_error_slot<'a>(
    db: &mut Target<'_>,
    source: &'a Value,
    input: &Operation<'_>,
) -> Result<Option<&'a str>> {
    let Some(slot) = opt_pg_text(&source["error_result_command_id"])? else {
        return Ok(None);
    };
    if slot != error_slot_id(input.principal, input.id) {
        return Err(Error::Conflict("operation error slot"));
    }
    let slot_digest = error_slot_digest(input.intent_digest);
    let retirement = optional_time(&source["error_expires_at"])?;
    if let Some(receipt) = read_receipt(db, input.principal, slot).await?
        && (receipt.digest != slot_digest
            || !valid_error_result(&receipt, input.command)
            || receipt
                .scope
                .as_deref()
                .is_some_and(|project| Some(project) != input.project))
    {
        return Err(Error::Conflict("operation error slot receipt"));
    }
    // A link can outlive its command body. A missing private receipt enters as expired.
    reserve(db, slot).await?;
    sqlx::query(include_str!(
        "statements/project_error_slot_insert_commands.sql"
    ))
    .bind(input.principal)
    .bind(slot)
    .bind(input.project)
    .bind(input.method)
    .bind(slot_digest)
    .bind(input.incarnation)
    .bind(retirement)
    .write(db)
    .await?;
    Ok(Some(slot))
}

fn valid_error_result(receipt: &Saved, original: &str) -> bool {
    match receipt.state.as_str() {
        "failed" => receipt
            .result
            .as_ref()
            .is_some_and(|result| result["command_id"] == original),
        "expired" => receipt.committed,
        _ => false,
    }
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
    started: Option<OffsetDateTime>,
}

impl<'a> Operation<'a> {
    fn read(row: &'a Line, captured: OffsetDateTime) -> Result<Self> {
        let source = &row.body["value"];
        let principal = pg_text(&source["principal"])?;
        let command = pg_text(&source["command_id"])?;
        let intent_digest = pg_text(&source["digest"])?;
        digest_text(intent_digest)?;
        let operation = stable_uuid(principal, command);
        if command.len() != 36
            || Uuid::parse_str(command).is_err()
            || pg_text(&source["operation_id"])? != operation.to_string()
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
            .unwrap_or(captured);
        let started = optional_time(&source["started_at"])?;
        Ok(Self {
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
            started,
        })
    }

    async fn update_command(
        &self,
        db: &mut Target<'_>,
        expires: Option<OffsetDateTime>,
        committed: bool,
    ) -> Result<()> {
        sqlx::query(include_str!(
            "statements/update_command_update_commands.sql"
        ))
        .bind(self.principal)
        .bind(self.command)
        .bind(self.method)
        .bind(self.project)
        .bind(self.incarnation)
        .bind(expires)
        .bind(committed)
        .write(db)
        .await?;
        Ok(())
    }

    fn anchor(&self) -> Saved {
        Saved {
            digest: self.intent_digest.into(),
            state: "accepted".into(),
            committed: false,
            scope: self.project.map(str::to_owned),
            method: Some(self.method.into()),
            incarnation: self.incarnation,
            result: None,
            result_json: None,
        }
    }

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

async fn insert_anchor(db: &mut Target<'_>, row: &Line, input: &Operation<'_>) -> Result<()> {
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
    sqlx::query(include_str!("statements/insert_anchor_insert_commands.sql"))
        .bind(input.principal)
        .bind(input.command)
        .bind(input.project)
        .bind(input.method)
        .bind(input.intent_digest)
        .bind(input.incarnation)
        .bind(input.created)
        .bind(input.terminal)
        .write(db)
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

fn saved_operation_state<'a>(
    state: &str,
    source: &'a Value,
    successful: bool,
) -> Result<(&'static str, Option<&'a str>, bool)> {
    if successful {
        return Ok(("succeeded", None, false));
    }
    Ok(match state {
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
    })
}
