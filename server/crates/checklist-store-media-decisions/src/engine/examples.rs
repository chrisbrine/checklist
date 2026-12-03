use super::{
    Admission, DECISION, Fault, Record, array, decisions, entity, get, item, media, round, rule,
};
use base64::Engine;
use ring::aead;
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;

pub(super) async fn list(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &aead::LessSafeKey,
) -> Result<Value, Fault> {
    let display = round(db, project, args).await?;
    let selected = item(db, &display, &args["item_id"]).await?;
    let options = args
        .get("examples")
        .cloned()
        .unwrap_or_else(|| json!({"enabled":false}));
    let Options {
        enabled,
        expanded,
        size,
        targets,
        matching,
    } = parse_options(&options, args)?;
    if !enabled || !expanded {
        return Ok(json!({"collapsed":true,"examples":[],"has_more":false,"next_cursor":null}));
    }
    let mut metadata = json!({});
    if !matching.is_empty() {
        let (source, _) = media::reads::selected_target(db, &display, &selected).await?;
        for field in matching {
            let Some(value) = source.body["metadata"].get(field) else {
                return Ok(
                    json!({"collapsed":false,"examples":[],"has_more":false,"next_cursor":null}),
                );
            };
            metadata[field] = value.clone();
        }
    }
    // Page positions bind the exact list and removal epoch. Contents are always
    // revalidated before projection, including changed applicability and bytes.
    let candidates = candidates(db, project, &display, &options, &targets, &metadata).await?;
    let scope = json!([
        "media-examples",
        auth.binding,
        display.id(),
        selected.id(),
        options,
        candidates
    ]);
    let from = decisions::open_cursor(key, &scope, args, 0)?;
    let end = (from + size).min(candidates.len().min(64) as i64);
    let mut examples = Vec::new();
    for (target, decision) in candidates
        .iter()
        .skip(from as usize)
        .take((end - from).max(0) as usize)
    {
        if let Some(example) = approved(db, &display, target, decision).await? {
            examples.push(example);
        }
    }
    let more = end < candidates.len().min(64) as i64;
    Ok(
        json!({"collapsed":false,"examples":examples,"has_more":more,
        "capped":candidates.len()>64,"candidate_cap":64,"display_only":true,"grants_current_approval":false,
        "next_cursor":if more {json!(decisions::seal_cursor(key,&scope,end)?)}else{Value::Null}}),
    )
}

fn ids<'a>(options: &'a Value, key: &str, max: usize) -> Result<Vec<&'a str>, Fault> {
    let Some(field) = options.get(key) else {
        return Ok(Vec::new());
    };
    let values = field
        .as_array()
        .filter(|v| v.len() <= max)
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let ids = values
        .iter()
        .map(|value| entity(value).map_err(rule))
        .collect::<Result<Vec<_>, _>>()?;
    if ids.iter().collect::<BTreeSet<_>>().len() != ids.len() {
        return Err(rule("INVALID_INPUT"));
    }
    Ok(ids)
}

pub(super) async fn approved(
    db: &mut PgConnection,
    display: &Record,
    target_id: &str,
    decision_id: &str,
) -> Result<Option<Value>, Fault> {
    let project = display.project();
    let target = media::get_record(db, project, media::TARGET, target_id).await?;
    let source = round(db, project, &target.body).await?;
    let item = item(db, &source, &target.body["item_id"]).await?;
    if !source_eligible(display, &source, &item, decision_id) {
        return Ok(None);
    }
    let decision = media::get_record(db, project, DECISION, decision_id).await?;
    if !decision_matches(
        db,
        (project, target_id, decision_id),
        &decision,
        &target,
        &source,
        &item,
    )
    .await?
    {
        return Ok(None);
    }
    let basis = &target.body["review_basis_signature"];
    let manifest = get(db, project, media::MANIFEST, &decision.body["manifest_id"]).await?;
    if manifest.body["round_id"] != source.id()
        || manifest.body["digest"] != decision.body["manifest_digest"]
        || !contains(db, &manifest, &item, &target).await?
    {
        return Ok(None);
    }
    let (current, published) = media::reads::selected_target(db, &source, &item).await?;
    if !published || current.body["review_basis_signature"] != *basis {
        return Ok(None);
    }
    let candidates = media::targets::target_candidates(db, &item, &target).await?;
    let Some(winner) = candidates
        .iter()
        .find(|candidate| decision.body["winner_id"] == candidate.id())
    else {
        return Ok(None);
    };
    if !managed_originals(db, &target, &candidates).await? {
        return Ok(None);
    }
    let references = original_references(winner);
    Ok(Some(
        json!({"target_id":target_id,"item_id":item.id(),"round_id":source.id(),
        "type_id":source.body["type_id"],"decision_id":decision_id,"title":target.body["title"],
        "metadata":target.body["metadata"],"winner_id":winner.id(),"slots":winner.body["slots"],
        "review_basis_signature":basis,"context_id":target.body["context_id"],
        "type_revision_id":target.body["type_revision_id"],"original_references":references,
        "decision_created_at":decision.body["created_at"],"decision_origin":"human_ui",
        "decision_author_session_id":"human","round_title":source.body["title"],
        "source_name":winner.body["source_name"].as_str().unwrap_or("Captured text"),
        "historical_context_label":"Historical owner-accepted example — no current approval",
        "display_only":true,"grants_current_approval":false}),
    ))
}

