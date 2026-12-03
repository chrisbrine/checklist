use super::{
    Admission, CONTEXT, DEFINITION, Fault, MANIFEST, Record, TARGET, TYPE, array, get_record,
    manifest,
    records::{child, required},
    targets::{ShapeInput, target_candidates, target_preview},
};
use serde_json::{Value, json};
use sqlx::PgConnection;

mod basis;
mod changes;

pub use basis::{ReadySet, ReadySetHash};
pub(super) use basis::{context_sources, observe_type_adoption};
use basis::{effective_signature, ready_set};
pub(super) use changes::{safe_send, task, write};

pub async fn parts(db: &mut PgConnection, round: &Record) -> Result<(Record, Record), Fault> {
    let definition = child(
        db,
        round.project(),
        DEFINITION,
        required(&round.body, "type_revision_id")?,
        "type_id",
        required(&round.body, "type_id")?,
    )
    .await?;
    let context = child(
        db,
        round.project(),
        CONTEXT,
        required(&round.body, "context_id")?,
        "round_id",
        round.id(),
    )
    .await?;
    if context.body["type_revision_id"] != definition.id() || context.body["kind"] != "snapshot" {
        return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
    }
    Ok((definition, context))
}

pub async fn draft_target(db: &mut PgConnection, item: &Record) -> Result<Record, Fault> {
    child(
        db,
        item.project(),
        TARGET,
        required(&item.body, "draft_target_id")?,
        "item_id",
        item.id(),
    )
    .await
}

pub(super) async fn manifest(
    db: &mut PgConnection,
    round: &Record,
) -> Result<Option<Record>, Fault> {
    let Some(id) = round.body["manifest_id"].as_str() else {
        return Ok(None);
    };
    let record = child(db, round.project(), MANIFEST, id, "round_id", round.id()).await?;
    manifest::verify(db, &record).await?;
    Ok(Some(record))
}

pub async fn preview(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
    definition: &Record,
    context: &Record,
) -> Result<Value, Fault> {
    let candidates = target_candidates(db, item, target).await?;
    let context_signature = effective_signature(db, context, item.id()).await?;
    target_preview(ShapeInput {
        item_id: item.id(),
        title: required(&target.body, "title")?,
        metadata: &target.body["metadata"],
        candidates: &candidates,
        definition,
        context,
        context_signature: &context_signature,
        references: &target.body["material_references"],
    })
}

pub async fn token(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<String, Fault> {
    Ok(token_and_ready_set(db, round, auth).await?.0)
}

pub async fn token_and_ready_set(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<(String, Option<ReadySet>), Fault> {
    let observed = token_basis(db, round).await?;
    let mut ready = None;
    if auth.owner && round.body["state"] == "draft" && observed.last().is_some_and(Value::is_string)
    {
        let (definition, context) = parts(db, round).await?;
        if reviews_in_draft(round, &definition) {
            ready = Some(ready_set(db, round, &definition, &context).await?);
        }
    }
    let token = context_token(auth, round, observed, ready.as_ref());
    Ok((token, ready))
}

pub async fn token_basis(db: &mut PgConnection, round: &Record) -> Result<Vec<Value>, Fault> {
    let type_record =
        get_record(db, round.project(), TYPE, required(&round.body, "type_id")?).await?;
    Ok(vec![
        json!(round.id()),
        round.body["context_id"].clone(),
        round.body["manifest_id"].clone(),
        json!(array(&round.body["attention_ids"])),
        round.body["type_revision_id"].clone(),
        type_record.body["adopted_revision_id"].clone(),
    ])
}

pub fn context_token(
    auth: &Admission,
    round: &Record,
    mut observed: Vec<Value>,
    ready: Option<&ReadySet>,
) -> String {
    if let Some(ready) = ready {
        observed.push(json!(["draft-ready-v1", ready.count, ready.digest]));
    }
    auth.token("mc1", round.project(), &json!(observed))
}

fn reviews_in_draft(round: &Record, definition: &Record) -> bool {
    round.body["state"] == "draft" && definition.body["schema"]["layout"]["review_in_draft"] == true
}
