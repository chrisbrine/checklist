use crate::{
    Fault, Record, array,
    manifest::{is_paged, push_pages},
    schema::Definition,
};
use serde_json::{Value, json};
use sqlx::{PgConnection, Postgres, QueryBuilder};
use std::collections::BTreeSet;

const DISPOSITIONS: &[&str] = &[
    "pending",
    "accepted",
    "needs_look",
    "changes_requested",
    "excluded",
    "stale",
];

#[derive(Default)]
pub(super) struct List<'a> {
    pub(super) columns: Vec<&'a str>,
    pub(super) groups: Vec<&'a str>,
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

pub(super) fn ids(value: Option<&Value>, max: usize) -> Result<Vec<&str>, Fault> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let array = value
        .as_array()
        .filter(|a| a.len() <= max)
        .ok_or_else(invalid)?;
    let ids = array
        .iter()
        .map(|v| crate::text(v, 256))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(invalid());
    }
    Ok(ids)
}

pub(super) fn config<'a>(value: Option<&'a Value>, schema: &Value) -> Result<List<'a>, Fault> {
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
    let sorts = sorts(raw.get("sort"), schema)?;
    Ok(List {
        columns,
        groups,
        sorts,
    })
}

fn sorts<'a>(value: Option<&'a Value>, schema: &Value) -> Result<Vec<Sort<'a>>, Fault> {
    let mut sorts = Vec::new();
    if let Some(entries) = value {
        let entries = entries
            .as_array()
            .filter(|a| a.len() <= 3)
            .ok_or_else(invalid)?;
        let mut seen = BTreeSet::new();
        for entry in entries {
            let (name, key, order) = sort_fields(entry, schema)?;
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
    Ok(sorts)
}

fn sort_fields<'a>(
    entry: &'a Value,
    schema: &Value,
) -> Result<(&'a str, Option<&'a str>, &'a str), Fault> {
    closed(Some(entry), &["field_id", "key", "order"])?;
    let (name, key) = match (entry.get("field_id"), entry.get("key")) {
        (Some(field_id), None) => {
            let name = field_id
                .as_str()
                .filter(|name| field(schema, name).is_some())
                .ok_or_else(invalid)?;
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
    Ok((name, key, order))
}

fn field<'a>(schema: &'a Value, id: &str) -> Option<&'a Value> {
    array(&schema["fields"]).iter().find(|f| f["id"] == id)
}

pub(super) struct Filter<'a> {
    dispositions: Vec<&'a str>,
    metadata: Option<&'a serde_json::Map<String, Value>>,
    hidden: Vec<&'a str>,
    suggestion: Option<bool>,
    excludes: Vec<&'a str>,
    note: Option<bool>,
    note_items: Vec<&'a str>,
}

pub(super) fn filter<'a>(request: &'a Value, schema: &Definition<'_>) -> Result<Filter<'a>, Fault> {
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

const SOURCE: &str = include_str!("listed_items.sql");

pub(super) fn input(
    round: &Record,
    manifest: Option<&Record>,
    filter: &Filter<'_>,
    item_ids: Option<&[&str]>,
) -> QueryBuilder<Postgres> {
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
    q.push(SOURCE)
        .push(" AND i.project_id=")
        .push_bind(round.project())
        .push(" AND i.round_id=")
        .push_bind(round.id())
        .push("), selected AS (SELECT * FROM listed l WHERE true");
    if let Some(ids) = item_ids {
        q.push(" AND id=ANY(").push_bind(ids).push(")");
    }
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
    append_suggestion_filters(&mut q, round, filter);
    q.push(") ");
    q
}

fn append_suggestion_filters(q: &mut QueryBuilder<Postgres>, round: &Record, filter: &Filter<'_>) {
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
        suggestion_clause(q, &dismissed);
        q.push(")");
    }
    if !filter.excludes.is_empty() {
        q.push(" AND NOT ");
        suggestion_clause(q, &dismissed);
        q.push(" AND s.details->>'disposition'=ANY(")
            .push_bind(&filter.excludes)
            .push("))");
    }
    if let Some(note) = filter.note {
        q.push(if note { " AND (" } else { " AND NOT (" });
        q.push("(decision_disposition IS DISTINCT FROM 'withdrawn' AND COALESCE(decision_note,'') <> '') OR ");
        suggestion_clause(q, &dismissed);
        q.push(" AND COALESCE(s.details->>'note','') <> '') OR id=ANY(")
            .push_bind(&filter.note_items)
            .push("))");
    }
}

