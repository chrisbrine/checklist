use crate::{
    Fault, Record, SUGGESTION, TARGET, array, id, manifest as membership, pick,
    records::{Row, child, decode, required, select},
    rounds::{draft_target, manifest, parts, preview, task},
    targets::target_candidates,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use uuid::Uuid;

pub(super) const DECISION: &str = "media_owner_decision";

pub(crate) async fn owner_item(
    db: &mut PgConnection,
    round: &Record,
    item: &Record,
) -> Result<Value, Fault> {
    let (target, published) = selected_target(db, round, item).await?;
    let decision = decision(db, item).await?;
    let candidates = target_candidates(db, item, &target).await?;
    let mut result = item.body.clone();
    result["published"] = json!(published);
    result["task"] = task(db, item).await?;
    result["candidates"] = json!(candidates.iter().map(|r| &r.body).collect::<Vec<_>>());
    let (history, current) = suggestions(db, round, item, &target).await?;
    result["suggestions"] = json!(history);
    result["agent_suggestions"] = json!(current);
    result["disposition"] = json!(owner_disposition(
        decision.as_ref(),
        &target,
        item,
        published
    )?);
    result["originals"] = json!(originals(db, &target, &candidates).await?);
    result["inline_evidence"] = json!(inline_evidence(&target, &candidates));
    result["owner_dispositions"] = if published || round.body["state"] == "draft" {
        json!(["accepted", "changes_requested", "needs_look", "excluded"])
    } else {
        json!([])
    };
    if let Some(decision) = decision {
        if let Some(link) = current_rework(db, item, &target, &decision).await? {
            result["rework_link"] = link;
        }
        result["decision"] = decision.body;
    }
    result["target"] = owner_target(db, round, item, target, published).await?;
    Ok(result)
}

async fn owner_target(
    db: &mut PgConnection,
    round: &Record,
    item: &Record,
    target: Record,
    published: bool,
) -> Result<Value, Fault> {
    let prospective = if round.body["state"] == "draft"
        && (target.body["context_id"] != round.body["context_id"]
            || target.body["type_revision_id"] != round.body["type_revision_id"])
    {
        let (definition, context) = parts(db, round).await?;
        Some(preview(db, item, &target, &definition, &context).await?)
    } else {
        None
    };
    let mut result = target.body;
    if let Some(shape) = prospective {
        // The Draft identity and originals are retained. The owner inspects
        // the basis that the current round would actually publish.
        result["stored_review_basis_signature"] = result["review_basis_signature"].clone();
        for (field, value) in shape
            .as_object()
            .ok_or_else(|| Fault::rule("CANONICAL_RECORD_INVALID"))?
        {
            result[field] = value.clone();
        }
    } else if published {
        result["manifest_id"] = round.body["manifest_id"].clone();
    }
    Ok(result)
}

fn owner_disposition<'a>(
    decision: Option<&'a Record>,
    target: &Record,
    item: &Record,
    published: bool,
) -> Result<&'a str, Fault> {
    Ok(match decision {
        Some(d) if d.body["disposition"] == "withdrawn" => "pending",
        Some(d) if d.body["review_basis_signature"] == target.body["review_basis_signature"] => {
            required(&d.body, "disposition")?
        }
        Some(_) => "stale",
        None if published && item.body["stale_predecessor_decision_id"].is_string() => "stale",
        None => "pending",
    })
}

pub async fn selected_target(
    db: &mut PgConnection,
    round: &Record,
    item: &Record,
) -> Result<(Record, bool), Fault> {
    let manifest = manifest(db, round).await?;
    let member = match &manifest {
        Some(manifest) => membership::member(db, manifest, item.id()).await?,
        None => None,
    };
    match member {
        Some(member) => Ok((exact_target(db, item, &member).await?, true)),
        None => Ok((draft_target(db, item).await?, false)),
    }
}

pub(crate) async fn exact_target(
    db: &mut PgConnection,
    item: &Record,
    member: &Value,
) -> Result<Record, Fault> {
    let target = child(
        db,
        item.project(),
        TARGET,
        required(member, "target_id")?,
        "item_id",
        item.id(),
    )
    .await?;
    if target.body["review_basis_signature"] != member["review_basis_signature"]
        || target.body["revision"] != member["target_revision"]
    {
        return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
    }
    Ok(target)
}

async fn decision(db: &mut PgConnection, item: &Record) -> Result<Option<Record>, Fault> {
    match item.body["last_decision_id"].as_str() {
        Some(id) => Ok(Some(
            child(db, item.project(), DECISION, id, "item_id", item.id()).await?,
        )),
        None => Ok(None),
    }
}

pub(super) async fn current_rework(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
    decision: &Record,
) -> Result<Option<Value>, Fault> {
    if decision.body["review_basis_signature"] != target.body["review_basis_signature"]
        || !matches!(
            decision.body["disposition"].as_str(),
            Some("changes_requested" | "needs_look")
        )
    {
        return Ok(None);
    }
    Ok(sqlx::query_scalar(include_str!("current_rework.sql"))
        .bind(item.project())
        .bind(item.id())
        .bind(decision.id())
        .fetch_optional(db)
        .await?)
}

