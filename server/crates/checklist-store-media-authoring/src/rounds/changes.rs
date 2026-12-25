use super::{
    basis::{effective_signature, round_view, snapshot, sources_for},
    draft_target, parts, reviews_in_draft,
};
use crate::{
    Admission, DEFINITION, Fault, ITEM, Method, ROUND, Record, TYPE, array, current_type,
    get_record, id, insert_record, pick,
    records::{child, from_arg, new_record, required, visible_round},
    replace_head, revision,
    schema::Definition,
    targets::{ShapeInput, candidates, save_target, target_candidates, target_shape},
    text, types,
};
use checklist_store_core::{Error, media_round_refusal};
use serde_json::{Value, json};
use sqlx::PgConnection;

pub(crate) async fn write(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    use Method::*;
    if method == RoundCreate {
        return create_round(db, project, args, auth).await;
    }
    if matches!(method, ItemCreate | ItemUpdate) {
        return edit_item(db, method, project, args, auth).await;
    }
    let round = visible_round(db, project, &args["round_id"]).await?;
    if method == ItemLinkTask {
        return link_item(db, project, round, args, auth).await;
    }
    edit_round(db, method, round, args, auth).await
}

async fn create_round(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let type_record = from_arg(db, project, TYPE, &args["type_id"]).await?;
    if type_record.body["state"] == "retired" {
        return Err(Fault::rule(if auth.owner {
            "MEDIA_TYPE_RETIRED"
        } else {
            "MEDIA_TYPE_NOT_ADOPTED"
        }));
    }
    let definition = if !auth.owner {
        current_type(db, project, &type_record).await?
    } else if let Some(adopted) = type_record.body["adopted_revision_id"].as_str() {
        child(
            db,
            project,
            DEFINITION,
            adopted,
            "type_id",
            type_record.id(),
        )
        .await?
    } else {
        types::draft(db, &type_record).await?
    };
    let title = text(&args["title"], 2000)?;
    let mut round = new_record(
        ROUND,
        project,
        json!({"title":title,"type_id":type_record.id(),
        "type_revision_id":definition.id(),"state":"draft","attention_ids":[]}),
        vec![type_record.reference(), definition.reference()],
        auth,
    );
    if let Some(task) = args.get("task_id") {
        set_task(db, &mut round, task).await?;
    }
    let sources = sources_for(db, &round).await?;
    let context = snapshot(db, &round, &definition, &sources, None, auth).await?;
    round.body["context_id"] = json!(context.id());
    round.append_reference(&context)?;
    insert_record(db, &round, auth.proof).await?;
    round_view(db, &round, auth).await
}

async fn link_item(
    db: &mut PgConnection,
    project: &str,
    mut round: Record,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let mut item = child(
        db,
        project,
        ITEM,
        id(&args["item_id"])?,
        "round_id",
        round.id(),
    )
    .await?;
    revision(args, &item.body)?;
    require_open(&round, Method::ItemLinkTask)?;
    set_task(
        db,
        &mut item,
        args.get("task_id")
            .ok_or_else(|| Fault::rule("INVALID_INPUT"))?,
    )
    .await?;
    item.body["task_linked_by"] = auth.actor();
    replace_head(db, &mut item).await?;
    replace_head(db, &mut round).await?;
    if auth.owner {
        return crate::reads::owner_item(db, &round, &item).await;
    }
    let mut result = pick(
        &item.body,
        &["id", "round_id", "revision", "task_id", "task_linked_by"],
    );
    result["task"] = task(db, &item).await?;
    Ok(result)
}

async fn edit_round(
    db: &mut PgConnection,
    method: Method,
    mut round: Record,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    use Method::*;
    revision(args, &round.body)?;
    match method {
        RoundLinkTask => {
            require_open(&round, method)?;
            set_task(
                db,
                &mut round,
                args.get("task_id")
                    .ok_or_else(|| Fault::rule("INVALID_INPUT"))?,
            )
            .await?;
            round.body["task_linked_by"] = auth.actor();
            replace_head(db, &mut round).await?;
            if auth.owner {
                return round_view(db, &round, auth).await;
            }
        }
        RoundCancel => {
            require_open(&round, method)?;
            round.body["state"] = json!("canceled");
            round.body["cancellation_reason"] = json!(text(&args["reason"], 4000)?);
            if !auth.owner {
                round.body["canceled_by"] = auth.actor();
            }
            replace_head(db, &mut round).await?;
        }
        RoundArchive => {
            if !matches!(round.body["state"].as_str(), Some("closed" | "canceled")) {
                return Err(Fault::rule("MEDIA_ROUNDS_REMAIN"));
            }
            round.body["state"] = json!("archived");
            if !auth.owner {
                round.body["archived_by"] = auth.actor();
            }
            replace_head(db, &mut round).await?;
        }
        _ => return Err(Error::InvalidInput.into()),
    }
    round_change(db, round, auth).await
}

async fn round_change(
    db: &mut PgConnection,
    round: Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    if auth.owner {
        return Ok(round.body);
    }
    let mut result = pick(
        &round.body,
        &[
            "id",
            "project_id",
            "type_id",
            "title",
            "state",
            "revision",
            "closure",
            "cancellation_reason",
            "predecessor_round_id",
            "predecessor_manifest_id",
            "successor",
            "canceled_by",
            "archived_by",
            "closed_by",
            "task_id",
        ],
    );
    result["task"] = task(db, &round).await?;
    if let Some(sent) = round.body.get("last_result_sent") {
        result["last_result_sent"] = safe_send(sent);
    }
    Ok(result)
}

