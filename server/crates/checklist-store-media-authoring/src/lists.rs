use super::{
    Admission, Fault, ITEM, Method, Record, TARGET,
    canonical::canonical,
    manifest::is_paged,
    reads::{MAX_CURSOR_AGE, bound, exact_target, open, seal, suggestions},
    records::{child, required},
    rounds::{manifest, parts, task},
    schema::Definition,
};
use checklist_store_admission::{read_receipt_payload, save_payload};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::BTreeSet;
use uuid::Uuid;

mod query;

use query::{List, config, filter, group_counts, input, ordered_rows};

const MAX_SNAPSHOT_BYTES: usize = 900_000;
const MAX_SNAPSHOT_ROWS: i64 = (MAX_SNAPSHOT_BYTES / 100) as i64;
const SNAPSHOT_FIELDS: [&str; 8] = [
    "id",
    "revision",
    "target_id",
    "order",
    "decision_id",
    "disposition",
    "_manifest_revision",
    "_manifest_basis",
];

pub(super) struct ItemPage {
    pub summary: Value,
    pub rows: Vec<ItemRow>,
}

pub(super) struct ItemRow {
    pub reference: Value,
    pub item: Record,
    pub target: Record,
    pub task: Value,
}

struct WindowScope {
    issuer: ring::digest::Digest,
    query: ring::digest::Digest,
    binding: Vec<u8>,
}

pub struct PageAccess<'a> {
    pub auth: &'a Admission,
    pub snapshots: SnapshotStorage<'a>,
}

pub enum SnapshotStorage<'a> {
    ReadOnly,
    Deferred(&'a mut Option<PendingSnapshot>),
    Inline,
}

pub struct PendingSnapshot {
    id: Uuid,
    issuer: ring::digest::Digest,
    query: ring::digest::Digest,
    bytes: Vec<u8>,
}

impl WindowScope {
    fn new(auth: &Admission, method: Method, round: &Record, args: &Value) -> Self {
        let mut query = args.as_object().expect("validated arguments").clone();
        query.remove("cursor");
        query.remove("limit");
        let issuer = ring::digest::digest(&ring::digest::SHA256, &canonical(&auth.binding));
        let query = ring::digest::digest(
            &ring::digest::SHA256,
            &canonical(&json!([
                method.name(),
                round.body["type_revision_id"],
                query
            ])),
        );
        let binding = [issuer.as_ref(), query.as_ref()].concat();
        Self {
            issuer,
            query,
            binding,
        }
    }

    async fn load(
        &self,
        db: &mut PgConnection,
        auth: &Admission,
        cursor: &Value,
    ) -> Result<(Uuid, usize, Vec<Value>), Fault> {
        let reset = || Fault::rule("CURSOR_RESET");
        let (id, offset): (Uuid, usize) =
            serde_json::from_value(open(auth, &self.binding, cursor)?).map_err(|_| reset())?;
        let payload: Uuid = sqlx::query_scalar(
            "SELECT payload_id FROM checklist.query_snapshots
             WHERE id=$1 AND scope_sha256=$2 AND query_sha256=$3
             AND expires_at>statement_timestamp()",
        )
        .bind(id)
        .bind(self.issuer.as_ref())
        .bind(self.query.as_ref())
        .fetch_optional(&mut *db)
        .await?
        .ok_or_else(reset)?;
        let mut rows: Vec<Value> =
            serde_json::from_value(read_receipt_payload(db, payload).await.map_err(|error| {
                match error {
                    Error::ResultExpired | Error::Conflict => reset(),
                    other => other.into(),
                }
            })?)
            .map_err(|_| reset())?;
        expand_snapshot_fields(&mut rows)?;
        if !(1..rows.len()).contains(&offset) {
            return Err(reset());
        }
        Ok((id, offset, rows))
    }

    fn next_cursor(
        &self,
        auth: &Admission,
        snapshot: Option<Uuid>,
        next: usize,
        total: usize,
    ) -> Result<Value, Fault> {
        match (next < total, snapshot) {
            (true, Some(id)) => seal(auth, &self.binding, &json!([id, next])),
            // A read-only first page can report more rows without issuing a new cursor.
            _ => Ok(Value::Null),
        }
    }