async fn originals(
    db: &mut PgConnection,
    target: &Record,
    candidates: &[Record],
) -> Result<Vec<Value>, Fault> {
    let mut result = Vec::new();
    for value in array(&target.body["attachment_reference_ids"]) {
        let reference = id(value)?;
        let original: Option<Value> = sqlx::query_scalar(include_str!("held_original.sql"))
            .bind(target.project())
            .bind(reference)
            .bind(target.body["attachment_owner_id"].as_str())
            .fetch_optional(&mut *db)
            .await?;
        result.push(original.unwrap_or_else(|| {
            json!({"reference_id":reference,
            "availability":"unavailable","unavailable_reason":"missing"})
        }));
    }
    let mut seen = BTreeSet::new();
    for slot in managed_slots(candidates) {
        let reference = required(slot, "object_id")?;
        if !seen.insert(reference) {
            continue;
        }
        let original = managed_original(db, target, slot).await?;
        result.push(match original {
            Some(original) => json!({"reference_id":reference,"object_id":reference,
                "object_version":original.version,"name":original.name,"size":original.size,
                "sha256":original.sha256,"availability":"available"}),
            None => json!({"reference_id":reference,"availability":"unavailable",
                "unavailable_reason":"reference_unavailable"}),
        });
    }
    Ok(result)
}

fn inline_evidence(target: &Record, candidates: &[Record]) -> Vec<Value> {
    candidates
        .iter()
        .flat_map(|candidate| {
            array(&candidate.body["slots"]).iter().filter_map(|slot| {
                let text = slot["text"].as_str()?;
                Some(json!({
                    "kind":"inline","candidate_id":candidate.id(),"slot_id":slot["slot_id"],
                    "target_id":target.id(),"target_revision":target.revision(),
                    "size":text.len(),"sha256":checklist_domain::media_authoring::sha256(text.as_bytes())
                }))
            })
        })
        .collect()
}

pub fn managed_slots(candidates: &[Record]) -> impl Iterator<Item = &Value> {
    candidates
        .iter()
        .flat_map(|candidate| array(&candidate.body["slots"]))
        .filter(|slot| slot["object_id"].is_string())
}

#[derive(sqlx::FromRow)]
pub struct ManagedOriginal {
    pub id: Uuid,
    pub bucket: String,
    pub key: String,
    pub version: i64,
    pub name: String,
    pub size: i64,
    pub sha256: String,
}

pub async fn managed_original(
    db: &mut PgConnection,
    target: &Record,
    slot: &Value,
) -> Result<Option<ManagedOriginal>, Fault> {
    let object: Uuid = required(slot, "object_id")?
        .parse()
        .map_err(|_| Fault::rule("CANONICAL_RECORD_INVALID"))?;
    Ok(sqlx::query_as(include_str!("managed_original.sql"))
        .bind(target.project())
        .bind(target.id())
        .bind(object)
        .bind(slot["object_ticket_id"].as_str())
        .bind(slot["object_version"].as_i64())
        .bind(slot["size"].as_i64())
        .bind(slot["sha256"].as_str())
        .fetch_optional(db)
        .await?)
}

pub(crate) async fn suggestions(
    db: &mut PgConnection,
    round: &Record,
    item: &Record,
    target: &Record,
) -> Result<(Vec<Value>, Vec<Value>), Fault> {
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "{} WHERE project_id=$1 AND family='media_suggestion'
        AND round_id=$2 AND item_id=$3 ORDER BY storage_order DESC LIMIT 100",
        select()
    )))
    .bind(item.project())
    .bind(round.id())
    .bind(item.id())
    .fetch_all(&mut *db)
    .await?;
    let mut history = Vec::new();
    let mut current = Vec::new();
    for row in rows {
        let mut suggestion = decode(db, SUGGESTION, row).await?.body;
        let lineage = target.body["published_from_target_id"].as_str();
        let selected = suggestion["target_id"] == target.id()
            || (suggestion["target_phase"] == "draft"
                && lineage.is_some_and(|id| suggestion["target_id"] == id));
        let stale = !selected
            || suggestion["review_basis_signature"] != target.body["review_basis_signature"];
        let dismissed = matches!(
            suggestion["disposition"].as_str(),
            Some("changes_requested" | "needs_look")
        ) && round.body["dismissed_suggestions"].as_object().is_some_and(
            |values| {
                values.values().any(|entry| {
                    entry["target_id"] == target.id()
                        || lineage.is_some_and(|id| entry["target_id"] == id)
                })
            },
        );
        suggestion["display_only"] = json!(true);
        suggestion["stale"] = json!(stale || dismissed);
        suggestion["dismissed"] = json!(dismissed);
        if !suggestion["source"].is_string() {
            suggestion["source"] = json!("agent");
        }
        suggestion["source_label"] = json!("Recorded worker");
        suggestion["author_display"] = suggestion["source_label"].clone();
        if !stale && !dismissed {
            let mut safe = pick(
                &suggestion,
                &["id", "disposition", "note", "author_display", "source"],
            );
            if safe.get("note").is_none() {
                safe["note"] = json!("");
            }
            current.push(safe);
        }
        history.push(suggestion);
    }
    Ok((history, current))
}
