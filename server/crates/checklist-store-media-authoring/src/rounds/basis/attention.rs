use super::{context_sources, snapshot};
use crate::{
    ATTENTION, Admission, Fault, ITEM, ROUND, Record, TARGET, array, insert_record,
    records::{Row, SELECT, child, decode, new_record},
    replace_head,
    rounds::{draft_target, manifest, parts, preview},
    schema::Definition,
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(crate) async fn observe_type_adoption(
    db: &mut PgConnection,
    type_record: &Record,
    new: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    // Bounded SQL batches; only rounds of this type can be affected.
    let mut after = String::new();
    loop {
        let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "{} WHERE project_id=$1 AND family='media_round' AND type_id=$2
            AND state IN ('draft','open') AND id>$3 ORDER BY id LIMIT 100",
            SELECT
        )))
        .bind(type_record.project())
        .bind(type_record.id())
        .bind(&after)
        .fetch_all(&mut *db)
        .await?;
        if rows.is_empty() {
            return Ok(());
        }
        for row in rows {
            let mut round = decode(db, ROUND, row).await?;
            after = round.id().to_owned();
            check_round_type_attention(db, &mut round, type_record, new, auth).await?;
        }
    }
}

async fn has_pending_type_attention(db: &mut PgConnection, round: &Record) -> Result<bool, Fault> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS (SELECT 1 FROM checklist.media_records
        WHERE project_id=$1 AND family='media_context_attention' AND round_id=$2
        AND state='pending' AND details->>'proposed_type_revision_id' IS NOT NULL)",
    )
    .bind(round.project())
    .bind(round.id())
    .fetch_one(db)
    .await?)
}

fn static_basis_changed(
    type_record: &Record,
    prior: &Record,
    new: &Record,
) -> Result<bool, Fault> {
    let prior_schema = Definition::parse(&prior.body["schema"], type_record.id())?;
    let new_schema = Definition::parse(&new.body["schema"], type_record.id())?;
    let empty = BTreeSet::new();
    Ok(prior.body["rubric"] != new.body["rubric"]
        || !array(&type_record.body["adoptions"])
            .iter()
            .any(|a| a["type_revision_id"] == prior.id())
        || prior_schema.material_definition(&empty, &empty)
            != new_schema.material_definition(&empty, &empty))
}

async fn check_round_type_attention(
    db: &mut PgConnection,
    round: &mut Record,
    type_record: &Record,
    new: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    let (prior, context) = parts(db, round).await?;
    let mut relevant = has_pending_type_attention(db, round).await?
        || static_basis_changed(type_record, &prior, new)?;
    if !relevant && prior.id() != new.id() {
        relevant = used_basis_changes(db, round, &prior, new, &context).await?;
    }
    if relevant {
        note_attention(db, round, new, &context, auth).await?;
    }
    Ok(())
}

async fn used_basis_changes(
    db: &mut PgConnection,
    round: &Record,
    old: &Record,
    new: &Record,
    context: &Record,
) -> Result<bool, Fault> {
    let entries = manifest(db, round).await?;
    let members: BTreeMap<_, _> = entries
        .as_ref()
        .into_iter()
        .flat_map(|m| array(&m.body["items"]))
        .filter_map(|m| Some((m["item_id"].as_str()?, m["target_id"].as_str()?)))
        .collect();
    let mut after = String::new();
    loop {
        let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
            "{} WHERE project_id=$1 AND family='media_item' AND round_id=$2
            AND id>$3 ORDER BY id LIMIT 100",
            SELECT
        )))
        .bind(round.project())
        .bind(round.id())
        .bind(&after)
        .fetch_all(&mut *db)
        .await?;
        if rows.is_empty() {
            return Ok(false);
        }
        let (changed, next_after) =
            any_item_basis_changed(db, rows, (entries.as_ref(), &members), (old, new, context))
                .await?;
        if changed {
            return Ok(true);
        }
        after = next_after;
    }
}

async fn any_item_basis_changed(
    db: &mut PgConnection,
    rows: Vec<Row>,
    targets: (Option<&Record>, &BTreeMap<&str, &str>),
    defs: (&Record, &Record, &Record),
) -> Result<(bool, String), Fault> {
    let mut after = String::new();
    for row in rows {
        let item = decode(db, ITEM, row).await?;
        after = item.id().to_owned();
        if item_basis_changed(db, &item, targets, defs).await? {
            return Ok((true, after));
        }
    }
    Ok((false, after))
}

