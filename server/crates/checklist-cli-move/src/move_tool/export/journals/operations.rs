use super::super::{
    Result,
    capture::{is_digest, metadata},
    projection::{command_body, command_shape, is_pruned, parse},
    refusal, sha256,
    sqlite::Database,
};
use super::required;
use serde_json::{Value, json};
use uuid::Uuid;

pub(super) fn command_receipt(
    db: &Database<'_>,
    principal: &str,
    id: &str,
) -> Result<Option<(String, Value)>> {
    let mut rows =
        db.query("SELECT digest,result FROM commands WHERE principal=?1 AND command_id=?2")?;
    rows.bind(1, principal)?;
    rows.bind(2, id)?;
    rows.next()?
        .map(|row| -> Result<_> { Ok((row.text(0)?.to_owned(), parse(row.text(1)?)?)) })
        .transpose()
}

#[derive(Default)]
pub(in super::super) struct OperationEvidence {
    pub(in super::super) backup_commit_proof: Option<Value>,
    pub(in super::super) command_anchor: Option<Value>,
}

/// Preserve a source operation even when acceptance reserved the original
/// command in metadata and execution never inserted a commands row.
pub(in super::super) fn operation_evidence(
    db: &Database<'_>,
    key: &str,
    value: &Value,
    incarnation: Uuid,
) -> Result<OperationEvidence> {
    let operation = Operation::read(key, value)?;
    operation.verify_error_slot(db, value)?;
    let Operation {
        id,
        principal,
        command,
        digest,
        observed_incarnation,
        method,
        project,
    } = operation;
    let Some(original_digest) = command_digest(db, principal, command)? else {
        return Ok(OperationEvidence {
            command_anchor: Some(json!({"principal":principal,"command_id":command,
                "operation_id":id,"intent_digest":digest,"method":method,"project_id":project,
                "source_incarnation":observed_incarnation,"semantic_commit":false})),
            backup_commit_proof: None,
        });
    };
    if original_digest != digest
        || Uuid::parse_str(observed_incarnation).ok() != Some(incarnation)
        || method != "backup_create"
        || value["state"] != "failed"
    {
        return Ok(OperationEvidence::default());
    }
    backup_proof(db, &operation, incarnation)
}

struct Operation<'a> {
    id: &'a str,
    principal: &'a str,
    command: &'a str,
    digest: &'a str,
    observed_incarnation: &'a str,
    method: &'a str,
    project: Option<&'a str>,
}

impl<'a> Operation<'a> {
    fn read(key: &'a str, value: &'a Value) -> Result<Self> {
        let id = key
            .strip_prefix("command-operation:")
            .ok_or_else(|| refusal("invalid operation metadata key"))?;
        let principal = required(value, "principal")?;
        let command = required(value, "command_id")?;
        let digest = required(value, "digest")?;
        let observed_incarnation = required(value, "incarnation")?;
        let method = required(value, "method")?;
        let project = value.get("project_id").and_then(Value::as_str);
        if Uuid::parse_str(command).is_err()
            || id != operation_id(principal, command)?
            || value["operation_id"] != id
            || !is_digest(digest)
            || !matches!(
                value["state"].as_str(),
                Some("queued" | "running" | "succeeded" | "failed")
            )
        {
            return Err(refusal("command operation identity or state is invalid"));
        }
        Ok(Self {
            id,
            principal,
            command,
            digest,
            observed_incarnation,
            method,
            project,
        })
    }

    fn verify_error_slot(&self, db: &Database<'_>, value: &Value) -> Result<()> {
        if let Some(id) = value.get("error_result_command_id") {
            let expected_slot = operation_id(
                self.principal,
                &format!(
                    "error:{}",
                    value["operation_id"].as_str().unwrap_or_default()
                ),
            )?;
            if id != &expected_slot {
                return Err(refusal("private operation error has the wrong source slot"));
            }
            if let Some(saved) = command_digest(db, self.principal, &expected_slot)?
                && saved != sha256(format!("operation-error:{}", self.digest).as_bytes())
            {
                return Err(refusal("private operation error slot intent disagrees"));
            }
        }
        Ok(())
    }
}

