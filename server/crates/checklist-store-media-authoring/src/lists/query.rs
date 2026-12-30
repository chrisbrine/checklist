use crate::{
    Fault, Record, array,
    manifest::{is_paged, push_pages},
    schema::Definition,
};
use serde::Deserialize;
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
pub(super) struct List {
    pub(super) columns: Vec<String>,
    pub(super) groups: Vec<String>,
    sorts: Vec<Sort>,
}
struct Sort {
    field: String,
    key: Option<String>,
    order: String,
}

fn non_null<'de, D: serde::Deserializer<'de>, T: Deserialize<'de>>(
    de: D,
) -> Result<Option<T>, D::Error> {
    T::deserialize(de).map(Some)
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct ListInput {
    visible_columns: Vec<String>,
    group_by: Vec<String>,
    sort: Vec<SortInput>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct SortInput {
    #[serde(default, deserialize_with = "non_null")]
    field_id: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    key: Option<String>,
    #[serde(default, deserialize_with = "non_null")]
    order: Option<String>,
}

#[derive(Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub(super) struct Filter {
    dispositions: Vec<String>,
    #[serde(deserialize_with = "non_null")]
    metadata: Option<serde_json::Map<String, Value>>,
    hidden_item_ids: Vec<String>,
    #[serde(deserialize_with = "non_null")]
    has_agent_suggestion: Option<bool>,
    agent_suggestion_excludes: Vec<String>,
    #[serde(deserialize_with = "non_null")]
    has_note: Option<bool>,
    note_item_ids: Vec<String>,
}

fn invalid() -> Fault {
    Fault::rule("INVALID_INPUT")
}

fn check_ids(ids: &[String], max: usize) -> Result<(), Fault> {
    let bad = |s: &String| s.trim().is_empty() || s.len() > 256 || s.contains('\0');
    let unique = ids.iter().collect::<BTreeSet<_>>().len() == ids.len();
    (ids.len() <= max && !ids.iter().any(bad) && unique)
        .then_some(())
        .ok_or_else(invalid)
}

pub(super) fn ids(value: Option<&Value>, max: usize) -> Result<Vec<String>, Fault> {
    let Some(value) = value else {
        return Ok(Vec::new());
    };
    let parsed: Vec<String> = serde_json::from_value(value.clone()).map_err(|_| invalid())?;
    check_ids(&parsed, max)?;
    Ok(parsed)
}

pub(super) fn config(value: Option<&Value>, schema: &Value) -> Result<List, Fault> {
    let Some(raw) = value else {
        return Ok(List::default());
    };
    let ListInput {
        visible_columns: columns,
        group_by: groups,
        sort,
    } = serde_json::from_value(raw.clone()).map_err(|_| invalid())?;
    check_ids(&columns, 8)?;
    check_ids(&groups, 2)?;
    if columns
        .iter()
        .chain(&groups)
        .any(|id| field(schema, id).is_none())
        || sort.len() > 3
    {
        return Err(invalid());
    }
    let mut seen = BTreeSet::new();
    let sorts = sort
        .into_iter()
        .map(|entry| parse_sort(entry, schema, &mut seen))
        .collect::<Result<Vec<_>, _>>()?;
    Ok(List {
        columns,
        groups,
        sorts,
    })
}

fn parse_sort(
    entry: SortInput,
    schema: &Value,
    seen: &mut BTreeSet<(String, Option<String>)>,
) -> Result<Sort, Fault> {
    let (name, key) = match (entry.field_id, entry.key) {
        (Some(fid), None) if field(schema, &fid).is_some() => (fid.clone(), Some(fid)),
        (None, Some(k)) if matches!(k.as_str(), "title" | "order") => (k, None),
        _ => return Err(invalid()),
    };
    let order = entry.order.unwrap_or_else(|| "ascending".into());
    let choice = key
        .as_deref()
        .and_then(|n| field(schema, n))
        .is_some_and(|f| f["kind"] == "choice");
    let valid = matches!(order.as_str(), "ascending" | "descending")
        || (order == "declared_choice_order" && choice);
    if !seen.insert((name.clone(), key.clone())) || !valid {
        return Err(invalid());
    }
    Ok(Sort {
        field: name,
        key,
        order,
    })
}

fn field<'a>(schema: &'a Value, id: &str) -> Option<&'a Value> {
    array(&schema["fields"]).iter().find(|f| f["id"] == id)
}