async fn item_basis_changed(
    db: &mut PgConnection,
    item: &Record,
    (entries, members): (Option<&Record>, &BTreeMap<&str, &str>),
    (old, new, context): (&Record, &Record, &Record),
) -> Result<bool, Fault> {
    let draft = draft_target(db, item).await?;
    let paged_member = match entries {
        Some(record) if manifest::is_paged(record) => {
            manifest::member(db, record, item.id()).await?
        }
        _ => None,
    };
    let published_id = paged_member
        .as_ref()
        .and_then(|member| member["target_id"].as_str())
        .or_else(|| members.get(item.id()).copied());
    let published = match published_id.filter(|id| *id != draft.id()) {
        Some(id) => Some(child(db, item.project(), TARGET, id, "item_id", item.id()).await?),
        None => None,
    };
    item_targets_changed(db, item, (&draft, published.as_ref()), old, new, context).await
}

async fn item_targets_changed(
    db: &mut PgConnection,
    item: &Record,
    targets: (&Record, Option<&Record>),
    old: &Record,
    new: &Record,
    context: &Record,
) -> Result<bool, Fault> {
    for target in std::iter::once(targets.0).chain(targets.1) {
        if target_basis_changed(db, item, target, old, new, context).await? {
            return Ok(true);
        }
    }
    Ok(false)
}

async fn target_basis_changed(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
    old: &Record,
    new: &Record,
    context: &Record,
) -> Result<bool, Fault> {
    let before = preview(db, item, target, old, context).await?;
    match preview(db, item, target, new, context).await {
        Err(Fault::Rule("INVALID_INPUT", _)) => Ok(true),
        Err(error) => Err(error),
        Ok(after) => Ok(after["review_basis_signature"] != before["review_basis_signature"]),
    }
}

async fn note_attention(
    db: &mut PgConnection,
    round: &mut Record,
    proposed: &Record,
    context: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    let attention = new_record(
        ATTENTION,
        round.project(),
        json!({"round_id":round.id(),"source_id":proposed.id(),
        "state":"pending","proposed_type_revision_id":proposed.id()}),
        vec![proposed.reference(), round.reference()],
        auth,
    );
    insert_record(db, &attention, auth.proof).await?;
    let mut pending = array(&round.body["attention_ids"]).to_vec();
    pending.push(json!(attention.id()));
    round.body["attention_ids"] = json!(pending);
    round.append_reference(&attention)?;
    replace_head(db, round).await?;
    if auth.owner && round.body["state"] == "draft" {
        let protected: bool = sqlx::query_scalar("SELECT EXISTS (
            SELECT 1 FROM checklist.media_records d WHERE d.project_id=$1 AND d.round_id=$2
            AND d.family='media_owner_decision' AND d.details->>'disposition' IS DISTINCT FROM 'withdrawn')")
            .bind(round.project()).bind(round.id()).fetch_one(&mut *db).await?;
        if !protected && round.body["manifest_id"].is_null() {
            migrate_type_attention(db, round, proposed, context, auth).await?;
        }
    }
    Ok(())
}

async fn partition_type_attention(
    db: &mut PgConnection,
    round: &Record,
) -> Result<(Vec<Record>, Vec<Value>), Fault> {
    let mut attention = Vec::new();
    let mut retained = Vec::new();
    for id in array(&round.body["attention_ids"]) {
        let record = child(db, round.project(), ATTENTION, crate::id(id)?, "round_id", round.id()).await?;
        if record.body["proposed_type_revision_id"].is_string() {
            attention.push(record);
        } else {
            retained.push(id.clone());
        }
    }
    Ok((attention, retained))
}

async fn migrate_type_attention(
    db: &mut PgConnection,
    round: &mut Record,
    type_revision: &Record,
    prior: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    let (attention, retained) = partition_type_attention(db, round).await?;
    let sources = context_sources(db, prior).await?;
    let context = snapshot(db, round, type_revision, &sources, Some(prior), auth).await?;
    let mut refs = vec![
        round.reference(),
        prior.reference(),
        context.reference(),
        type_revision.reference(),
    ];
    refs.extend(attention.iter().map(Record::reference));
    let receipt = new_record(
        "media_context_reconciliation",
        round.project(),
        json!({"round_id":round.id(),"previous_manifest_id":"","manifest_id":"","action":"migrate",
            "reason":"Owner approved the review type; affected Draft items have no decisions",
            "attention_ids":attention.iter().map(Record::id).collect::<Vec<_>>(),"previous_context_id":prior.id(),
            "context_id":context.id(),"type_revision_id":type_revision.id(),"affected_item_ids":[]}),
        refs,
        auth,
    );
    insert_record(db, &receipt, auth.proof).await?;
    for mut record in attention {
        record.body["state"] = json!("reconciled");
        record.body["reconciliation_id"] = json!(receipt.id());
        record.append_reference(&receipt)?;
        replace_head(db, &mut record).await?;
    }
    round.body["context_id"] = json!(context.id());
    round.body["type_revision_id"] = json!(type_revision.id());
    round.body["attention_ids"] = json!(retained);
    for record in [&context, type_revision, &receipt] {
        round.append_reference(record)?;
    }
    replace_head(db, round).await
}
