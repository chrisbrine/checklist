use super::{
    Admission, Fault, ITEM, Method, Record, TARGET, array,
    manifest::{is_paged, push_pages},
    reads::{MAX_CURSOR_AGE, bound, exact_target, open, seal, suggestions},
    records::{child, required, save_payload},
    rounds::{manifest, parts, task},
};
use super::{canonical::canonical, schema::Definition};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::BTreeSet;
use uuid::Uuid;

const DISPOSITIONS: &[&str] = &[
    "pending",
    "accepted",
    "needs_look",
    "changes_requested",
    "excluded",
    "stale",
];

#[derive(Default)]
struct List<'a> {
    columns: Vec<&'a str>,
    groups: Vec<&'a str>,
    sorts: Vec<Sort<'a>>,
}
struct Sort<'a> {
    field: &'a str,
    key: Option<&'a str>,
    order: &'a str,
}

fn invalid() -> Fault {
    Fault::rule("INVALID_INPUT")
}

fn closed<'a>(
    value: Option<&'a Value>,
    keys: &[&str],
) -> Result<Option<&'a serde_json::Map<String, Value>>, Fault> {
    value
        .map(|v| {
            v.as_object()
                .filter(|o| o.keys().all(|k| keys.contains(&k.as_str())))
                .ok_or_else(invalid)
        })
        .transpose()
}

fn ids(value: Option<&Value>, max: usize) -> Result<Vec<&str>, Fault> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let array = value
        .as_array()
        .filter(|a| a.len() <= max)
        .ok_or_else(invalid)?;
    let ids = array
        .iter()
        .map(|v| super::text(v, 256))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(invalid());
    }
    Ok(ids)
}

fn config<'a>(value: Option<&'a Value>, schema: &Value) -> Result<List<'a>, Fault> {
    let Some(raw) = closed(value, &["visible_columns", "group_by", "sort"])? else {
        return Ok(List::default());
    };
    let columns = ids(raw.get("visible_columns"), 8)?;
    let groups = ids(raw.get("group_by"), 2)?;
    if columns
        .iter()
        .chain(&groups)
        .any(|id| field(schema, id).is_none())
    {
        return Err(invalid());
    }
    let mut sorts = Vec::new();
    if let Some(entries) = raw.get("sort") {
        let entries = entries
            .as_array()
            .filter(|a| a.len() <= 3)
            .ok_or_else(invalid)?;
        let mut seen = BTreeSet::new();
        for entry in entries {
            closed(Some(entry), &["field_id", "key", "order"])?;
            let (name, key) = match (entry.get("field_id"), entry.get("key")) {
                (Some(field_id), None) => {
                    let name = field_id.as_str().ok_or_else(invalid)?;
                    if field(schema, name).is_none() {
                        return Err(invalid());
                    }
                    (name, Some(name))
                }
                (None, Some(key)) => (
                    key.as_str()
                        .filter(|key| matches!(*key, "title" | "order"))
                        .ok_or_else(invalid)?,
                    None,
                ),
                _ => return Err(invalid()),
            };
            let order = match entry.get("order") {
                None => "ascending",
                Some(order) => order.as_str().ok_or_else(invalid)?,
            };
            if !seen.insert((name, key))
                || (!matches!(order, "ascending" | "descending")
                    && (order != "declared_choice_order"
                        || !key
                            .and_then(|name| field(schema, name))
                            .is_some_and(|field| field["kind"] == "choice")))
            {
                return Err(invalid());
            }
            sorts.push(Sort {
                field: name,
                key,
                order,
            });
        }
    }
    Ok(List {
        columns,
        groups,
        sorts,
    })
}

fn field<'a>(schema: &'a Value, id: &str) -> Option<&'a Value> {
    array(&schema["fields"]).iter().find(|f| f["id"] == id)
}

struct Filter<'a> {
    dispositions: Vec<&'a str>,
    metadata: Option<&'a serde_json::Map<String, Value>>,
    hidden: Vec<&'a str>,
    suggestion: Option<bool>,
    excludes: Vec<&'a str>,
    note: Option<bool>,
    note_items: Vec<&'a str>,
}

