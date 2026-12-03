use super::{
    Admission, DECISION, Fault, Record,
    decisions::{self, DecisionMode},
    get, media, new_record, observed_manifest, round, rule, string,
};
use checklist_domain::media_decisions::selected_all;
use serde_json::{Value, json};
use sqlx::{Acquire, PgConnection};
use std::collections::{BTreeMap, BTreeSet};
use uuid::Uuid;

const OPERATION: &str = "media_bulk_operation";
const CHUNK: &str = "media_bulk_chunk";
const CHUNK_SIZE: usize = 200;
const ACTION_FIELDS: &[&str] = &[
    "disposition",
    "winner_id",
    "none_fit",
    "note",
    "no_follow_up_reason",
];

pub async fn reserved_chunk_command(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    id: &str,
) -> Result<bool, checklist_store_core::Error> {
    let matched = async {
        let operation = load_operation(db, project, args).await?;
        Ok::<_, Fault>(chunk(&operation, args)?["command_id"] == id)
    };
    match matched.await {
        Ok(exact) => Ok(exact),
        Err(Fault::Rule("NOT_FOUND" | "INVALID_INPUT", _)) => Ok(false),
        Err(Fault::Rule(_, _)) => Err(checklist_store_core::Error::Conflict),
        Err(Fault::Auth(error)) => Err(error.into()),
    }
}

pub async fn prepare(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    command_id: &str,
) -> Result<Value, Fault> {
    let selected = selected_all(args).map_err(rule)?;
    let mut intent = args.clone();
    intent
        .as_object_mut()
        .expect("validated input")
        .remove("supersedes_operation_id");
    let mut input = intent.clone();
    let mut chunks = Vec::new();
    for members in selected.chunks(CHUNK_SIZE) {
        input["items"] = json!(members);
        decisions::decide(db, project, DecisionMode::CheckBulk, &input, auth).await?;
        chunks.push(json!({"id":Uuid::new_v4(),"command_id":Uuid::new_v4(),"items":members}));
    }
    let round = round(db, project, args).await?;
    let manifest = observed_manifest(db, args, &round).await?;
    let selected_ids = item_ids(selected)?;
    let action = Value::Object(
        ACTION_FIELDS
            .iter()
            .filter_map(|&key| args.get(key).map(|value| (key.to_owned(), value.clone())))
            .collect(),
    );
    let mut refs = vec![
        round.reference(),
        manifest.reference(),
        json!({"type":media::CONTEXT,"id":round.body["context_id"],"revision":1}),
    ];
    for entry in selected {
        refs.push(json!({"type":media::ITEM,"id":entry["item_id"]}));
        refs.push(target_ref(entry));
    }
    let mut fields = json!({
        "round_id":round.id(),"manifest_id":manifest.id(),"context_id":round.body["context_id"],
        "selection":selected,"selected_item_ids":selected_ids,"action":action,"chunks":chunks,
        "prepare_command_id":command_id,"intent_digest":media::canonical::signature(&intent),
        "intent":intent
    });
    add_supersession(
        db,
        project,
        args,
        Supersession {
            round: &round,
            action: &action,
            selected_ids: &selected_ids,
        },
        &mut fields,
        &mut refs,
    )
    .await?;
    let operation = new_record(OPERATION, project, fields, refs, auth);
    media::insert_record(db, &operation, auth.proof).await?;
    Related::default().view(&operation)
}

pub async fn apply(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
    command_id: &str,
) -> Result<Value, Fault> {
    let operation = load_operation(db, project, args).await?;
    let chunk = chunk(&operation, args)?;
    if chunk["command_id"] != command_id {
        return Err(rule("IDEMPOTENCY_CONFLICT"));
    }
    // The common result journal handles same-UUID replay before this callback.
    // A retained chunk can also arrive from a transfer with no command receipt.
    if receipt(db, &operation, chunk).await?.is_some() {
        return Err(rule("MEDIA_BULK_COMMITTED"));
    }
    let selected = values(&chunk["items"])?;
    let ids = item_ids(selected)?;
    if !successors(db, &operation)
        .await?
        .replacements(&ids)
        .is_empty()
    {
        return Err(rule("MEDIA_BULK_SUPERSEDED"));
    }
    let mut input = operation.body["intent"].clone();
    input["items"] = chunk["items"].clone();
    let (decisions, failure) = execute_chunk(db, project, &operation, chunk, &input, auth).await?;
    let decision_ids = values(&decisions)?
        .iter()
        .map(|row| &row["id"])
        .collect::<Vec<_>>();
    let mut fields = json!({
        "operation_id":operation.id(),"round_id":operation.body["round_id"],
        "command_id":command_id,"selected_item_ids":ids,
        "state":if failure.is_some() {"failed"} else {"committed"},
        "decision_ids":decision_ids,"uncommitted_item_ids":[],
        "committed_item_ids":if failure.is_some() {&[][..]} else {ids.as_slice()},
        "failed_item_ids":if failure.is_some() {ids.as_slice()} else {&[][..]}
    });
    if let Some(code) = failure {
        fields["error"] = json!({"code":code});
    }
    let mut refs = vec![operation.reference()];
    refs.extend(
        decision_ids
            .iter()
            .map(|id| json!({"type":DECISION,"id":id,"revision":1})),
    );
    refs.extend(selected.iter().map(target_ref));
    let mut receipt = new_record(CHUNK, project, fields, refs, auth);
    receipt.body["id"] = chunk["id"].clone();
    media::insert_record(db, &receipt, auth.proof).await?;
    Ok(json!({"id":receipt.id(),"chunk":receipt.body,"decisions":decisions}))
}

