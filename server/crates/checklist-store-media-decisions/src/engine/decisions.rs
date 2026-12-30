mod write;
use super::{
    Admission, DECISION, Fault, LINK, Method, Record, array, exact_revision, get, item, media,
    new_record, observe, pinned_manifest, round, round_state, rule, string, timestamp,
};
use checklist_domain::media_decisions::{Choice, entity, selected};
pub(super) use checklist_store_media_deletion::helpers::{open_cursor, page_limit, seal_cursor};
use ring::aead;
use serde_json::{Value, json};
use sqlx::PgConnection;

pub async fn apply(
    db: &mut PgConnection,
    project: &str,
    method: Method,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    decide(db, project, DecisionMode::Direct(method), args, auth).await
}

#[derive(Clone, Copy)]
pub(super) enum DecisionMode<'a> {
    Direct(Method),
    CheckBulk,
    ApplyBulk {
        operation: &'a Record,
        chunk: &'a Value,
    },
}

pub(super) async fn decide(
    db: &mut PgConnection,
    project: &str,
    mode: DecisionMode<'_>,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let method = match mode {
        DecisionMode::Direct(method) => method,
        _ => Method::Decide,
    };
    let mut round = round(db, project, args).await?;
    round_state(&round, method)?;
    if method == Method::DismissSuggestion {
        return dismiss(db, &mut round, args).await;
    }
    observe(db, args, &round, auth, false).await?;
    let draft = round.body["state"] == "draft";
    let manifest = pinned_manifest(db, args, &round).await?;
    let entries = if method == Method::Withdraw {
        withdrawal_entries(args)?
    } else {
        selected(args).map_err(rule)?
    };
    let adopted = if method == Method::AdoptSuggestion {
        if entries.len() != 1
            || entries[0].get("winner_id").is_some()
            || entries[0].get("none_fit").is_some()
        {
            return Err(rule("INVALID_INPUT"));
        }
        Some(get(db, project, media::SUGGESTION, &args["suggestion_id"]).await?)
    } else {
        None
    };

    let write = DecisionWrite {
        project,
        method,
        mode,
        args,
        auth,
        round: &round,
        manifest: manifest.as_ref(),
        adopted: adopted.as_ref(),
        draft,
    };
    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        if let Some(value) = write::decide_entry(db, &write, entry).await? {
            results.push(value);
        }
    }
    Ok(json!({"decisions":results}))
}

fn decision_fields(
    round: &Record,
    item: &Record,
    target: &Record,
    manifest: Option<&Record>,
) -> Value {
    let mut fields = json!({
        "round_id":round.id(),"item_id":item.id(),"target_id":target.id(),"item_revision":item.revision()
    });
    for key in [
        "type_revision_id",
        "context_id",
        "context_signature",
        "content_signature",
        "material_definition_signature",
        "candidate_ids",
        "review_basis_signature",
        "review_basis_base64",
    ] {
        fields[key] = target.body[key].clone();
    }
    if let Some(manifest) = manifest {
        fields["manifest_id"] = json!(manifest.id());
        fields["manifest_digest"] = manifest.body["digest"].clone();
    } else {
        fields["target_phase"] = json!("draft");
    }
    fields
}

fn set_choice(fields: &mut Value, input: &Value, choice: Choice<'_>) {
    fields["disposition"] = json!(choice.disposition);
    fields["selection_outcome"] = json!(if choice.winner.is_some() {
        "winner"
    } else if choice.none_fit {
        "none_fit"
    } else {
        "unselected"
    });
    if let Some(id) = choice.winner {
        fields["winner_id"] = json!(id);
        fields["not_selected_candidate_ids"] = json!(
            array(&fields["candidate_ids"])
                .iter()
                .filter(|&value| value != id)
                .collect::<Vec<_>>()
        );
    }
    if choice.none_fit {
        fields["none_fit"] = json!(true);
    }
    for key in ["note", "no_follow_up_reason"] {
        if let Some(text) = input[key].as_str() {
            fields[key] = json!(text.trim());
        }
    }
}

fn withdrawal_entries(args: &Value) -> Result<&[Value], Fault> {
    let entries = args["items"]
        .as_array()
        .filter(|items| (1..=200).contains(&items.len()))
        .ok_or_else(|| rule("INVALID_INPUT"))?;
    let mut ids = std::collections::BTreeSet::new();
    for entry in entries {
        let id = entity(&entry["item_id"]).map_err(rule)?;
        entity(&entry["decision_id"]).map_err(rule)?;
        if !ids.insert(id) || entry.as_object().is_none_or(|map| map.len() != 3) {
            return Err(rule("INVALID_INPUT"));
        }
    }
    Ok(entries)
}

async fn withdrawal(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
    entry: &Value,
) -> Result<Record, Fault> {
    if entry["decision_id"] != item.body["last_decision_id"] {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    let decision = get(db, item.project(), DECISION, &entry["decision_id"]).await?;
    if decision.body["disposition"] == "withdrawn"
        || decision.body["item_id"] != item.id()
        || decision.body["review_basis_signature"] != target.body["review_basis_signature"]
    {
        return Err(rule("MEDIA_BASIS_CHANGED"));
    }
    let used: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT FROM checklist.media_records WHERE project_id=$1 AND
            ((family=$2 AND details->>'decision_id'=$3) OR
             (family=$4 AND details->>'carried_from_decision_id'=$3) OR
             (family='media_item' AND details->>'stale_predecessor_decision_id'=$3)))",
    )
    .bind(item.project())
    .bind(LINK)
    .bind(decision.id())
    .bind(DECISION)
    .fetch_one(db)
    .await?;
    if used {
        return Err(rule("MEDIA_DECISION_IN_USE"));
    }
    Ok(decision)
}