fn require_open(round: &Record, method: Method) -> Result<(), Fault> {
    let allowed = ["draft", "open"];
    if allowed.iter().any(|state| round.body["state"] == *state) {
        return Ok(());
    }
    let details = media_round_refusal::details(method.name(), &round.body, &allowed);
    Err(Fault::Rule("MEDIA_ROUND_CLOSED", details))
}

async fn set_task(db: &mut PgConnection, record: &mut Record, value: &Value) -> Result<(), Fault> {
    if let Some(previous) = record.body["task_id"].as_str().map(str::to_owned)
        && let Some(receipt) = record.body.get_mut("last_result_sent")
        && receipt.get("sends").is_none()
    {
        receipt["sends"] =
            json!([{"task_id":previous,"decision_ids":array(&receipt["decision_ids"])}]);
    }
    if value.is_null() {
        record
            .body
            .as_object_mut()
            .ok_or(Error::Conflict)?
            .remove("task_id");
        return Ok(());
    }
    let task_id = id(value)?;
    let purged: bool =
        sqlx::query_scalar("SELECT purged FROM checklist.tickets WHERE project_id=$1 AND id=$2")
            .bind(record.project())
            .bind(task_id)
            .fetch_optional(&mut *db)
            .await?
            .ok_or(Error::NotFound)?;
    if purged {
        return Err(Fault::rule("TICKET_PURGED"));
    }
    record.body["task_id"] = json!(task_id);
    record.body["record_references"]
        .as_array_mut()
        .ok_or(Error::Conflict)?
        .push(json!({"type":"task","id":task_id}));
    Ok(())
}

pub(crate) async fn task(db: &mut PgConnection, record: &Record) -> Result<Value, Fault> {
    let Some(id) = record.body["task_id"].as_str() else {
        return Ok(Value::Null);
    };
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('id',t.id,'key',t.key,'title',t.title,
        'status_name',COALESCE(s.name,'')) FROM checklist.tickets t LEFT JOIN checklist.statuses s
        ON (t.project_id,t.status_id)=(s.project_id,s.id) WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged")
        .bind(record.project()).bind(id).fetch_optional(db).await?.unwrap_or_else(|| json!({"id":id,"key":null})))
}

pub(crate) fn safe_send(sent: &Value) -> Value {
    let mut result = pick(
        sent,
        &[
            "id",
            "task_id",
            "decision_ids",
            "at",
            "created_at",
            "sent_at",
            "count",
            "message_ids",
            "message_id",
        ],
    );
    if sent.get("sends").is_some() {
        result["sends"] = json!(
            array(&sent["sends"])
                .iter()
                .map(|s| pick(s, &["task_id", "task_key", "decision_ids", "message_id"]))
                .collect::<Vec<_>>()
        );
    }
    result
}

async fn edit_item(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let (mut item, mut round, previous) = edit_target(db, method, project, args, auth).await?;
    require_open(&round, method)?;
    if let Some(title) = args.get("title") {
        item.body["title"] = json!(text(title, 2000)?);
    }
    let (definition, context) = parts(db, &round).await?;
    let schema = Definition::parse(
        &definition.body["schema"],
        round.body["type_id"].as_str().ok_or(Error::Conflict)?,
    )?;
    let captured = if let Some(input) = args.get("candidates") {
        candidates(db, &item, &schema, input, auth).await?
    } else if let Some(previous) = &previous {
        target_candidates(db, &item, previous).await?
    } else {
        Vec::new()
    };
    let metadata = args
        .get("metadata")
        .or_else(|| previous.as_ref().and_then(|t| t.body.get("metadata")));
    let reference = previous
        .as_ref()
        .map(|t| &t.body["material_references"])
        .unwrap_or(&Value::Null);
    let context_signature = effective_signature(db, &context, item.id()).await?;
    let shape = target_shape(ShapeInput {
        item_id: item.id(),
        title: required(&item.body, "title")?,
        metadata: metadata.unwrap_or(&json!({})),
        candidates: &captured,
        definition: &definition,
        context: &context,
        context_signature: &context_signature,
        references: reference,
    })?;
    let target = save_target(db, &item, shape, previous.as_ref(), auth).await?;
    item.body["draft_target_id"] = json!(target.id());
    item.append_reference(&target)?;
    if previous.is_some() {
        replace_head(db, &mut item).await?;
    } else {
        insert_record(db, &item, auth.proof).await?;
    }
    if reviews_in_draft(&round, &definition) {
        replace_head(db, &mut round).await?;
    }
    item.body["draft_target"] = target.body;
    Ok(item.body)
}

async fn edit_target(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<(Record, Record, Option<Record>), Fault> {
    Ok(if method == Method::ItemCreate {
        let round = visible_round(db, project, &args["round_id"]).await?;
        let item = new_record(
            ITEM,
            project,
            json!({"round_id":round.id(),"state":"draft",
            "title":text(&args["title"],2000)?}),
            vec![round.reference()],
            auth,
        );
        (item, round, None)
    } else {
        let item = from_arg(db, project, ITEM, &args["item_id"]).await?;
        revision(args, &item.body)?;
        let round = get_record(db, project, ROUND, required(&item.body, "round_id")?).await?;
        let previous = draft_target(db, &item).await?;
        (item, round, Some(previous))
    })
}