async fn load_operation(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Record, Fault> {
    let operation = get(db, project, OPERATION, &args["operation_id"]).await?;
    ensure_visible(db, project, &operation).await?;
    Ok(operation)
}

fn chunk<'a>(operation: &'a Record, args: &Value) -> Result<&'a Value, Fault> {
    values(&operation.body["chunks"])?
        .iter()
        .find(|chunk| chunk["id"] == args["chunk_id"])
        .ok_or_else(|| rule("INVALID_INPUT"))
}

pub(super) async fn read(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
) -> Result<Value, Fault> {
    let operation = get(db, project, OPERATION, &args["operation_id"]).await?;
    ensure_visible(db, project, &operation).await?;
    Related::load(db, &operation).await?.view(&operation)
}

async fn ensure_visible(
    db: &mut PgConnection,
    project: &str,
    operation: &Record,
) -> Result<(), Fault> {
    round(db, project, &operation.body).await?;
    Ok(())
}

fn target_ref(entry: &Value) -> Value {
    json!({"type":media::TARGET,"id":entry["target_id"],"revision":1})
}

fn values(value: &Value) -> Result<&[Value], Fault> {
    value
        .as_array()
        .map(Vec::as_slice)
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))
}

fn item_ids(items: &[Value]) -> Result<Vec<&str>, Fault> {
    items
        .iter()
        .map(|entry| string(&entry["item_id"]))
        .collect()
}

async fn receipt(
    db: &mut PgConnection,
    operation: &Record,
    chunk: &Value,
) -> Result<Option<Record>, Fault> {
    match media::get_record(db, operation.project(), CHUNK, string(&chunk["id"])?).await {
        Ok(receipt) => {
            if receipt.body["operation_id"] != operation.id()
                || receipt.body["round_id"] != operation.body["round_id"]
                || receipt.body["command_id"] != chunk["command_id"]
                || !matches!(receipt.body["state"].as_str(), Some("committed" | "failed"))
            {
                return Err(rule("CANONICAL_RECORD_INVALID"));
            }
            Ok(Some(receipt))
        }
        Err(Fault::Rule("NOT_FOUND", _)) => Ok(None),
        Err(error) => Err(error),
    }
}

#[derive(Default)]
struct Successors(BTreeMap<String, Vec<String>>);

impl Successors {
    fn replacements(&self, ids: &[&str]) -> BTreeSet<&str> {
        ids.iter()
            .filter_map(|id| self.0.get(*id))
            .flatten()
            .map(String::as_str)
            .collect()
    }
}

async fn successors(db: &mut PgConnection, operation: &Record) -> Result<Successors, Fault> {
    // Existing detached records can retain the predecessor ID only in the body.
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT id FROM checklist.media_records WHERE project_id=$1 AND family='media_bulk_operation'
         AND round_id=$2 AND id<>$3 AND (details->>'supersedes_operation_id'=$3 OR
             (payload_id IS NOT NULL AND NOT (details ? 'supersedes_operation_id')))
         ORDER BY storage_order,id",
    )
    .bind(operation.project())
    .bind(string(&operation.body["round_id"])?)
    .bind(operation.id())
    .fetch_all(&mut *db)
    .await?;
    let mut index = Successors::default();
    for id in ids {
        let successor = media::get_record(db, operation.project(), OPERATION, &id).await?;
        if successor.body["supersedes_operation_id"] == operation.id() {
            for item in values(&successor.body["selected_item_ids"])? {
                index
                    .0
                    .entry(string(item)?.to_owned())
                    .or_default()
                    .push(id.clone());
            }
        }
    }
    Ok(index)
}

#[derive(Default)]
struct Related {
    receipts: BTreeMap<String, Record>,
    successors: Successors,
}