fn filter<'a>(request: &'a Value, schema: &Definition<'_>) -> Result<Filter<'a>, Fault> {
    let filter = &request["filter"];
    closed(
        request.get("filter"),
        &[
            "dispositions",
            "metadata",
            "hidden_item_ids",
            "has_agent_suggestion",
            "agent_suggestion_excludes",
            "has_note",
            "note_item_ids",
        ],
    )?;
    let dispositions = ids(filter.get("dispositions"), 6)?;
    let excludes = ids(filter.get("agent_suggestion_excludes"), 4)?;
    if dispositions.iter().any(|d| !DISPOSITIONS.contains(d))
        || excludes.iter().any(|d| !DISPOSITIONS[1..5].contains(d))
    {
        return Err(invalid());
    }
    let flag = |key| {
        filter
            .get(key)
            .map(|v| v.as_bool().ok_or_else(invalid))
            .transpose()
    };
    let note = flag("has_note")?;
    let note_items = ids(filter.get("note_item_ids"), usize::MAX)?;
    if note.is_none() && !note_items.is_empty() {
        return Err(invalid());
    }
    let metadata = filter
        .get("metadata")
        .map(|v| v.as_object().filter(|o| o.len() <= 3).ok_or_else(invalid))
        .transpose()?;
    if let Some(metadata) = metadata {
        for (id, value) in metadata {
            schema.metadata(id, value)?;
        }
    }
    Ok(Filter {
        dispositions,
        metadata,
        hidden: ids(filter.get("hidden_item_ids"), usize::MAX)?,
        suggestion: flag("has_agent_suggestion")?,
        excludes,
        note,
        note_items,
    })
}

const SOURCE: &str = " AS (
 SELECT i.id::text AS id, i.revision::bigint AS revision, t.id::text AS target_id,
        m.target_revision, m.review_basis_signature, t.details->'metadata' AS metadata,
        t.details->>'title' AS title, COALESCE((i.details->>'order')::bigint,0) AS item_order,
        COALESCE(d.id::text,'') AS decision_id,
        CASE
            WHEN d.details->>'disposition' = 'withdrawn' THEN 'pending'
            WHEN m.item_id IS NULL THEN 'pending'
            WHEN d.id IS NULL AND i.details ? 'stale_predecessor_decision_id' THEN 'stale'
            WHEN d.id IS NULL THEN 'pending'
            WHEN d.details->>'review_basis_signature' IS DISTINCT FROM m.review_basis_signature THEN 'stale'
            ELSE COALESCE(d.details->>'disposition','pending')
        END AS disposition,
        i.project_id AS project_id, i.round_id AS round_id,
        d.details->>'disposition' AS decision_disposition, d.details->>'note' AS decision_note,
        t.details->>'review_basis_signature' AS basis, t.details->>'published_from_target_id' AS lineage
 FROM checklist.media_records i
 LEFT JOIN member m ON m.item_id=i.id
 JOIN checklist.media_records t ON t.id=COALESCE(m.target_id,i.details->>'draft_target_id')
      AND t.family='media_item_target' AND t.item_id=i.id AND t.project_id=i.project_id
 LEFT JOIN checklist.media_records d ON d.id=i.details->>'last_decision_id'
      AND d.family='media_owner_decision' AND d.item_id=i.id AND d.project_id=i.project_id
 WHERE i.family='media_item' AND i.state IS DISTINCT FROM 'tombstone' AND i.state IS DISTINCT FROM 'deleted'";

