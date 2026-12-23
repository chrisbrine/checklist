mod selection;
use super::{MAX_ROWS, MAX_TOTAL_BYTES};
use checklist_store_core::Error;
use checklist_store_media_authoring::Fault;
use checklist_store_retention_effects::ReceiptScan;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::HashMap;
use uuid::Uuid;

const PASS_ROWS: usize = 1024;

#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Entry {
    kind: String,
    id: String,
    principal: Option<String>,
    terminal_operation: bool,
    payload_id: Option<Uuid>,
    witness: Vec<u8>,
    payload_witness: Option<Vec<u8>>,
    bytes: i64,
}

#[derive(sqlx::FromRow)]
struct Candidate {
    kind: String,
    id: String,
    principal: Option<String>,
    terminal_operation: bool,
    protected: bool,
    payload_id: Option<Uuid>,
    witness: Vec<u8>,
    bytes: i64,
}

#[derive(Debug, PartialEq)]
pub(super) struct Plan {
    pub principal: String,
    pub command: String,
    pub entries: Vec<Entry>,
}

impl Plan {
    pub(super) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(super) fn fits_pass(&self) -> bool {
        self.entries.iter().map(|entry| entry.bytes).sum::<i64>() <= MAX_TOTAL_BYTES
    }
}

pub(super) async fn plan(
    db: &mut PgConnection,
    corpus: (&str, &ReceiptScan),
    members: &[(&str, &str)],
    own: (&str, &str),
    recovery_imports: &[&str],
) -> Result<Plan, Fault> {
    let scope = Scope::Prepared(members);
    select(db, corpus, scope, own, recovery_imports, MAX_ROWS + 1).await
}

pub(super) async fn late_pass(
    db: &mut PgConnection,
    corpus: (&str, &ReceiptScan),
    job: &str,
    own: (&str, &str),
) -> Result<Vec<Entry>, Fault> {
    let keys = super::search::journal_keys(db, job).await?;
    if !corpus.1.covers(corpus.0, keys.iter().map(String::as_str)) {
        return Err(Error::Conflict.into()); // The next attempt prepares with the journal's members.
    }
    let scope = Scope::Journal(job);
    Ok(select(db, corpus, scope, own, &[], PASS_ROWS as i64)
        .await?
        .entries)
}

enum Scope<'a> {
    Prepared(&'a [(&'a str, &'a str)]),
    Journal(&'a str),
}

async fn select(
    db: &mut PgConnection,
    (project, receipts): (&str, &ReceiptScan),
    scope: Scope<'_>,
    own: (&str, &str),
    recovery_imports: &[&str],
    limit: i64,
) -> Result<Plan, Fault> {
    let receipts = receipts.caught_up(db).await?;
    let corpus = (project, &receipts);
    let candidates = selection::candidates(db, corpus, scope, own, recovery_imports, limit).await?;
    if let Some(row) = candidates.iter().find(|row| row.protected) {
        return Err(super::referenced(&row.kind, &row.id));
    }
    if candidates.len() as i64 > MAX_ROWS
        || candidates.iter().any(|row| row.bytes > MAX_TOTAL_BYTES)
    {
        return Err(Fault::rule("CLEANUP_INVENTORY_LIMIT"));
    }

    // Snapshots have no project column. Exact owned identities, never payload
    // length or a failure to decode a foreign payload, establish membership.
    let payloads = candidates
        .iter()
        .filter_map(|row| row.payload_id)
        .collect::<Vec<_>>();
    let evidence = payload_evidence(db, &payloads).await?;
    let entries = candidates
        .into_iter()
        .map(|row| {
            let payload_witness = row
                .payload_id
                .map(|id| evidence.get(&id).cloned().ok_or(Error::Conflict))
                .transpose()?;
            Ok(Entry {
                kind: row.kind,
                id: row.id,
                principal: row.principal,
                terminal_operation: row.terminal_operation,
                payload_id: row.payload_id,
                witness: row.witness,
                payload_witness,
                bytes: row.bytes,
            })
        })
        .collect::<Result<Vec<_>, Error>>()?;
    Ok(Plan {
        principal: own.0.into(),
        command: own.1.into(),
        entries,
    })
}

pub(super) async fn retire_step(
    db: &mut PgConnection,
    project: &str,
    entries: &[Entry],
    receipt_id: Option<&str>,
) -> Result<usize, Fault> {
    let mut bytes = 0;
    let length = entries
        .iter()
        .take(PASS_ROWS)
        .take_while(|row| {
            bytes += row.bytes;
            bytes <= MAX_TOTAL_BYTES
        })
        .count();
    if length == 0 {
        return if entries.is_empty() {
            Ok(0)
        } else {
            Err(Fault::rule("CLEANUP_INVENTORY_LIMIT"))
        };
    }
    let entries = &entries[..length];
    let keys = Value::Array(
        entries
            .iter()
            .map(|entry| json!({"kind":entry.kind,"id":entry.id,"principal":entry.principal}))
            .collect(),
    );
    let payloads = entries
        .iter()
        .filter_map(|entry| entry.payload_id)
        .collect::<Vec<_>>();
    validate_step(db, project, entries, &keys, &payloads).await?;
    retire_commands(db, entries, receipt_id).await?;

    let operations = keys_of(entries, "operation");
    if !operations.is_empty() {
        retire_operations(db, &operations, receipt_id).await?;
    }
    let events = keys_of(entries, "event");
    if !events.is_empty() {
        sqlx::query("UPDATE checklist.events e SET entity_id=NULL,entity_kind=NULL,entity_revision=NULL,
                actor='system:media_history',kind='media_history_redacted',payload='{}',visibility='purged',
                visibility_key=NULL,owner_proof_id=NULL
            FROM checklist.event_ids k
            WHERE (k.occurred_at,k.seq)=(e.occurred_at,e.seq) AND k.id=ANY($2) AND e.project_id=$1")
            .bind(project).bind(events).execute(&mut *db).await?;
    }
    let snapshots = keys_of(entries, "snapshot");
    if !snapshots.is_empty() {
        sqlx::query("DELETE FROM checklist.query_snapshots WHERE id=ANY($1::text[]::uuid[])")
            .bind(snapshots)
            .execute(&mut *db)
            .await?;
    }
    discard_unreferenced_payloads(db, &payloads).await?;
    Ok(length)
}

fn keys_of<'a>(entries: &'a [Entry], kind: &str) -> Vec<&'a str> {
    entries
        .iter()
        .filter(|entry| entry.kind == kind)
        .map(|entry| entry.id.as_str())
        .collect()
}