impl Related {
    async fn load(db: &mut PgConnection, operation: &Record) -> Result<Self, Fault> {
        let mut receipts = BTreeMap::new();
        for chunk in values(&operation.body["chunks"])? {
            if let Some(receipt) = receipt(db, operation, chunk).await? {
                receipts.insert(receipt.id().into(), receipt);
            }
        }
        Ok(Self {
            receipts,
            successors: successors(db, operation).await?,
        })
    }

    fn view(&self, operation: &Record) -> Result<Value, Fault> {
        let mut results = Vec::new();
        let (mut committed, mut failed, mut uncommitted, mut superseded) =
            (Vec::new(), Vec::new(), Vec::new(), Vec::new());
        for chunk in values(&operation.body["chunks"])? {
            let ids = item_ids(values(&chunk["items"])?)?;
            let mut result = chunk.clone();
            let receipt = self.receipts.get(string(&chunk["id"])?);
            if let Some(receipt) = receipt {
                result["receipt"] = receipt.body.clone();
            }
            let replacements = self.successors.replacements(&ids);
            let (state, target) = match receipt.map(|record| &record.body["state"]) {
                Some(state) if state == "committed" => ("committed", &mut committed),
                _ if !replacements.is_empty() => {
                    result["successor_operation_ids"] = json!(replacements);
                    ("superseded", &mut superseded)
                }
                Some(_) => ("failed", &mut failed),
                None => ("uncommitted", &mut uncommitted),
            };
            target.extend(ids);
            result["state"] = json!(state);
            results.push(result);
        }
        let mut view = operation.body.clone();
        view["chunk_results"] = json!(results);
        view["counts"] = json!({
            "selected":values(&operation.body["selected_item_ids"])?.len(),
            "committed":committed.len(),"failed":failed.len(),"uncommitted":uncommitted.len(),
            "superseded":superseded.len()
        });
        view["committed_item_ids"] = json!(committed);
        view["failed_item_ids"] = json!(failed);
        view["uncommitted_item_ids"] = json!(uncommitted);
        view["superseded_item_ids"] = json!(superseded);
        Ok(view)
    }
}

struct Supersession<'a> {
    round: &'a Record,
    action: &'a Value,
    selected_ids: &'a [&'a str],
}
async fn add_supersession(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    input: Supersession<'_>,
    fields: &mut Value,
    refs: &mut Vec<Value>,
) -> Result<(), Fault> {
    let Supersession {
        round,
        action,
        selected_ids,
    } = input;
    if let Some(prior_id) = args.get("supersedes_operation_id") {
        let prior = get(db, project, OPERATION, prior_id).await?;
        if prior.body["round_id"] != round.id() || prior.body["action"] != *action {
            return Err(rule("INVALID_INPUT"));
        }
        let related = Related::load(db, &prior).await?;
        let view = related.view(&prior)?;
        let eligible: BTreeSet<_> = values(&view["failed_item_ids"])?
            .iter()
            .chain(values(&view["uncommitted_item_ids"])?)
            .map(string)
            .collect::<Result<_, _>>()?;
        if selected_ids.iter().any(|id| !eligible.contains(id)) {
            return Err(rule("MEDIA_BULK_COMMITTED"));
        }
        let selected_ids: BTreeSet<_> = selected_ids.iter().copied().collect();
        for original in values(&prior.body["chunks"])? {
            let members: BTreeSet<_> = item_ids(values(&original["items"])?)?.into_iter().collect();
            if !members.is_disjoint(&selected_ids) && !members.is_subset(&selected_ids) {
                return Err(rule("INVALID_INPUT"));
            }
        }
        fields["supersedes_operation_id"] = json!(prior.id());
        refs.push(prior.reference());
        refs.extend(related.receipts.values().map(Record::reference));
    }
    Ok(())
}
async fn execute_chunk(
    db: &mut PgConnection,
    project: &str,
    operation: &Record,
    chunk: &Value,
    input: &Value,
    auth: &Admission,
) -> Result<(Value, Option<&'static str>), Fault> {
    let mut write = db.begin().await?;
    let result = decisions::decide(
        &mut write,
        project,
        DecisionMode::ApplyBulk { operation, chunk },
        input,
        auth,
    )
    .await;
    let (decisions, failure) = match result {
        Ok(mut result) => {
            write.commit().await?;
            (std::mem::take(&mut result["decisions"]), None)
        }
        Err(Fault::Rule(
            code @ ("REVISION_CONFLICT"
            | "MEDIA_CONTEXT_CHANGED"
            | "MEDIA_CONTEXT_ATTENTION"
            | "MEDIA_MANIFEST_CHANGED"
            | "MEDIA_BASIS_CHANGED"
            | "MEDIA_UNRESOLVED"),
            _,
        )) => {
            write.rollback().await?;
            (json!([]), Some(code))
        }
        Err(other) => return Err(other),
    };
    Ok((decisions, failure))
}