fn input(round: &Record, manifest: Option<&Record>, filter: &Filter<'_>) -> QueryBuilder<Postgres> {
    let mut q = QueryBuilder::new("WITH member AS MATERIALIZED (");
    if let Some(manifest) = manifest.filter(|record| is_paged(record)) {
        q.push("SELECT m.* FROM (");
        push_pages(&mut q, manifest);
        q.push(") AS page CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')");
    } else {
        q.push("SELECT m.* FROM jsonb_to_recordset(").push_bind(
            manifest
                .map(|m| m.body["items"].clone())
                .unwrap_or_else(|| json!([])),
        );
        q.push("::jsonb)");
    }
    q.push(" AS m(item_id text,target_id text,target_revision bigint,review_basis_signature text)), listed");
    q.push(SOURCE);
    q.push(" AND i.project_id=")
        .push_bind(round.project())
        .push(" AND i.round_id=")
        .push_bind(round.id());
    q.push("), selected AS (SELECT * FROM listed l WHERE true");
    if !filter.dispositions.is_empty() {
        q.push(" AND disposition=ANY(")
            .push_bind(&filter.dispositions)
            .push(")");
    }
    if !filter.hidden.is_empty() {
        q.push(" AND id<>ALL(").push_bind(&filter.hidden).push(")");
    }
    if let Some(metadata) = filter.metadata {
        q.push(" AND metadata @> ")
            .push_bind(Value::Object(metadata.clone()));
    }
    let dismissed = round.body["dismissed_suggestions"]
        .as_object()
        .map(|map| {
            map.values()
                .filter_map(|entry| entry["target_id"].as_str())
                .collect::<Vec<_>>()
        })
        .unwrap_or_default();
    if let Some(has) = filter.suggestion {
        q.push(if has { " AND " } else { " AND NOT " });
        suggestion_clause(&mut q, &dismissed);
        q.push(")");
    }
    if !filter.excludes.is_empty() {
        q.push(" AND NOT ");
        suggestion_clause(&mut q, &dismissed);
        q.push(" AND s.details->>'disposition'=ANY(")
            .push_bind(&filter.excludes)
            .push("))");
    }
    if let Some(note) = filter.note {
        q.push(if note { " AND (" } else { " AND NOT (" });
        q.push("(decision_disposition IS DISTINCT FROM 'withdrawn' AND COALESCE(decision_note,'') <> '') OR ");
        suggestion_clause(&mut q, &dismissed);
        q.push(" AND COALESCE(s.details->>'note','') <> '') OR id=ANY(")
            .push_bind(&filter.note_items)
            .push("))");
    }
    q.push(") ");
    q
}

