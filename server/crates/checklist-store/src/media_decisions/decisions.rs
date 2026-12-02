use super::{
    Admission, DECISION, Fault, LINK, Method, Record, array, exact_revision, get, item, media,
    new_record, observe, observed_manifest, round, rule, string, timestamp,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_decisions::{Choice, entity, selected};
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(super) async fn apply(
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
    if method == Method::DismissSuggestion {
        return dismiss(db, &mut round, args).await;
    }
    if method == Method::Withdraw && round.body["state"] != "open" {
        return Err(rule("MEDIA_ROUND_CLOSED"));
    }
    observe(db, args, &round, auth, false).await?;
    let draft = method == Method::Suggest && round.body["state"] == "draft";
    let manifest = if draft {
        if args.get("manifest_id").is_some() || args.get("manifest_digest").is_some() {
            return Err(rule("MEDIA_MANIFEST_CHANGED"));
        }
        None
    } else {
        Some(observed_manifest(db, args, &round).await?)
    };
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

    let mut results = Vec::with_capacity(entries.len());
    for entry in entries {
        let mut item = item(db, &round, &entry["item_id"]).await?;
        exact_revision(entry, &item)?;
        let (target, published) = media::reads::selected_target(db, &round, &item).await?;
        if published == draft
            || (method != Method::Withdraw
                && (entry["target_id"] != target.id()
                    || entry["review_basis_signature"] != target.body["review_basis_signature"]))
        {
            return Err(rule("MEDIA_BASIS_CHANGED"));
        }
        if target.body["publication_ready"] != true {
            return Err(rule("MEDIA_UNRESOLVED"));
        }
        let mut fields = decision_fields(&round, &item, &target, manifest.as_ref());
        let mut refs = vec![round.reference(), item.reference(), target.reference()];
        if let Some(manifest) = &manifest {
            refs.push(manifest.reference());
        }
        for (family, field) in [
            (media::DEFINITION, "type_revision_id"),
            (media::CONTEXT, "context_id"),
        ] {
            refs.push(json!({"type":family,"id":fields[field],"revision":1}));
        }
        refs.extend(array(&fields["candidate_ids"]).iter().map(|id| {
            json!({
                "type":media::CANDIDATE,"id":id,"revision":1
            })
        }));
        if method == Method::Withdraw {
            let prior = withdrawal(db, &item, &target, entry).await?;
            fields["disposition"] = json!("withdrawn");
            fields["selection_outcome"] = json!("unselected");
            fields["withdraws_decision_id"] = json!(prior.id());
        } else {
            let input = if let Some(adopted) = &adopted {
                if adopted.body["round_id"] != round.id()
                    || adopted.body["item_id"] != item.id()
                    || !current_suggestion(adopted, &target, &round)
                {
                    return Err(rule("MEDIA_BASIS_CHANGED"));
                }
                fields["adopted_suggestion_id"] = json!(adopted.id());
                refs.push(adopted.reference());
                &adopted.body
            } else {
                args
            };
            let choice =
                Choice::check(input, entry, array(&fields["candidate_ids"])).map_err(rule)?;
            set_choice(&mut fields, input, choice);
            if method == Method::Suggest {
                let source = args.get("source").map_or(Some("agent"), Value::as_str);
                if !matches!(source, Some("agent" | "check")) {
                    return Err(rule("INVALID_INPUT"));
                }
                fields["source"] = json!(source);
            }
        }
        if matches!(mode, DecisionMode::CheckBulk) {
            continue;
        }
        if let DecisionMode::ApplyBulk { operation, chunk } = mode {
            fields["bulk_operation_id"] = json!(operation.id());
            fields["bulk_chunk_id"] = chunk["id"].clone();
            fields["bulk_command_id"] = chunk["command_id"].clone();
            refs.push(operation.reference());
        }
        let family = if method == Method::Suggest {
            media::SUGGESTION
        } else {
            DECISION
        };
        if family == DECISION
            && let Some(id) = item.body["last_decision_id"].as_str()
        {
            fields["supersedes_decision_id"] = json!(id);
            refs.push(json!({"type":DECISION,"id":id,"revision":1}));
        }
        let record = new_record(family, project, fields, refs, auth);
        media::insert_record(db, &record, auth.proof).await?;
        if family == DECISION {
            item.body["last_decision_id"] = json!(record.id());
            item.append_reference(&record)?;
            media::replace_head(db, &mut item).await?;
        }
        results.push(record.body);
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
    if !matches!(round.body["state"].as_str(), Some("draft" | "open")) {
        return Err(rule("MEDIA_ROUND_CLOSED"));
    }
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
            if let Some(value) = record.body.get(field) {
                row[field] = value.clone();
            }
        }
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

pub(super) fn page_limit(args: &Value, max: i64) -> Result<i64, Fault> {
    match args.get("limit") {
        None => Ok(max.min(50)),
        Some(v) => v
            .as_i64()
            .filter(|n| (1..=max).contains(n))
            .ok_or_else(|| rule("INVALID_INPUT")),
    }
}

pub(super) fn seal_cursor(
    key: &aead::LessSafeKey,
    scope: &Value,
    position: i64,
) -> Result<String, Fault> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| rule("CURSOR_RESET"))?;
    let mut bytes = Vec::from(position.to_be_bytes());
    bytes.extend_from_slice(
        &time::OffsetDateTime::now_utc()
            .unix_timestamp()
            .to_be_bytes(),
    );
    key.seal_in_place_append_tag(
        aead::Nonce::assume_unique_for_key(nonce),
        aead::Aad::from(media::canonical::canonical(scope)),
        &mut bytes,
    )
    .map_err(|_| rule("CURSOR_RESET"))?;
    Ok(URL_SAFE_NO_PAD.encode([nonce.as_slice(), &bytes].concat()))
}

pub(super) fn open_cursor(
    key: &aead::LessSafeKey,
    scope: &Value,
    args: &Value,
    initial: i64,
) -> Result<i64, Fault> {
    let Some(cursor) = args.get("cursor") else {
        return Ok(initial);
    };
    let reset = || rule("CURSOR_RESET");
    let encoded = cursor
        .as_str()
        .filter(|v| v.len() == 59)
        .ok_or_else(reset)?;
    let mut bytes = URL_SAFE_NO_PAD.decode(encoded).map_err(|_| reset())?;
    let (nonce, bytes) = bytes.split_at_mut(12);
    let clear = key
        .open_in_place(
            aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| reset())?,
            aead::Aad::from(media::canonical::canonical(scope)),
            bytes,
        )
        .map_err(|_| reset())?;
    let position = i64::from_be_bytes(clear[..8].try_into().map_err(|_| reset())?);
    let created = i64::from_be_bytes(clear[8..].try_into().map_err(|_| reset())?);
    if position < 0
        || !(0..=86400).contains(
            &time::OffsetDateTime::now_utc()
                .unix_timestamp()
                .saturating_sub(created),
        )
    {
        return Err(reset());
    }
    Ok(position)
}