    fn prepare(&self, rows: &[Value], paged: bool) -> Result<PendingSnapshot, Fault> {
        let bytes = if paged {
            // Large manifests use the same frozen rows without repeating JSON keys.
            let compact: Vec<_> = rows
                .iter()
                .map(|row| SNAPSHOT_FIELDS.map(|field| &row[field]))
                .collect();
            serde_json::to_vec(&compact)
        } else {
            serde_json::to_vec(rows)
        }
        .map_err(|_| Error::Conflict)?;
        if bytes.len() > MAX_SNAPSHOT_BYTES {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        Ok(PendingSnapshot {
            id: Uuid::new_v4(),
            issuer: self.issuer,
            query: self.query,
            bytes,
        })
    }
}

fn expand_snapshot_fields(rows: &mut [Value]) -> Result<(), Fault> {
    for row in rows {
        let Value::Array(fields) = row else { continue };
        if fields.len() != SNAPSHOT_FIELDS.len() {
            return Err(Fault::rule("CURSOR_RESET"));
        }
        *row = Value::Object(
            SNAPSHOT_FIELDS
                .iter()
                .map(|key| (*key).to_owned())
                .zip(std::mem::take(fields))
                .collect(),
        );
    }
    Ok(())
}

impl PendingSnapshot {
    // Use a write-admitted READ COMMITTED transaction. A concurrent cleanup can
    // remove an expired row after the page's repeatable-read snapshot was taken.
    pub async fn save(self, db: &mut PgConnection) -> Result<(), Fault> {
        // Reclaim a bounded batch of expired snapshots and their exclusively
        // owned payloads. The expiry index and SKIP LOCKED keep issuers independent.
        sqlx::query(
            "WITH expired AS (
                DELETE FROM checklist.query_snapshots
                WHERE id IN (
                    SELECT id FROM checklist.query_snapshots
                    WHERE expires_at<=statement_timestamp()
                    ORDER BY expires_at LIMIT 32 FOR UPDATE SKIP LOCKED
                )
                RETURNING payload_id
             )
             DELETE FROM checklist.payloads WHERE id IN (SELECT payload_id FROM expired)",
        )
        .execute(&mut *db)
        .await?;
        let payload = save_payload(db, &self.bytes).await?;
        sqlx::query(
            "INSERT INTO checklist.query_snapshots(id,scope_sha256,query_sha256,expires_at,payload_id)
             VALUES($1,$2,$3,statement_timestamp()+make_interval(secs=>$4),$5)",
        )
        .bind(self.id)
        .bind(self.issuer.as_ref())
        .bind(self.query.as_ref())
        .bind(MAX_CURSOR_AGE as f64)
        .bind(payload)
        .execute(db)
        .await?;
        Ok(())
    }
}

pub(super) struct PageRequest<'a> {
    pub round: &'a Record,
    pub manifest: Option<&'a Record>,
    pub definition: &'a Record,
    pub args: &'a Value,
    pub method: Method,
}

