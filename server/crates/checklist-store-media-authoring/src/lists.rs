use super::{
    Admission, Fault, ITEM, Method, Record, SUGGESTION, TARGET,
    canonical::canonical,
    manifest::is_paged,
    reads::{MAX_CURSOR_AGE, bound, open, seal},
    records::{decode, required},
    rounds::{manifest, parts},
    schema::Definition,
};
use checklist_store_admission::{read_receipt_payload, save_payload};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::BTreeSet;
use uuid::Uuid;

mod hydrate;
mod query;
mod selection;

use hydrate::LoadedPage;
use query::{List, config, filter, group_counts, input, ordered_rows};
pub(super) use selection::bulk_selection;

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
        let q = json!([method.name(), round.body["type_revision_id"], query]);
        let query = ring::digest::digest(&ring::digest::SHA256, &canonical(&q));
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
        let payload: Uuid = sqlx::query_scalar(include_str!("lists/read_snapshot.sql"))
            .bind(id)
            .bind(self.issuer.as_ref())
            .bind(self.query.as_ref())
            .fetch_optional(&mut *db)
            .await?
            .ok_or_else(reset)?;
        let raw = read_receipt_payload(db, payload)
            .await
            .map_err(|e| match e {
                Error::ResultExpired | Error::Conflict => reset(),
                other => other.into(),
            })?;
        let mut rows: Vec<Value> = serde_json::from_value(raw).map_err(|_| reset())?;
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
                .map(|r| SNAPSHOT_FIELDS.map(|f| &r[f]))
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
        let keys = SNAPSHOT_FIELDS.iter().map(|k| (*k).to_owned());
        *row = Value::Object(keys.zip(std::mem::take(fields)).collect());
    }
    Ok(())
}

impl PendingSnapshot {
    // Use a write-admitted READ COMMITTED transaction. A concurrent cleanup can
    // remove an expired row after the page's repeatable-read snapshot was taken.
    pub async fn save(self, db: &mut PgConnection) -> Result<(), Fault> {
        // Reclaim a bounded batch of expired snapshots and their exclusively
        // owned payloads. The expiry index and SKIP LOCKED keep issuers independent.
        sqlx::query(include_str!("lists/reclaim_snapshots.sql"))
            .execute(&mut *db)
            .await?;
        let payload = save_payload(db, &self.bytes).await?;
        sqlx::query(include_str!("lists/save_snapshot.sql"))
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
    let (round, manifest) = (request.round, request.manifest);
    let (args, method) = (request.args, request.method);
    let auth = access.auth;
    let limit = bound(args, "limit", 100, 1, 100)? as usize;
    let schema = &request.definition.body["schema"];
    let parsed = Definition::parse(schema, required(&round.body, "type_id")?)?;
    let list = config(args.get("list"), schema)?;
    let filter = filter(args, &parsed)?;
    let selected = || input(round, manifest, &filter, None);
    let scope = WindowScope::new(auth, method, round, args);
    let (snapshot, offset, refs, total, counts) = if let Some(cursor) = args.get("cursor") {
        let (snapshot, offset, refs) = scope.load(db, auth, cursor).await?;
        let (counts, total) = (reference_counts(&refs)?, refs.len());
        (Some(snapshot), offset, refs, total, counts)
    } else {
        let (total, counts) = select_counts(db, selected()).await?;
        if method == Method::ItemCounts {
            return Ok(ItemPage {
                summary: summary(round, total as usize, counts),
                rows: vec![],
            });
        }
        if total > MAX_SNAPSHOT_ROWS {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        let refs = ordered_rows(db, selected(), &list, schema, total).await?;
        let paged = manifest.is_some_and(is_paged);
        let snap = store_snapshot(db, &scope, &mut access.snapshots, &refs, limit, paged).await?;
        (snap, 0, refs, total as usize, counts)
    };
    let groups = group_counts(db, round.project(), &refs, &list.groups, offset, limit).await?;
    let page_refs: Vec<Value> = refs.into_iter().skip(offset).take(limit).collect();
    let rows = load_page_rows(db, round, page_refs, auth.owner, &list, &groups).await?;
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
    let rows: Vec<(String, i64)> = q.build_query_as().fetch_all(&mut *db).await?;
    let total = rows.iter().map(|(_, count)| *count).sum();
    Ok((
        total,
        rows.into_iter().map(|(k, v)| (k, json!(v))).collect(),
    ))
}

async fn store_snapshot(
    db: &mut PgConnection,
    scope: &WindowScope,
    storage: &mut SnapshotStorage<'_>,
    refs: &[Value],
    limit: usize,
    paged: bool,
) -> Result<Option<Uuid>, Fault> {
    if refs.len() <= limit || matches!(storage, SnapshotStorage::ReadOnly) {
        return Ok(None);
    }
    let pending = scope.prepare(refs, paged)?;
    let id = pending.id;
    match storage {
        SnapshotStorage::Deferred(slot) => **slot = Some(pending),
        SnapshotStorage::Inline => pending.save(db).await?,
        SnapshotStorage::ReadOnly => unreachable!(),
    }
    Ok(Some(id))
}

async fn load_page_rows(
    db: &mut PgConnection,
    round: &Record,
    page_refs: Vec<Value>,
    owner: bool,
    list: &List<'_>,
    groups: &[Vec<i64>],
) -> Result<Vec<ItemRow>, Fault> {
    if page_refs.is_empty() {
        return Ok(Vec::new());
    }
    let loaded = Box::pin(LoadedPage::load(db, round, &page_refs, owner)).await?;
    page_refs
        .into_iter()
        .enumerate()
        .map(|(i, mut reference)| {
            let (item, target) = loaded.resolve(round, &reference)?;
            let obj = reference.as_object_mut().expect("row object");
            obj.remove("_manifest_revision");
            obj.remove("_manifest_basis");
            let task = loaded.task(&item);
            let mut row = ItemRow {
                reference,
                item,
                target,
                task,
            };
            if owner {
                let g = groups.get(i).map_or(&[][..], Vec::as_slice);
                let sugs = loaded.dispositions(round, &row.item, &row.target);
                owner_row(&mut row, list, g, sugs);
            }
            Ok(row)
        })
        .collect()
}

fn owner_row(row: &mut ItemRow, list: &List<'_>, groups: &[i64], sugs: Vec<&str>) {
    let meta = &row.target.body["metadata"];
    row.reference["title"] = row.target.body["title"].clone();
    row.reference["metadata"] = Value::Object(
        list.columns
            .iter()
            .map(|k| ((*k).to_owned(), meta[k].clone()))
            .collect(),
    );
    let path: Vec<_> = list
        .groups
        .iter()
        .enumerate()
        .map(|(l, f)| json!({"field_id": f, "value": meta[f], "item_count": groups[l]}))
        .collect();
    row.reference["group_path"] = json!(path);
    if let Some(id) = row.item.body.get("task_id") {
        row.reference["task_id"] = id.clone();
    }
    row.reference["task"] = row.task.clone();
    let choices: BTreeSet<_> = sugs.into_iter().collect();
    if !choices.is_empty() {
        row.reference["agent_suggestion_dispositions"] = json!(choices);
    }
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
    let (manifest, (definition, _)) = (manifest(db, round).await?, parts(db, round).await?);
    let req = PageRequest {
        round,
        manifest: manifest.as_ref(),
        definition: &definition,
        args,
        method,
    };
    let ItemPage { mut summary, rows } = page(db, req, access).await?;
    if method == Method::ItemPage {
        let out: Vec<_> = rows.into_iter().map(|r| r.reference).collect();
        summary["rows"] = json!(out);
    }
    Ok(summary)
}