fn backup_proof(
    db: &Database<'_>,
    operation: &Operation<'_>,
    incarnation: Uuid,
) -> Result<OperationEvidence> {
    let Operation {
        principal,
        command,
        digest,
        method,
        project,
        ..
    } = *operation;
    let Some((_, receipt)) = command_receipt(db, principal, command)? else {
        return Ok(OperationEvidence::default());
    };
    let Some(witness) = backup_event(db, principal, command, project)? else {
        return Ok(OperationEvidence::default());
    };
    if !backup_receipt_matches(&receipt, command, &witness)
        || !backup_generation_matches(db, &witness, incarnation)?
    {
        return Ok(OperationEvidence::default());
    }
    let (disposition, projection) = command_shape(&receipt)?;
    let (receipt, _) = command_body(receipt, projection, disposition)?;
    let mut proof = json!({
        "source_incarnation":incarnation,"principal":principal,"command_id":command,
        "intent_digest":digest,"method":method,"project_id":project,"semantic_commit":true,
        "command_disposition":disposition,"backup_id":witness.operation,"manifest_sha256":witness.manifest,
        "event_id":witness.id,
    });
    proof["receipt"] = receipt;
    Ok(OperationEvidence {
        command_anchor: None,
        backup_commit_proof: Some(proof),
    })
}

fn backup_receipt_matches(receipt: &Value, command: &str, witness: &BackupEvent) -> bool {
    let body = receipt.get("data").unwrap_or(receipt);
    is_pruned(receipt)
        || (receipt["command_id"] == command
            && receipt.get("error").is_none()
            && body["status"] == "complete"
            && body["format"] == "checklist-store-snapshot"
            && body["operation_id"] == witness.operation
            && body["manifest_sha256"] == witness.manifest)
}

fn backup_generation_matches(
    db: &Database<'_>,
    witness: &BackupEvent,
    incarnation: Uuid,
) -> Result<bool> {
    let Some(generation) = metadata(db, &format!("backup-generation:{}", witness.operation))?
    else {
        return Ok(false);
    };
    let generation = parse(&generation)?;
    Ok(generation["operation_id"] == witness.operation
        && generation["manifest_sha256"] == witness.manifest
        && generation["state"] == "complete"
        && generation
            .get("incarnation")
            .is_none_or(|v| v.as_str().and_then(|s| Uuid::parse_str(s).ok()) == Some(incarnation)))
}

fn operation_id(principal: &str, command: &str) -> Result<String> {
    let hash = sha256(format!("{principal}\0{command}").as_bytes());
    Ok(Uuid::parse_str(&hash[..32])?.to_string())
}

fn command_digest(db: &Database<'_>, principal: &str, command: &str) -> Result<Option<String>> {
    let mut rows = db.query("SELECT digest FROM commands WHERE principal=?1 AND command_id=?2")?;
    rows.bind(1, principal)?;
    rows.bind(2, command)?;
    rows.next()?
        .map(|row| row.text(0).map(str::to_owned))
        .transpose()
}

struct BackupEvent {
    id: String,
    operation: String,
    manifest: String,
}

fn backup_event(
    db: &Database<'_>,
    principal: &str,
    command: &str,
    project: Option<&str>,
) -> Result<Option<BackupEvent>> {
    let mut rows = db.query(
        "SELECT id,data FROM events WHERE project_id IS ?1 AND kind='backup_created' AND actor=?2
        AND CASE WHEN json_valid(data) THEN json_extract(data,'$.command_id')=?3 ELSE 0 END",
    )?;
    rows.bind_optional(1, project)?;
    rows.bind(2, principal)?;
    rows.bind(3, command)?;
    let Some(row) = rows.next()? else {
        return Ok(None);
    };
    let body = parse(row.text(1)?)?;
    let (Some(operation), Some(manifest)) = (
        body["operation_id"].as_str(),
        body["manifest_sha256"].as_str(),
    ) else {
        return Ok(None);
    };
    let event = BackupEvent {
        id: row.text(0)?.into(),
        operation: operation.into(),
        manifest: manifest.into(),
    };
    if !is_digest(manifest) || Uuid::parse_str(operation).is_err() || rows.next()?.is_some() {
        return Ok(None);
    }
    Ok(Some(event))
}