async fn validate_step(
    db: &mut PgConnection,
    project: &str,
    entries: &[Entry],
    keys: &Value,
    payloads: &[Uuid],
) -> Result<(), Fault> {
    let witnesses: HashMap<i64, Vec<u8>> = sqlx::query_as(
        "WITH wanted AS (
            SELECT ord,n->>'kind' AS kind,n->>'id' AS id,n->>'principal' AS principal
            FROM jsonb_array_elements($2) WITH ORDINALITY AS input(n,ord)
         )
         SELECT w.ord,sha256(convert_to(jsonb_build_array(to_jsonb(c),own_op.state,own_op.recoverable,
                error_op.state,error_op.recoverable,error_op.interruption_code)::text,'UTF8'))
         FROM wanted w JOIN checklist.commands c ON (c.principal,c.command_id)=(w.principal,w.id)
         LEFT JOIN checklist.operations own_op ON (own_op.principal,own_op.command_id)=(c.principal,c.command_id)
         LEFT JOIN checklist.operations error_op ON (error_op.principal,error_op.error_command_id)=(c.principal,c.command_id)
         WHERE w.kind='command'
         UNION ALL
         SELECT w.ord,sha256(convert_to(to_jsonb(o)::text,'UTF8'))
         FROM wanted w JOIN checklist.operations o ON o.id=CASE WHEN w.kind='operation' THEN w.id::uuid END
         UNION ALL
         SELECT w.ord,sha256(convert_to(to_jsonb(e)::text,'UTF8'))
         FROM wanted w JOIN checklist.event_ids k ON k.id=w.id
         JOIN checklist.events e ON (e.occurred_at,e.seq)=(k.occurred_at,k.seq) AND e.project_id=$1
         WHERE w.kind='event'
         UNION ALL
         SELECT w.ord,sha256(convert_to(to_jsonb(s)::text,'UTF8'))
         FROM wanted w JOIN checklist.query_snapshots s ON s.id=CASE WHEN w.kind='snapshot' THEN w.id::uuid END",
    )
    .bind(project)
    .bind(keys)
    .fetch_all(&mut *db)
    .await?
    .into_iter()
    .collect();
    let evidence = payload_evidence(db, payloads).await?;
    for (index, entry) in entries.iter().enumerate() {
        if witnesses.get(&(index as i64 + 1)) != Some(&entry.witness)
            || entry.payload_id.and_then(|id| evidence.get(&id)) != entry.payload_witness.as_ref()
        {
            return Err(Fault::Rule(
                "MEDIA_CONTEXT_CHANGED",
                json!({
                    "check":"history","record_type":entry.kind,"record_id":entry.id,
                }),
            ));
        }
    }
    Ok(())
}

async fn payload_evidence(
    db: &mut PgConnection,
    payloads: &[Uuid],
) -> Result<HashMap<Uuid, Vec<u8>>, Fault> {
    if payloads.is_empty() {
        return Ok(HashMap::new());
    }
    let rows = sqlx::query_as(
        "SELECT p.id,sha256(convert_to(jsonb_build_array(to_jsonb(p),
            (SELECT sha256(string_agg(int4send(part.ordinal)||sha256(part.data),''::bytea ORDER BY part.ordinal))
             FROM checklist.payload_parts part WHERE part.payload_id=p.id))::text,'UTF8'))
         FROM checklist.payloads p WHERE p.id=ANY($1)",
    )
    .bind(payloads)
    .fetch_all(db)
    .await?;
    Ok(rows.into_iter().collect())
}

