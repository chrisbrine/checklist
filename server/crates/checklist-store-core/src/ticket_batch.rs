//! Shared batch ticket key resolution, progress digest, and prerequisite formatting (CL-1006).

use crate::Error;
use checklist_domain::identity::Digest;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{HashMap, HashSet};

pub type ProgressRow = (String, String, i64, i64, i64, String);

pub async fn resolve_task_ids_many(
    db: &mut PgConnection,
    project: &str,
    raws: &[&str],
) -> Result<HashMap<String, Result<String, &'static str>>, Error> {
    if raws.is_empty() {
        return Ok(HashMap::new());
    }
    let rows: Vec<(String, Option<String>)> =
        sqlx::query_as(include_str!("resolve_tasks_many.sql"))
            .bind(project)
            .bind(raws)
            .fetch_all(db)
            .await?;
    let mut by_id = HashSet::with_capacity(rows.len());
    let mut by_key: HashMap<String, Vec<String>> = HashMap::new();
    for (id, key) in rows {
        by_id.insert(id.clone());
        if let Some(k) = key {
            by_key.entry(k).or_default().push(id);
        }
    }
    Ok(raws
        .iter()
        .map(|&raw| {
            let r = if by_id.contains(raw) {
                Ok(raw.to_owned())
            } else {
                match by_key.get(raw).map(Vec::as_slice) {
                    Some([one]) => Ok(one.clone()),
                    Some(_) => Err("CONFLICT"),
                    None => Err("NOT_FOUND"),
                }
            };
            (raw.to_owned(), r)
        })
        .collect())
}

pub fn progress_digests(
    tickets: &HashMap<String, Value>,
    rows: Vec<ProgressRow>,
) -> Result<HashMap<String, String>, Error> {
    let by_key: HashMap<(String, String), (i64, i64, i64, String)> = rows
        .into_iter()
        .map(|(t, k, n, mr, sr, mi)| ((t, k), (n, mr, sr, mi)))
        .collect();
    let mut out = HashMap::with_capacity(tickets.len());
    for (tid, tk) in tickets {
        let sum: Vec<_> = ["attempt", "request", "review", "review_request"]
            .into_iter()
            .map(|k| {
                let (n, mr, sr, mi) = by_key
                    .get(&(tid.clone(), k.to_owned()))
                    .cloned()
                    .unwrap_or((0, 0, 0, String::new()));
                (k, n, mr, sr, mi)
            })
            .collect();
        let d = Digest::canonical(&(
            sum,
            &tk["current_manifest_id"],
            &tk["acceptance_revision"],
            &tk["active_attempt_id"],
            &tk["active_verification_request_id"],
        ))?
        .to_string();
        out.insert(tid.clone(), d);
    }
    Ok(out)
}

#[derive(sqlx::FromRow)]
pub struct PrerequisiteRow {
    pub source_task_id: String,
    pub edge: Value,
    pub target_id: Option<String>,
    pub key: Option<String>,
    pub title: Option<String>,
    pub revision: Option<i64>,
    pub category: Option<String>,
    pub status: Option<String>,
    pub purged: Option<bool>,
    pub archived: Option<bool>,
    pub trashed: Option<bool>,
    pub disposition: Option<String>,
}

fn unresolved_prereq(mut d: Value, edge: &Value) -> Value {
    let lref = edge["target_legacy_ref"]
        .as_str()
        .or(edge["original_target_task_id"].as_str())
        .unwrap_or("unknown ticket");
    d["resolved"] = json!(false);
    d["satisfied"] = json!(false);
    d["legacy_reference"] = json!(lref);
    d["reason"] = json!(format!("Unresolved prerequisite: {lref}."));
    d
}

pub fn format_prerequisite(r: PrerequisiteRow) -> Value {
    let mut d = json!({
        "relation_id": r.edge["id"],
        "required": r.edge["required"].as_bool().unwrap_or(true),
        "state": r.edge["state"],
    });
    let Some(target) = r.target_id else {
        return unresolved_prereq(d, &r.edge);
    };
    let (purged, trashed) = (r.purged == Some(true), r.trashed == Some(true));
    let cat = if purged {
        "purged"
    } else {
        r.category.as_deref().unwrap_or("unknown")
    };
    let disp = r.disposition.as_deref().unwrap_or("open");
    let key = r.key.as_deref().unwrap_or(&target);
    let ok = cat == "done" && !trashed && disp != "superseded";
    let status = if purged {
        "Purged ticket"
    } else {
        r.status.as_deref().unwrap_or("Unknown")
    };
    let title = r.title.as_deref().unwrap_or("");
    for (k, v) in [
        ("resolved", json!(true)),
        ("satisfied", json!(ok)),
        ("task_id", json!(target)),
        ("key", json!(key)),
        ("title", json!(title)),
        ("task_revision", json!(r.revision.unwrap_or(1))),
        ("status_category", json!(cat)),
        ("status_name", json!(status)),
        ("archived", json!(r.archived.unwrap_or(false))),
        ("trashed", json!(trashed)),
        ("disposition", json!(disp)),
    ] {
        d[k] = v;
    }
    if !ok {
        let cond = match (purged, trashed, disp == "superseded") {
            (true, _, _) => "purged",
            (_, true, _) => "trashed",
            (_, _, true) => "superseded duplicate",
            _ => cat,
        };
        d["reason"] = json!(format!(
            "Prerequisite {key} {title:?} must be Done (currently {cond}). Canceled work does not satisfy a prerequisite."
        ));
    }
    d
}