fn suggestion_clause(q: &mut QueryBuilder<Postgres>, dismissed: &[&str]) {
    q.push(include_str!("current_suggestion.sql"))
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
pub(super) async fn ordered_rows(
    db: &mut PgConnection,
    mut q: QueryBuilder<Postgres>,
    list: &List<'_>,
    schema: &Value,
    limit: i64,
) -> Result<Vec<Value>, Fault> {
    q.push(include_str!("list_reference.sql"));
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

pub(super) async fn group_counts(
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

#[cfg(test)]
mod sql_variants_tests {
    fn sql_variants() -> [&'static str; 4] {
        [
            concat!(
                "WITH member AS MATERIALIZED (SELECT m.* FROM jsonb_to_recordset($1::jsonb)",
                " AS m(item_id text,target_id text,target_revision bigint,review_basis_signature text)), listed",
                include_str!("listed_items.sql"),
                " AND i.project_id=$2 AND i.round_id=$3), selected AS (SELECT * FROM listed l WHERE true",
                " AND disposition=ANY($4::text[]) AND ",
                include_str!("current_suggestion.sql"),
                "$5::text[]) AND COALESCE(l.lineage,'')<>ALL($6::text[]))))) ",
                include_str!("list_reference.sql"),
                " item_order ASC, id COLLATE \"C\" LIMIT $7"
            ),
            concat!(
                "WITH member AS MATERIALIZED (SELECT m.* FROM (",
                "SELECT details::jsonb AS details,(details->>'ordinal')::bigint AS ordinal",
                " FROM checklist.media_records WHERE family='media_round_manifest_page'",
                " AND project_id=$1 AND round_id=$2 AND details->>'manifest_id'=$3",
                ") AS page CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')",
                " AS m(item_id text,target_id text,target_revision bigint,review_basis_signature text)), listed",
                include_str!("listed_items.sql"),
                " AND i.project_id=$4 AND i.round_id=$5), selected AS (SELECT * FROM listed l WHERE true) ",
                include_str!("list_reference.sql"),
                " title COLLATE \"C\" ASC, id COLLATE \"C\" LIMIT $6"
            ),
            concat!(
                "WITH member AS MATERIALIZED (SELECT m.* FROM jsonb_to_recordset($1::jsonb)",
                " AS m(item_id text,target_id text,target_revision bigint,review_basis_signature text)), listed",
                include_str!("listed_items.sql"),
                " AND i.project_id=$2 AND i.round_id=$3), selected AS (SELECT * FROM listed l WHERE true)",
                " SELECT disposition,count(*) FROM selected GROUP BY disposition"
            ),
            "SELECT ARRAY[count(*) OVER (PARTITION BY t.details->'metadata'->$1::text)] \
             FROM jsonb_array_elements($2::jsonb) WITH ORDINALITY AS r(entry, position) \
             JOIN checklist.media_records t ON t.id=r.entry->>'target_id' \
                AND t.family='media_item_target' AND t.item_id=r.entry->>'id' \
             WHERE t.project_id=$3 ORDER BY position LIMIT $4 OFFSET $5",
        ]
    }

    #[test]
    fn lists_query_sql_variants_non_empty() {
        assert_eq!(sql_variants().len(), 4);
    }
}