async fn contains(
    db: &mut PgConnection,
    manifest: &Record,
    item: &Record,
    target: &Record,
) -> Result<bool, Fault> {
    let mut page = 0;
    while let Some(members) = media::manifest::manifest_member_page(db, manifest, page).await? {
        if members.iter().any(|member| {
            member["item_id"] == item.id()
                && member["target_id"] == target.id()
                && member["review_basis_signature"] == target.body["review_basis_signature"]
        }) {
            return Ok(true);
        }
        page += 1;
    }
    Ok(false)
}

struct Options<'a> {
    enabled: bool,
    expanded: bool,
    size: i64,
    targets: Vec<&'a str>,
    matching: Vec<&'a str>,
}
fn parse_options<'a>(options: &'a Value, args: &Value) -> Result<Options<'a>, Fault> {
    if options.as_object().is_none_or(|map| {
        map.keys().any(|key| {
            !matches!(
                key.as_str(),
                "enabled" | "target_ids" | "match_fields" | "page_size"
            )
        })
    }) || (options.get("target_ids").is_some() && options.get("match_fields").is_some())
    {
        return Err(rule("INVALID_INPUT"));
    }
    let enabled = options["enabled"]
        .as_bool()
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let expanded = args
        .get("expanded")
        .map_or(Some(false), Value::as_bool)
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let size = options
        .get("page_size")
        .map_or(Some(8), Value::as_i64)
        .filter(|v| (1..=8).contains(v))
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let targets = ids(options, "target_ids", 8)?;
    let matching = ids(options, "match_fields", 3)?;
    Ok(Options {
        enabled,
        expanded,
        size,
        targets,
        matching,
    })
}
async fn decision_matches(
    db: &mut PgConnection,
    address: (&str, &str, &str),
    decision: &Record,
    target: &Record,
    source: &Record,
    item: &Record,
) -> Result<bool, Fault> {
    let (project, target_id, decision_id) = address;
    let proved: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.media_records
         WHERE project_id=$1 AND id=$2 AND family='media_owner_decision'
         AND (origin='owner_verified' AND owner_proof_id IS NOT NULL OR origin='human_ui'))",
    )
    .bind(project)
    .bind(decision_id)
    .fetch_one(&mut *db)
    .await?;
    let basis = &target.body["review_basis_signature"];
    let bytes = target.body["review_basis_base64"]
        .as_str()
        .and_then(|s| base64::engine::general_purpose::STANDARD.decode(s).ok());
    if !proved
        || decision.body["origin"] != "human_ui"
        || decision.body["author_session_id"] != "human"
        || decision.body["disposition"] != "accepted"
        || decision.body["target_id"] != target_id
        || decision.body["item_id"] != item.id()
        || decision.body["round_id"] != source.id()
        || decision.body["review_basis_signature"] != *basis
        || target.body["publication_ready"] != true
        || bytes.is_none_or(|b| *basis != checklist_domain::media_authoring::sha256(&b))
    {
        return Ok(false);
    }
    Ok(true)
}

async fn candidates(
    db: &mut PgConnection,
    project: &str,
    display: &Record,
    options: &Value,
    targets: &[&str],
    metadata: &Value,
) -> Result<Vec<(String, String)>, Fault> {
    let candidates: Vec<(String, String)> = sqlx::query_as(
        "SELECT t.id::text,d.id::text FROM checklist.media_records r
         JOIN checklist.media_records i ON (i.project_id,i.round_id,i.family)=(r.project_id,r.id,'media_item')
         JOIN checklist.media_records d ON d.project_id=i.project_id AND d.id=i.details->>'last_decision_id'
         JOIN checklist.media_records t ON t.project_id=d.project_id AND t.id=d.details->>'target_id'
         WHERE r.project_id=$1 AND r.family='media_round' AND r.id<>$2 AND r.type_id=$3
           AND r.state IN ('open','closed','archived') AND d.family='media_owner_decision'
           AND d.details->>'disposition'='accepted' AND t.family='media_item_target'
           AND (NOT $4 OR t.id=ANY($5)) AND NOT EXISTS (
               SELECT FROM jsonb_each($6) f WHERE t.details->'metadata'->f.key IS DISTINCT FROM f.value
           )
         ORDER BY t.id COLLATE \"C\" LIMIT 65",
    ).bind(project).bind(display.id()).bind(display.body["type_id"].as_str())
        .bind(options.get("target_ids").is_some()).bind(targets).bind(metadata).fetch_all(&mut *db).await?;
    Ok(candidates)
}
async fn managed_originals(
    db: &mut PgConnection,
    target: &Record,
    candidates: &[Record],
) -> Result<bool, Fault> {
    for slot in media::reads::managed_slots(candidates) {
        if media::reads::managed_original(db, target, slot)
            .await?
            .is_none()
        {
            return Ok(false);
        }
    }
    Ok(true)
}
fn original_references(winner: &Record) -> Vec<Value> {
    array(&winner.body["slots"])
        .iter()
        .filter(|slot| slot["object_id"].is_string())
        .map(|slot| {
            json!({"reference_id":slot["object_id"],"attachment_id":slot["attachment_id"],
            "slot_id":slot["slot_id"],"sha256":slot["sha256"],"size":slot["size"]})
        })
        .collect::<Vec<_>>()
}

fn source_eligible(display: &Record, source: &Record, item: &Record, decision_id: &str) -> bool {
    !(source.id() == display.id()
        || source.body["type_id"] != display.body["type_id"]
        || !array(&source.body["attention_ids"]).is_empty()
        || item.body["last_decision_id"] != decision_id)
}