pub(super) async fn page(
    db: &mut PgConnection,
    request: PageRequest<'_>,
    access: &mut PageAccess<'_>,
) -> Result<ItemPage, Fault> {
    let PageRequest {
        round,
        manifest,
        definition,
        args,
        method,
    } = request;
    let auth = access.auth;
    let limit = bound(args, "limit", 100, 1, 100)? as usize;
    let schema = &definition.body["schema"];
    let parsed = Definition::parse(schema, required(&round.body, "type_id")?)?;
    let list = config(args.get("list"), schema)?;
    let filter = filter(args, &parsed)?;
    let scope = WindowScope::new(auth, method, round, args);
    let (snapshot, offset, refs, total, counts) = if let Some(cursor) = args.get("cursor") {
        let (snapshot, offset, refs) = scope.load(db, auth, cursor).await?;
        let counts = reference_counts(&refs)?;
        let total = refs.len();
        (Some(snapshot), offset, refs, total, counts)
    } else {
        let (total, counts) = select_counts(db, input(round, manifest, &filter)).await?;
        if method == Method::ItemCounts {
            return Ok(ItemPage {
                summary: summary(round, total as usize, counts),
                rows: Vec::new(),
            });
        }
        if total > MAX_SNAPSHOT_ROWS {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        let refs = ordered_rows(db, input(round, manifest, &filter), &list, schema, total).await?;
        let snapshot = store_snapshot(
            db,
            &scope,
            &mut access.snapshots,
            &refs,
            limit,
            manifest.is_some_and(is_paged),
        )
        .await?;
        (snapshot, 0, refs, total as usize, counts)
    };
    let groups = group_counts(db, round.project(), &refs, &list.groups, offset, limit).await?;
    let mut rows = Vec::new();
    for (index, reference) in refs.into_iter().skip(offset).take(limit).enumerate() {
        let mut row = page_row(db, round, reference).await?;
        if auth.owner {
            let counts = groups.get(index).map_or(&[][..], Vec::as_slice);
            owner_row(db, round, &mut row, &list, counts).await?;
        }
        rows.push(row);
    }
    let next = offset + rows.len();
    let mut summary = summary(round, total, counts);
    summary["has_more"] = json!(next < total);
    summary["next_cursor"] = scope.next_cursor(auth, snapshot, next, total)?;
    Ok(ItemPage { summary, rows })
}

type Counts = serde_json::Map<String, Value>;

fn reference_counts(refs: &[Value]) -> Result<Counts, Fault> {
    let mut counts = serde_json::Map::new();
    for row in refs {
        let disposition = required(row, "disposition")?;
        let count = counts.get(disposition).and_then(Value::as_i64).unwrap_or(0);
        counts.insert(disposition.to_owned(), json!(count + 1));
    }
    Ok(counts)
}

async fn select_counts(
    db: &mut PgConnection,
    mut q: QueryBuilder<Postgres>,
) -> Result<(i64, Counts), Fault> {
    q.push("SELECT disposition,count(*) FROM selected GROUP BY disposition");
    let summaries: Vec<(String, i64)> = q.build_query_as().fetch_all(&mut *db).await?;
    let total = summaries.iter().map(|(_, count)| *count).sum::<i64>();
    let counts = summaries
        .into_iter()
        .map(|(name, count)| (name, json!(count)))
        .collect();
    Ok((total, counts))
}

async fn store_snapshot(
    db: &mut PgConnection,
    scope: &WindowScope,
    storage: &mut SnapshotStorage<'_>,
    refs: &[Value],
    limit: usize,
    paged: bool,
) -> Result<Option<Uuid>, Fault> {
    Ok(match storage {
        _ if refs.len() <= limit => None,
        SnapshotStorage::ReadOnly => None,
        storage => {
            let pending = scope.prepare(refs, paged)?;
            let id = pending.id;
            if let SnapshotStorage::Deferred(slot) = storage {
                **slot = Some(pending);
            } else {
                pending.save(db).await?;
            }
            Some(id)
        }
    })
}

async fn page_row(
    db: &mut PgConnection,
    round: &Record,
    reference: Value,
) -> Result<ItemRow, Fault> {
    let item = child(
        db,
        round.project(),
        ITEM,
        required(&reference, "id")?,
        "round_id",
        round.id(),
    )
    .await?;
    let target = if reference["_manifest_revision"].is_number() {
        exact_target(
            db,
            &item,
            &json!({"target_id":reference["target_id"],
            "target_revision":reference["_manifest_revision"],
            "review_basis_signature":reference["_manifest_basis"]}),
        )
        .await?
    } else {
        child(
            db,
            round.project(),
            TARGET,
            required(&reference, "target_id")?,
            "item_id",
            item.id(),
        )
        .await?
    };
    let mut reference = reference;
    reference
        .as_object_mut()
        .expect("row object")
        .remove("_manifest_revision");
    reference
        .as_object_mut()
        .expect("row object")
        .remove("_manifest_basis");
    let task = task(db, &item).await?;
    Ok(ItemRow {
        reference,
        item,
        target,
        task,
    })
}

async fn owner_row(
    db: &mut PgConnection,
    round: &Record,
    row: &mut ItemRow,
    list: &List<'_>,
    groups: &[i64],
) -> Result<(), Fault> {
    let ItemRow {
        reference,
        item,
        target,
        task,
    } = row;
    reference["title"] = target.body["title"].clone();
    reference["metadata"] = Value::Object(
        list.columns
            .iter()
            .map(|key| (key.to_string(), target.body["metadata"][key].clone()))
            .collect(),
    );
    reference["group_path"] = json!(
        list.groups
            .iter()
            .enumerate()
            .map(|(level, field)| {
                json!({"field_id":field,"value":target.body["metadata"][field],
            "item_count":groups[level]})
            })
            .collect::<Vec<_>>()
    );
    if let Some(id) = item.body.get("task_id") {
        reference["task_id"] = id.clone();
    }
    reference["task"] = task.clone();
    let current = suggestions(db, round, item, target).await?.1;
    let choices: BTreeSet<_> = current
        .iter()
        .filter_map(|s| s["disposition"].as_str())
        .collect();
    if !choices.is_empty() {
        reference["agent_suggestion_dispositions"] = json!(choices);
    }
    Ok(())
}

fn summary(round: &Record, total: usize, counts: serde_json::Map<String, Value>) -> Value {
    json!({"round_id":round.id(),"total":total,"counts":counts,
        "snapshot":true,"requires_current_observation":true})
}

pub(super) async fn owner_items(
    db: &mut PgConnection,
    round: &Record,
    args: &Value,
    access: &mut PageAccess<'_>,
    method: Method,
) -> Result<Value, Fault> {
    let manifest = manifest(db, round).await?;
    let (definition, _) = parts(db, round).await?;
    let ItemPage { mut summary, rows } = page(
        db,
        PageRequest {
            round,
            manifest: manifest.as_ref(),
            definition: &definition,
            args,
            method,
        },
        access,
    )
    .await?;
    if method == Method::ItemPage {
        summary["rows"] = json!(
            rows.into_iter()
                .map(|row| row.reference)
                .collect::<Vec<_>>()
        );
    }
    Ok(summary)
}