pub(super) fn filter(request: &Value, schema: &Definition<'_>) -> Result<Filter, Fault> {
    let raw: Filter = match request.get("filter") {
        None => Filter::default(),
        Some(v) => serde_json::from_value(v.clone()).map_err(|_| invalid())?,
    };
    check_ids(&raw.dispositions, 6)?;
    check_ids(&raw.agent_suggestion_excludes, 4)?;
    check_ids(&raw.hidden_item_ids, usize::MAX)?;
    check_ids(&raw.note_item_ids, usize::MAX)?;
    let bad_in = |xs: &[String], ok: &[&str]| xs.iter().any(|d| !ok.contains(&d.as_str()));
    if bad_in(&raw.dispositions, DISPOSITIONS)
        || bad_in(&raw.agent_suggestion_excludes, &DISPOSITIONS[1..5])
        || (raw.has_note.is_none() && !raw.note_item_ids.is_empty())
        || raw.metadata.as_ref().is_some_and(|m| m.len() > 3)
    {
        return Err(invalid());
    }
    for (id, value) in raw.metadata.iter().flatten() {
        schema.metadata(id, value)?;
    }
    Ok(raw)
}

const SOURCE: &str = include_str!("listed_items.sql");

pub(super) fn input(
    round: &Record,
    manifest: Option<&Record>,
    filter: &Filter,
    item_ids: Option<&[&str]>,
) -> QueryBuilder<Postgres> {
    let mut q = QueryBuilder::new("WITH member AS MATERIALIZED (");
    if let Some(manifest) = manifest.filter(|record| is_paged(record)) {
        q.push("SELECT m.* FROM (");
        push_pages(&mut q, manifest);
        q.push(") AS page CROSS JOIN LATERAL jsonb_to_recordset(page.details->'items')");
    } else {
        let items = manifest
            .map(|m| m.body["items"].clone())
            .unwrap_or_else(|| json!([]));
        q.push("SELECT m.* FROM jsonb_to_recordset(")
            .push_bind(items)
            .push("::jsonb)");
    }
    q.push(" AS m(item_id text,target_id text,target_revision bigint,review_basis_signature text)), listed")
        .push(SOURCE)
        .push(" AND i.project_id=").push_bind(round.project())
        .push(" AND i.round_id=").push_bind(round.id())
        .push("), selected AS (SELECT * FROM listed l WHERE true");
    if let Some(ids) = item_ids {
        q.push(" AND id=ANY(").push_bind(ids).push(")");
    }
    if !filter.dispositions.is_empty() {
        q.push(" AND disposition=ANY(")
            .push_bind(&filter.dispositions)
            .push(")");
    }
    if !filter.hidden_item_ids.is_empty() {
        q.push(" AND id<>ALL(")
            .push_bind(&filter.hidden_item_ids)
            .push(")");
    }
    if let Some(ref metadata) = filter.metadata {
        q.push(" AND metadata @> ")
            .push_bind(Value::Object(metadata.clone()));
    }
    append_suggestion_filters(&mut q, round, filter);
    q.push(") ");
    q
}