fn same_suggestion_target(suggestion: &Record, target: &Record) -> bool {
    suggestion.body["review_basis_signature"] == target.body["review_basis_signature"]
        && (suggestion.body["target_id"] == target.id()
            || (suggestion.body["target_phase"] == "draft"
                && target.body["published_from_target_id"].is_string()
                && suggestion.body["target_id"] == target.body["published_from_target_id"]))
}

fn current_suggestion(suggestion: &Record, target: &Record, round: &Record) -> bool {
    same_suggestion_target(suggestion, target) && !dismissed(suggestion, target, round)
}

fn dismissed(suggestion: &Record, target: &Record, round: &Record) -> bool {
    matches!(
        suggestion.body["disposition"].as_str(),
        Some("changes_requested" | "needs_look")
    ) && round.body["dismissed_suggestions"]
        .as_object()
        .is_some_and(|markers| {
            markers.contains_key(suggestion.id())
                || markers.values().any(|marker| {
                    marker["target_id"] == target.id()
                        || (marker["target_id"].is_string()
                            && marker["target_id"] == target.body["published_from_target_id"])
                })
        })
}

async fn dismiss(db: &mut PgConnection, round: &mut Record, args: &Value) -> Result<Value, Fault> {
    let mut suggestion = get(
        db,
        round.project(),
        media::SUGGESTION,
        &args["suggestion_id"],
    )
    .await?;
    if suggestion.body["round_id"] != round.id() {
        return Err(rule("NOT_FOUND"));
    }
    if !matches!(
        suggestion.body["disposition"].as_str(),
        Some("changes_requested" | "needs_look")
    ) {
        return Err(rule("INVALID_INPUT"));
    }
    let item = item(db, round, &suggestion.body["item_id"]).await?;
    let (target, _) = media::reads::selected_target(db, round, &item).await?;
    if round.body["dismissed_suggestions"][suggestion.id()].is_null() {
        if !current_suggestion(&suggestion, &target, round) {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        round.body["dismissed_suggestions"][suggestion.id()] =
            json!({"at":timestamp(),"by":"owner","target_id":target.id()});
        round.append_reference(&suggestion)?;
        media::replace_head(db, round).await?;
    }
    suggestion.body["dismissed"] = round.body["dismissed_suggestions"][suggestion.id()].clone();
    suggestion.body["stale"] = json!(true);
    Ok(suggestion.body)
}

pub(super) async fn list(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    key: &aead::LessSafeKey,
) -> Result<Value, Fault> {
    let round = round(db, project, args).await?;
    let limit = args
        .get("limit")
        .map_or(Ok(100), |_| page_limit(args, 100))?;
    let epoch: i64 = sqlx::query_scalar(
        "SELECT epoch FROM checklist.project_removal_fences WHERE project_id=$1",
    )
    .bind(project)
    .fetch_one(&mut *db)
    .await?;
    let scope = json!(["decisions", auth.binding, project, round.id(), epoch]);
    let from = open_cursor(key, &scope, args, 0)?;
    let rows: Vec<(String, i64)> = sqlx::query_as(
        "SELECT id::text,storage_order FROM checklist.media_records
         WHERE project_id=$1 AND family='media_owner_decision' AND round_id=$2 AND storage_order>$3
         ORDER BY storage_order,id LIMIT $4",
    )
    .bind(project)
    .bind(round.id())
    .bind(from)
    .bind(limit + 1)
    .fetch_all(&mut *db)
    .await?;
    let mut decisions = Vec::new();
    let mut end = from;
    for (id, order) in rows.iter().take(limit as usize) {
        let record = media::get_record(db, project, DECISION, id).await?;
        let mut row = json!({});
        copy_decision_fields(&mut row, &record.body);
        row["decision_id"] = json!(id);
        row["decided_at"] = json!(string(&record.body["created_at"])?);
        decisions.push(row);
        end = *order;
    }
    Ok(
        json!({"round_id":round.id(),"decisions":decisions,"rows":decisions,
        "cursor":seal_cursor(key, &scope, from)?,"next_cursor":seal_cursor(key, &scope, end)?,
        "has_more":rows.len() > limit as usize}),
    )
}

fn copy_decision_fields(row: &mut Value, body: &Value) {
    for field in [
        "id",
        "item_id",
        "round_id",
        "project_id",
        "target_id",
        "review_basis_signature",
        "disposition",
        "winner_id",
        "none_fit",
        "note",
        "created_at",
        "withdraws_decision_id",
        "supersedes_decision_id",
    ] {
        if let Some(value) = body.get(field) {
            row[field] = value.clone();
        }
    }
}

struct DecisionWrite<'a> {
    project: &'a str,
    method: Method,
    mode: DecisionMode<'a>,
    args: &'a Value,
    auth: &'a Admission,
    round: &'a Record,
    manifest: Option<&'a Record>,
    adopted: Option<&'a Record>,
    draft: bool,
}