async fn retire_commands(
    db: &mut PgConnection,
    entries: &[Entry],
    receipt_id: Option<&str>,
) -> Result<(), Fault> {
    let commands = entries
        .iter()
        .filter(|entry| entry.kind == "command")
        .collect::<Vec<_>>();
    if commands.is_empty() {
        return Ok(());
    }
    let principals = commands
        .iter()
        .map(|entry| entry.principal.as_deref())
        .collect::<Vec<_>>();
    let ids = commands
        .iter()
        .map(|entry| entry.id.as_str())
        .collect::<Vec<_>>();
    let projections = commands
        .iter()
        .map(|entry| entry.terminal_operation)
        .collect::<Vec<_>>();
    let retired = sqlx::query(
        "UPDATE checklist.commands c SET
            state=CASE WHEN keys.project_result AND $4::text IS NOT NULL THEN c.state ELSE 'expired' END,
            result=CASE WHEN keys.project_result AND $4::text IS NOT NULL THEN
              CASE WHEN c.state='succeeded' THEN '{\"result_redacted\":true}'::jsonb
              ELSE jsonb_strip_nulls(jsonb_build_object('result_redacted',true,
                'retryable',CASE WHEN jsonb_typeof(body.value->'retryable')='boolean' THEN body.value->'retryable' END,
                'command_outcome',CASE WHEN body.value->>'command_outcome' IN ('unknown','rejected')
                  THEN body.value->>'command_outcome' END)) END
            END,
            payload_id=NULL,
            media_redaction_job_id=CASE WHEN keys.project_result THEN $4 END
         FROM unnest($1::text[],$2::text[],$3::bool[]) keys(principal,id,project_result)
         JOIN checklist.commands old ON (old.principal,old.command_id)=(keys.principal,keys.id)
         LEFT JOIN LATERAL (SELECT COALESCE(old.result::jsonb,checklist.retention_receipt_payload(old.payload_id)) AS value
             WHERE old.state='failed' AND keys.project_result AND $4::text IS NOT NULL) body ON true
         WHERE (c.principal,c.command_id)=(keys.principal,keys.id)
           AND c.state IN ('succeeded','failed') AND c.protected_refcount=0",
    )
    .bind(principals)
    .bind(ids)
    .bind(projections)
    .bind(receipt_id)
    .execute(db)
    .await?;
    if retired.rows_affected() != commands.len() as u64 {
        return Err(Error::Conflict.into());
    }
    Ok(())
}

async fn retire_operations(
    db: &mut PgConnection,
    operations: &[&str],
    receipt_id: Option<&str>,
) -> Result<(), Fault> {
    if let Some(receipt_id) = receipt_id {
        sqlx::query(
            "UPDATE checklist.commands c SET media_redaction_job_id=$2
             FROM checklist.operations o
             WHERE o.id=ANY($1::text[]::uuid[]) AND o.interruption_code IS NOT NULL
               AND o.method<>'media_round_delete' AND (c.principal,c.command_id)=(o.principal,o.command_id)",
        )
        .bind(operations)
        .bind(receipt_id)
        .execute(&mut *db)
        .await?;
    }
    sqlx::query(
        "UPDATE checklist.operations SET intent=NULL,intent_payload_id=NULL,recoverable=false,
            interruption_replay_until=CASE WHEN interruption_code IS NOT NULL AND method<>'media_round_delete' AND $2::text IS NULL
                THEN LEAST(interruption_replay_until,clock_timestamp()) ELSE interruption_replay_until END,revision=revision+1
         WHERE id=ANY($1::text[]::uuid[]) AND state IN ('succeeded','failed')",
    )
    .bind(operations)
    .bind(receipt_id)
    .execute(db)
    .await?;
    Ok(())
}

/// Check this after common receipt authorization, under the same removal fence
/// as the projection. A published journal expires every linked slot at once.
pub async fn check_deletion_projection(
    db: &mut PgConnection,
    principal: &str,
    command_id: &str,
) -> Result<(), Error> {
    let published = sqlx::query_scalar(
        "SELECT EXISTS (
            SELECT FROM checklist.commands c
            JOIN checklist.storage_jobs j ON j.id=c.media_redaction_job_id
            WHERE c.principal=$1 AND j.state NOT IN ('preparing','deleting')
              AND (c.command_id=$2 OR EXISTS (
                SELECT FROM checklist.operations o
                WHERE (o.principal,o.command_id,o.error_command_id)=($1,$2,c.command_id)
                  AND o.state='failed' AND o.interruption_code IS NULL))
         )",
    )
    .bind(principal)
    .bind(command_id)
    .fetch_one(db)
    .await?;
    if published {
        Err(Error::ResultExpired)
    } else {
        Ok(())
    }
}

pub(super) async fn discard_unreferenced_payloads(
    db: &mut PgConnection,
    payloads: &[Uuid],
) -> Result<(), Fault> {
    if !payloads.is_empty() {
        // A retained reference wins. Reuse the current FK graph.
        sqlx::query("SELECT checklist.discard_media_payloads($1)")
            .bind(payloads)
            .execute(db)
            .await?;
    }
    Ok(())
}