fn append_suggestion_filters(q: &mut QueryBuilder<Postgres>, round: &Record, filter: &Filter) {
    let dismissed: Vec<&str> = round.body["dismissed_suggestions"]
        .as_object()
        .map(|m| m.values().filter_map(|e| e["target_id"].as_str()).collect())
        .unwrap_or_default();
    if let Some(has) = filter.has_agent_suggestion {
        q.push(if has { " AND " } else { " AND NOT " });
        suggestion_clause(q, &dismissed);
        q.push(")");
    }
    if !filter.agent_suggestion_excludes.is_empty() {
        q.push(" AND NOT ");
        suggestion_clause(q, &dismissed);
        q.push(" AND s.details->>'disposition'=ANY(")
            .push_bind(&filter.agent_suggestion_excludes)
            .push("))");
    }
    if let Some(note) = filter.has_note {
        q.push(if note { " AND (" } else { " AND NOT (" });
        q.push("(decision_disposition IS DISTINCT FROM 'withdrawn' AND COALESCE(decision_note,'') <> '') OR ");
        suggestion_clause(q, &dismissed);
        q.push(" AND COALESCE(s.details->>'note','') <> '') OR id=ANY(")
            .push_bind(&filter.note_item_ids)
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
    if choices && let Some(entry) = field(schema, name).filter(|e| e["kind"] == "choice") {
        let opts: Vec<String> = array(&entry["choices"])
            .iter()
            .filter_map(Value::as_str)
            .map(str::to_owned)
            .collect();
        q.push("CASE WHEN (metadata ->> ")
            .push_bind(name)
            .push(") IS NULL THEN NULL ELSE COALESCE(array_position(")
            .push_bind(opts)
            .push("::text[], metadata ->> ")
            .push_bind(name)
            .push("),2147483647) END");
    } else {
        let suffix = match field(schema, name).and_then(|f| f["kind"].as_str()) {
            Some("number") => ")::numeric",
            Some("boolean") => ")::boolean",
            _ => ") COLLATE \"C\"",
        };
        q.push("(metadata ->> ").push_bind(name).push(suffix);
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
    list: &List,
    schema: &Value,
    limit: i64,
) -> Result<Vec<Value>, Fault> {
    q.push(include_str!("list_reference.sql"));
    for name in &list.groups {
        order_field(&mut q, schema, name, true, false);
    }
    for sort in &list.sorts {
        if let Some(ref name) = sort.key {
            let (ch, desc) = (
                sort.order == "declared_choice_order",
                sort.order == "descending",
            );
            order_field(&mut q, schema, name, ch, desc);
            continue;
        }
        let col = if sort.field == "title" {
            "title COLLATE \"C\""
        } else {
            "item_order"
        };
        let dir = if sort.order == "descending" {
            " DESC,"
        } else {
            " ASC,"
        };
        q.push(col).push(dir);
    }
    q.push("id COLLATE \"C\" LIMIT ").push_bind(limit);
    Ok(q.build_query_scalar().fetch_all(&mut *db).await?)
}

fn push_group_partition(q: &mut QueryBuilder<Postgres>, fields: &[String]) {
    for (i, field) in fields.iter().enumerate() {
        let prefix = if i > 0 {
            ",t.details->'metadata'->"
        } else {
            "t.details->'metadata'->"
        };
        q.push(prefix).push_bind(field.clone()).push("::text");
    }
}

pub(super) async fn group_counts(
    db: &mut PgConnection,
    project: &str,
    refs: &[Value],
    groups: &[String],
    offset: usize,
    limit: usize,
) -> Result<Vec<Vec<i64>>, Fault> {
    if groups.is_empty() {
        return Ok(Vec::new());
    }
    // Partition the frozen index by values on its immutable targets, then page it.
    let mut q = QueryBuilder::<Postgres>::new("SELECT ARRAY[");
    for level in 0..groups.len() {
        let sep = if level > 0 { "," } else { "" };
        q.push(sep).push("count(*) OVER (PARTITION BY ");
        push_group_partition(&mut q, &groups[..=level]);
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

    #[test]
    fn check_ids_rejects_nul_bytes() {
        use super::*;
        assert!(check_ids(&["ok-id".into()], 8).is_ok());
        assert!(check_ids(&["bad\0id".into()], 8).is_err());
        assert!(check_ids(&["\0".into()], 8).is_err());
        assert!(ids(Some(&json!(["a", "b\0c"])), 8).is_err());
    }

    #[test]
    fn sort_and_filter_reject_explicit_null_but_allow_absent_optionals() {
        use super::*;
        let schema_json = json!({
            "schema_version": 1,
            "id": "t1",
            "name": "Test",
            "fields": [{"id": "f1", "label": "F1", "kind": "short_text"}]
        });
        assert!(config(Some(&json!({"sort": [{"field_id": "f1"}]})), &schema_json).is_ok());
        assert!(config(Some(&json!({"sort": [{"key": "title"}]})), &schema_json).is_ok());
        for bad_sort in [
            json!({"sort": [{"field_id": "f1", "key": null}]}),
            json!({"sort": [{"field_id": "f1", "order": null}]}),
            json!({"sort": [{"field_id": null, "key": "title"}]}),
            json!({"visible_columns": null}),
            json!({"group_by": null}),
            json!({"sort": null}),
        ] {
            assert!(config(Some(&bad_sort), &schema_json).is_err(), "{bad_sort}");
        }

        let def = Definition::parse(&schema_json, "t1").unwrap();
        assert!(filter(&json!({}), &def).is_ok());
        assert!(filter(&json!({"filter": {}}), &def).is_ok());
        assert!(
            filter(
                &json!({"filter": {"has_note": true, "note_item_ids": ["i1"]}}),
                &def
            )
            .is_ok()
        );
        for bad_filter in [
            json!({"filter": null}),
            json!({"filter": {"metadata": null}}),
            json!({"filter": {"has_agent_suggestion": null}}),
            json!({"filter": {"has_note": null}}),
            json!({"filter": {"dispositions": null}}),
            json!({"filter": {"hidden_item_ids": ["bad\0id"]}}),
            json!({"filter": {"has_note": true, "note_item_ids": ["bad\0id"]}}),
        ] {
            assert!(filter(&bad_filter, &def).is_err(), "{bad_filter}");
        }
    }
}