fn suggestion_clause(q: &mut QueryBuilder<Postgres>, dismissed: &[&str]) {
    q.push(
        "EXISTS (SELECT 1 FROM checklist.media_records s WHERE s.project_id=l.project_id
        AND s.round_id=l.round_id AND s.item_id=l.id AND s.family='media_suggestion'
        AND s.details->>'review_basis_signature'=l.basis
        AND (s.details->>'target_id'=l.target_id OR
            (s.details->>'target_phase'='draft' AND s.details->>'target_id'=l.lineage))
        AND (s.details->>'disposition' NOT IN ('changes_requested','needs_look')
            OR (l.target_id<>ALL(",
    )
    .push_bind(dismissed.to_vec())
    .push(") AND COALESCE(l.lineage,'')<>ALL(")
    .push_bind(dismissed.to_vec())
    .push(")))");
}

fn order_field(
    q: &mut QueryBuilder<Postgres>,
    schema: &Value,
    name: &str,
    choices: bool,
    descending: bool,
) {
    if choices && let Some(entry) = field(schema, name).filter(|entry| entry["kind"] == "choice") {
        q.push("CASE WHEN (metadata ->> ")
            .push_bind(name)
            .push(") IS NULL THEN NULL ELSE COALESCE(array_position(")
            .push_bind(
                array(&entry["choices"])
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect::<Vec<_>>(),
            )
            .push("::text[], metadata ->> ")
            .push_bind(name)
            .push("),2147483647) END");
    } else {
        match field(schema, name).and_then(|f| f["kind"].as_str()) {
            Some("number") => {
                q.push("(metadata ->> ").push_bind(name).push(")::numeric");
            }
            Some("boolean") => {
                q.push("(metadata ->> ").push_bind(name).push(")::boolean");
            }
            _ => {
                q.push("(metadata ->> ")
                    .push_bind(name)
                    .push(") COLLATE \"C\"");
            }
        }
    }
    q.push(if descending {
        " DESC NULLS LAST,"
    } else {
        " ASC NULLS LAST,"
    });
}

// Swift freezes ordinary reference windows up to this size. The SQL row bound
// uses 100 bytes as a conservative minimum for each encoded reference.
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

pub(crate) struct PageAccess<'a> {
    pub auth: &'a Admission,
    pub snapshots: SnapshotStorage<'a>,
}

pub(crate) enum SnapshotStorage<'a> {
    ReadOnly,
    Deferred(&'a mut Option<PendingSnapshot>),
    Inline,
}

pub(crate) struct PendingSnapshot {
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
        let mut rows: Vec<Value> = serde_json::from_value(
            crate::projects::read_receipt_payload(db, payload)
                .await
                .map_err(|error| match error {
                    crate::Error::ResultExpired | crate::Error::Conflict => reset(),
                    other => other.into(),
                })?,
        )
        .map_err(|_| reset())?;
        for row in &mut rows {
            if let Value::Array(fields) = row {
                if fields.len() != SNAPSHOT_FIELDS.len() {
                    return Err(reset());
                }
                *row = Value::Object(
                    SNAPSHOT_FIELDS
                        .iter()
                        .map(|key| (*key).to_owned())
                        .zip(std::mem::take(fields))
                        .collect(),
                );
            }
        }
        if !(1..rows.len()).contains(&offset) {
            return Err(reset());
        }
        Ok((id, offset, rows))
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
        .map_err(|_| crate::Error::Conflict)?;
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

impl PendingSnapshot {
    // Use a write-admitted READ COMMITTED transaction. A concurrent cleanup can
    // remove an expired row after the page's repeatable-read snapshot was taken.
    pub(crate) async fn save(self, db: &mut PgConnection) -> Result<(), Fault> {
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

pub(super) async fn page(
    db: &mut PgConnection,
    round: &Record,
    manifest: Option<&Record>,
    definition: &Record,
    args: &Value,
    access: &mut PageAccess<'_>,
    method: Method,
) -> Result<ItemPage, Fault> {
    let auth = access.auth;
    let limit = bound(args, "limit", 100, 1, 100)? as usize;
    let schema = &definition.body["schema"];
    let parsed = Definition::parse(schema, required(&round.body, "type_id")?)?;
    let list = config(args.get("list"), schema)?;
    let filter = filter(args, &parsed)?;
    let scope = WindowScope::new(auth, method, round, args);
    let (snapshot, offset, refs, total, counts) = if let Some(cursor) = args.get("cursor") {
        let (snapshot, offset, refs) = scope.load(db, auth, cursor).await?;
        let mut counts = serde_json::Map::new();
        for row in &refs {
            let disposition = required(row, "disposition")?;
            let count = counts.get(disposition).and_then(Value::as_i64).unwrap_or(0);
            counts.insert(disposition.to_owned(), json!(count + 1));
        }
        let total = refs.len();
        (Some(snapshot), offset, refs, total, counts)
    } else {
        let mut q = input(round, manifest, &filter);
        q.push("SELECT disposition,count(*) FROM selected GROUP BY disposition");
        let summaries: Vec<(String, i64)> = q.build_query_as().fetch_all(&mut *db).await?;
        let total = summaries.iter().map(|(_, count)| *count).sum::<i64>();
        let counts = summaries
            .into_iter()
            .map(|(name, count)| (name, json!(count)))
            .collect();
        if method == Method::ItemCounts {
            return Ok(ItemPage {
                summary: summary(round, total as usize, counts),
                rows: Vec::new(),
            });
        }
        if total > MAX_SNAPSHOT_ROWS {
            return Err(Fault::rule("RESULT_TOO_LARGE"));
        }
        let refs = ordered_rows(db, round, manifest, &filter, &list, schema, total).await?;
        let snapshot = match &mut access.snapshots {
            _ if refs.len() <= limit => None,
            SnapshotStorage::ReadOnly => None,
            storage => {
                let pending = scope.prepare(&refs, manifest.is_some_and(is_paged))?;
                let id = pending.id;
                if let SnapshotStorage::Deferred(slot) = storage {
                    **slot = Some(pending);
                } else {
                    pending.save(db).await?;
                }
                Some(id)
            }
        };
        (snapshot, 0, refs, total as usize, counts)
    };
    let groups = group_counts(db, round.project(), &refs, &list.groups, offset, limit).await?;
    let mut rows = Vec::new();
    for (index, reference) in refs.into_iter().skip(offset).take(limit).enumerate() {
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
        if auth.owner {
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
                    "item_count":groups[index][level]})
                    })
                    .collect::<Vec<_>>()
            );
            if let Some(id) = item.body.get("task_id") {
                reference["task_id"] = id.clone();
            }
            reference["task"] = task.clone();
            let current = suggestions(db, round, &item, &target).await?.1;
            let choices: BTreeSet<_> = current
                .iter()
                .filter_map(|s| s["disposition"].as_str())
                .collect();
            if !choices.is_empty() {
                reference["agent_suggestion_dispositions"] = json!(choices);
            }
        }
        rows.push(ItemRow {
            reference,
            item,
            target,
            task,
        });
    }

    let next = offset + rows.len();
    let mut summary = summary(round, total, counts);
    summary["has_more"] = json!(next < total);
    summary["next_cursor"] = match (next < total, snapshot) {
        (true, Some(id)) => seal(auth, &scope.binding, &json!([id, next]))?,
        // A read-only first page can report more rows without issuing a new cursor.
        _ => Value::Null,
    };
    Ok(ItemPage { summary, rows })
}