const MAX_CREATE_LINKS: usize = 50;

pub struct CreateLink<'a> {
    pub target: &'a str,
    pub relation: &'a str,
    pub required: bool,
}

fn bad_link(exp: Value) -> (&'static str, Value) {
    ("INVALID_INPUT", json!({"field": "links", "expected": exp}))
}

pub fn parse_create_links<'a>(
    args: &'a Value,
    check_id: fn(&'a Value) -> Option<&'a str>,
) -> Result<Vec<CreateLink<'a>>, (&'static str, Value)> {
    let Some(raw) = args.get("links").filter(|v| !v.is_null()) else {
        return Ok(Vec::new());
    };
    let items = raw
        .as_array()
        .filter(|l| l.len() <= MAX_CREATE_LINKS)
        .ok_or_else(|| {
            (
                "INVALID_INPUT",
                json!({"field": "links", "limit": MAX_CREATE_LINKS, "expected": "array of at most 50 link objects"}),
            )
        })?;
    let (mut seen, mut out) = (
        HashSet::with_capacity(items.len()),
        Vec::with_capacity(items.len()),
    );
    for item in items {
        let l = parse_create_link_item(item, check_id)?;
        if !seen.insert((l.target, l.relation)) {
            return Err((
                "RELATION_EXISTS",
                json!({"field": "links", "target_task_id": l.target, "relation": l.relation}),
            ));
        }
        out.push(l);
    }
    Ok(out)
}

fn parse_create_link_item<'a>(
    item: &'a Value,
    check_id: fn(&'a Value) -> Option<&'a str>,
) -> Result<CreateLink<'a>, (&'static str, Value)> {
    let obj = item.as_object().ok_or_else(|| {
        bad_link(json!(
            "object with target_task_id, optional relation and required"
        ))
    })?;
    if obj
        .keys()
        .any(|k| !matches!(k.as_str(), "target_task_id" | "relation" | "required"))
    {
        return Err(bad_link(json!(
            "only target_task_id, relation and required"
        )));
    }
    let target = obj
        .get("target_task_id")
        .and_then(check_id)
        .ok_or_else(|| bad_link(json!("valid target_task_id")))?;
    let relation = match obj.get("relation").filter(|v| !v.is_null()) {
        None => "depends_on",
        Some(v) => v
            .as_str()
            .filter(|r| matches!(*r, "depends_on" | "related_to" | "parent_child"))
            .ok_or_else(|| bad_link(json!(["depends_on", "related_to", "parent_child"])))?,
    };
    let required = match obj.get("required").filter(|v| !v.is_null()) {
        None => relation == "depends_on",
        Some(v) => v
            .as_bool()
            .ok_or_else(|| bad_link(json!("boolean required")))?,
    };
    Ok(CreateLink {
        target,
        relation,
        required,
    })
}

pub type DraftBatchRow = (String, String, String, Value, Option<Value>, Option<Value>);
pub type DraftMap = HashMap<(String, String), (Value, Value, Value)>;

pub fn decode_draft_batch_rows(raw: Vec<DraftBatchRow>) -> (DraftMap, HashMap<String, Value>) {
    let (mut drafts, mut cands) = (HashMap::new(), HashMap::new());
    for (kind, r, i, body, tgt, def) in raw {
        if kind != "item" {
            cands.insert(i, body);
        } else if let (Some(t), Some(d)) = (tgt, def) {
            drafts.insert((r, i), (body, t, d));
        }
    }
    (drafts, cands)
}

pub fn target_candidate_values<'a>(
    r: &str,
    i: &str,
    tgt: &Value,
    cands: &'a HashMap<String, Value>,
) -> Result<Vec<&'a Value>, Error> {
    if tgt["item_id"] != i || tgt["round_id"] != r {
        return Err(Error::NotFound);
    }
    tgt["candidate_ids"]
        .as_array()
        .into_iter()
        .flatten()
        .map(|v| {
            cands
                .get(v.as_str().ok_or(Error::Conflict)?)
                .ok_or(Error::NotFound)
        })
        .collect()
}

pub fn split_predecessor_rows(
    rows: Vec<(String, String, Value)>,
) -> (HashMap<String, Value>, HashMap<String, Value>) {
    let (mut items, mut tgts) = (HashMap::new(), HashMap::new());
    for (k, id, body) in rows {
        if k == "item" {
            items.insert(id, body);
        } else {
            tgts.insert(id, body);
        }
    }
    (items, tgts)
}