fn summary(round: &Record, total: usize, counts: serde_json::Map<String, Value>) -> Value {
    json!({"round_id":round.id(),"total":total,"counts":counts,
        "snapshot":true,"requires_current_observation":true})
}

async fn group_counts(
    db: &mut PgConnection,
    project: &str,
    refs: &[Value],
    groups: &[&str],
    offset: usize,
    limit: usize,
) -> Result<Vec<Vec<i64>>, Fault> {
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    // Partition the frozen index by values on its immutable targets, then page it.
    let mut q = QueryBuilder::<Postgres>::new("SELECT ARRAY[");
    for level in 0..groups.len() {
        if level > 0 {
            q.push(",");
        }
        q.push("count(*) OVER (PARTITION BY ");
        for (i, field) in groups[..=level].iter().enumerate() {
            if i > 0 {
                q.push(",");
            }
            q.push("t.details->'metadata'->")
                .push_bind(*field)
                .push("::text");
        }
        q.push(")");
    }
    q.push("] FROM jsonb_array_elements(")
        .push_bind(sqlx::types::Json(refs))
        .push(
            "::jsonb) WITH ORDINALITY AS r(entry, position)
         JOIN checklist.media_records t ON t.id=r.entry->>'target_id'
            AND t.family='media_item_target' AND t.item_id=r.entry->>'id'
         WHERE t.project_id=",
        )
        .push_bind(project)
        .push(" ORDER BY position LIMIT ")
        .push_bind(limit as i64)
        .push(" OFFSET ")
        .push_bind(offset as i64);
    let counts = q.build_query_scalar().fetch_all(db).await?;
    if counts.len() != (refs.len() - offset).min(limit) {
        return Err(Fault::rule("CURSOR_RESET"));
    }
    Ok(counts)
}

async fn ordered_rows(
    db: &mut PgConnection,
    round: &Record,
    manifest: Option<&Record>,
    filter: &Filter<'_>,
    list: &List<'_>,
    schema: &Value,
    limit: i64,
) -> Result<Vec<Value>, Fault> {
    let mut q = input(round, manifest, filter);
    q.push("SELECT jsonb_build_object('id',id,'revision',revision,'target_id',target_id,'order',item_order,
        'decision_id',decision_id,'disposition',disposition,
        '_manifest_revision',target_revision,'_manifest_basis',review_basis_signature) FROM selected ORDER BY ");
    for name in &list.groups {
        order_field(&mut q, schema, name, true, false);
    }
    for sort in &list.sorts {
        if let Some(name) = sort.key {
            order_field(
                &mut q,
                schema,
                name,
                sort.order == "declared_choice_order",
                sort.order == "descending",
            );
        } else {
            q.push(if sort.field == "title" {
                "title COLLATE \"C\""
            } else {
                "item_order"
            });
            q.push(if sort.order == "descending" {
                " DESC,"
            } else {
                " ASC,"
            });
        }
    }
    q.push("id COLLATE \"C\" LIMIT ").push_bind(limit);
    Ok(q.build_query_scalar().fetch_all(&mut *db).await?)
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
        round,
        manifest.as_ref(),
        &definition,
        args,
        access,
        method,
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
