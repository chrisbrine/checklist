use super::canonical::canonical;
use super::{
    ATTENTION, Admission, CONTEXT, DEFINITION, Fault, ITEM, Method, ROUND, Record, STATES, TYPE,
    array, get_record, id,
    lists::PageAccess,
    records::{Row, child, decode, from_arg, required, select, visible_round},
    rounds::{context_sources, manifest, parts, task, token},
    types,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_authoring::MAX_MEDIA_CURSOR_BYTES;
use checklist_store_core::Error;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use time::OffsetDateTime;

mod items;
mod worker;

pub use items::{ManagedOriginal, managed_original, managed_slots, selected_target};
pub(super) use items::{exact_target, owner_item, suggestions};
pub(super) use worker::worker_round;

pub async fn read(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    access: &mut PageAccess<'_>,
) -> Result<Value, Fault> {
    use Method::*;
    let auth = access.auth;
    method.validate(args)?;
    match method {
        TypeGet => {
            let record = from_arg(db, project, TYPE, &args["type_id"]).await?;
            types::get_view(db, &record, auth).await
        }
        TypeList | Navigation => types::list(db, project, auth, method == Navigation).await,
        RoundList => round_list(db, project, args, auth).await,
        RoundPage => owner_rounds(db, project, args).await,
        _ => {
            let round = visible_round(db, project, &args["round_id"]).await?;
            match method {
                RoundGet => worker_round(db, &round, args, access).await,
                RoundHeader => owner_header(db, &round, auth).await,
                ItemGet => {
                    let item = child(
                        db,
                        project,
                        ITEM,
                        id(&args["item_id"])?,
                        "round_id",
                        round.id(),
                    )
                    .await?;
                    owner_item(db, &round, &item).await
                }
                ItemPage | ItemCounts => {
                    super::lists::owner_items(db, &round, args, access, method).await
                }
                _ => Err(Fault::rule("INVALID_INPUT")),
            }
        }
    }
}

pub(super) fn bound(
    args: &Value,
    field: &str,
    default: i64,
    min: i64,
    max: i64,
) -> Result<i64, Fault> {
    match args.get(field) {
        None => Ok(default),
        Some(value) => value
            .as_i64()
            .filter(|n| (min..=max).contains(n))
            .ok_or_else(|| Fault::rule("INVALID_INPUT")),
    }
}

const CURSOR_PREFIX: &str = "ml2.";
pub(super) const MAX_CURSOR_AGE: i64 = 24 * 60 * 60;

pub(super) fn scope(auth: &Admission, method: Method, project: &str, args: &Value) -> Vec<u8> {
    let mut args = args.clone();
    if let Some(map) = args.as_object_mut() {
        map.remove("cursor");
    }
    canonical(&json!([method.name(), project, auth.binding, args]))
}

fn cursor_key(auth: &Admission) -> Result<aead::LessSafeKey, Fault> {
    let bytes = ring::hmac::sign(&auth.key, b"checklist:media-read-cursor:v2");
    aead::UnboundKey::new(&aead::AES_256_GCM, bytes.as_ref())
        .map(aead::LessSafeKey::new)
        .map_err(|_| Fault::rule("CURSOR_RESET"))
}

pub(super) fn seal(auth: &Admission, scope: &[u8], value: &Value) -> Result<Value, Fault> {
    let mut nonce = [0; 12];
    SystemRandom::new()
        .fill(&mut nonce)
        .map_err(|_| Fault::rule("CURSOR_RESET"))?;
    let mut data = serde_json::to_vec(&json!([OffsetDateTime::now_utc().unix_timestamp(), value]))
        .map_err(|_| Fault::rule("CURSOR_RESET"))?;
    cursor_key(auth)?
        .seal_in_place_append_tag(
            aead::Nonce::assume_unique_for_key(nonce),
            aead::Aad::from(scope),
            &mut data,
        )
        .map_err(|_| Fault::rule("CURSOR_RESET"))?;
    let mut bytes = nonce.to_vec();
    bytes.extend_from_slice(&data);
    let wire = format!("{CURSOR_PREFIX}{}", URL_SAFE_NO_PAD.encode(bytes));
    if wire.len() > MAX_MEDIA_CURSOR_BYTES {
        return Err(Fault::rule("RESULT_TOO_LARGE"));
    }
    Ok(json!(wire))
}

pub(super) fn open(auth: &Admission, scope: &[u8], value: &Value) -> Result<Value, Fault> {
    let reset = || Fault::rule("CURSOR_RESET");
    let input = value
        .as_str()
        .filter(|v| v.len() <= MAX_MEDIA_CURSOR_BYTES)
        .and_then(|v| v.strip_prefix(CURSOR_PREFIX))
        .ok_or_else(reset)?;
    let mut bytes = URL_SAFE_NO_PAD.decode(input).map_err(|_| reset())?;
    let (nonce, data) = bytes.split_at_mut_checked(12).ok_or_else(reset)?;
    let nonce = aead::Nonce::try_assume_unique_for_key(nonce).map_err(|_| reset())?;
    let plaintext = cursor_key(auth)?
        .open_in_place(nonce, aead::Aad::from(scope), data)
        .map_err(|_| reset())?;
    let (created, value): (i64, Value) = serde_json::from_slice(plaintext).map_err(|_| reset())?;
    let age = OffsetDateTime::now_utc()
        .unix_timestamp()
        .checked_sub(created)
        .ok_or_else(reset)?;
    if !(0..MAX_CURSOR_AGE).contains(&age) {
        return Err(reset());
    }
    Ok(value)
}

async fn round_list(
    db: &mut PgConnection,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    let limit = bound(args, "limit", 50, 1, 100)?;
    let states = round_states(args.get("state"))?;
    let task_id = match args.get("task_id") {
        Some(value) => {
            let value = id(value)?;
            Some(sqlx::query_scalar::<_,String>(
                "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2)
                 AND NOT purged ORDER BY (id=$2) DESC LIMIT 1")
                .bind(project).bind(value).fetch_optional(&mut *db).await?.ok_or(Error::NotFound)?)
        }
        None => None,
    };
    let binding = scope(auth, Method::RoundList, project, args);
    let after = args
        .get("cursor")
        .map(|v| open(auth, &binding, v))
        .transpose()?;
    let time = after.as_ref().and_then(|v| v[0].as_str());
    let after_id = after.as_ref().and_then(|v| v[1].as_str());
    let mut rows = sqlx::query_scalar::<_,Value>(
        "SELECT jsonb_build_object('id',m.id,'title',m.details->'title','state',m.state,'revision',m.revision,
               'type_id',m.type_id,'created_at',COALESCE(m.details->'created_at',to_jsonb(m.authored_at)),
               'task', CASE WHEN m.task_id IS NULL THEN 'null'::jsonb ELSE
                   jsonb_build_object('id',m.task_id,'key',t.key) END,
               '_time',COALESCE(m.authored_at,'-infinity'::timestamptz)::text)
         FROM checklist.media_records m LEFT JOIN checklist.tickets t
             ON (m.project_id,m.task_id)=(t.project_id,t.id) AND NOT t.purged
         WHERE m.project_id=$1 AND m.family='media_round'
           AND m.state IN ('draft','open','closed','canceled','archived')
           AND (cardinality($2::text[])=0 OR m.state=ANY($2))
           AND ($3::text IS NULL OR m.task_id=$3)
           AND ($4::text IS NULL OR (COALESCE(m.authored_at,'-infinity'::timestamptz),m.id) > ($4::text::timestamptz,$5))
         ORDER BY m.authored_at NULLS FIRST,m.id LIMIT $6")
        .bind(project).bind(&states).bind(task_id.as_deref()).bind(time).bind(after_id)
        .bind(limit+1).fetch_all(&mut *db).await?;
    let next = if rows.len() > limit as usize {
        rows.pop();
        let last = rows.last().ok_or_else(|| Fault::rule("CURSOR_RESET"))?;
        seal(auth, &binding, &json!([last["_time"], last["id"]]))?
    } else {
        Value::Null
    };
    for row in &mut rows {
        row.as_object_mut()
            .expect("projection object")
            .remove("_time");
    }
    Ok(json!({"rounds":rows,"next_cursor":next}))
}

fn round_states(value: Option<&Value>) -> Result<Vec<&str>, Fault> {
    Ok(match value {
        None => Vec::new(),
        Some(value) => {
            let values = value
                .as_array()
                .filter(|a| (1..=5).contains(&a.len()))
                .ok_or_else(|| Fault::rule("INVALID_INPUT"))?;
            if values
                .iter()
                .any(|v| v.as_str().is_none_or(|s| !STATES.contains(&s)))
            {
                return Err(Fault::rule("INVALID_INPUT"));
            }
            STATES
                .iter()
                .copied()
                .filter(|state| values.iter().any(|v| v == *state))
                .collect()
        }
    })
}

async fn owner_rounds(db: &mut PgConnection, project: &str, args: &Value) -> Result<Value, Fault> {
    let record = from_arg(db, project, TYPE, &args["type_id"]).await?;
    let state = args
        .get("state")
        .map(|v| {
            v.as_str()
                .filter(|s| STATES.contains(s))
                .ok_or_else(|| Fault::rule("INVALID_INPUT"))
        })
        .transpose()?
        .unwrap_or("draft");
    let offset = bound(args, "offset", 0, 0, 10_000)?;
    let rows = sqlx::query_as::<_, Row>(sqlx::AssertSqlSafe(format!(
        "{} WHERE project_id=$1 AND family='media_round'
        AND type_id=$2 AND state=$3 ORDER BY storage_order LIMIT 101 OFFSET $4",
        select()
    )))
    .bind(project)
    .bind(record.id())
    .bind(state)
    .bind(offset)
    .fetch_all(&mut *db)
    .await?;
    let has_more = rows.len() > 100;
    let mut values = Vec::new();
    for row in rows.into_iter().take(100) {
        values.push(decode(db, ROUND, row).await?.body);
    }
    Ok(json!({"rows":values,"offset":offset,"has_more":has_more}))
}

pub(super) async fn owner_header(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    let (definition, context) = parts(db, round).await?;
    let mut result = round.body.clone();
    result["task"] = task(db, round).await?;
    result["type_revision"] = definition.body;
    result["observed_context_token"] = json!(token(db, round, auth).await?);
    result["context_sources"] = json!(
        context_sources(db, &context)
            .await?
            .into_iter()
            .map(|v| v.body)
            .collect::<Vec<_>>()
    );
    result["context"] = context.body;
    let (attention, sources) = attention_sources(db, round).await?;
    result["attention"] = json!(attention);
    result["attention_sources"] = json!(sources);
    result["context_attention"] = json!(!array(&result["attention"]).is_empty());
    let approval_required = if round.body["state"] == "draft" {
        let project = super::project_context::ProjectContext::read(db, round.project()).await?;
        let required = project.approval_required();
        if required {
            result["project_context_approval"] = project.approval_target(round.project());
        }
        required
    } else {
        false
    };
    result["project_context_approval_required"] = json!(approval_required);
    result["manifest"] = manifest(db, round)
        .await?
        .map(|r| r.body)
        .unwrap_or_else(|| json!({}));
    let intakes: Vec<Value> = sqlx::query_scalar(
        "SELECT jsonb_build_object('id',id,'state',state) FROM checklist.media_records
         WHERE project_id=$1 AND round_id=$2 AND family='media_intake' ORDER BY storage_order LIMIT 100")
        .bind(round.project()).bind(round.id()).fetch_all(db).await?;
    result["intakes"] = json!(intakes);
    Ok(result)
}

async fn attention_sources(
    db: &mut PgConnection,
    round: &Record,
) -> Result<(Vec<Value>, Vec<Value>), Fault> {
    let mut attention = Vec::new();
    let mut sources = Vec::new();
    for value in array(&round.body["attention_ids"]) {
        let record = child(
            db,
            round.project(),
            ATTENTION,
            id(value)?,
            "round_id",
            round.id(),
        )
        .await?;
        let family = if record.body["proposed_type_revision_id"].is_string() {
            DEFINITION
        } else {
            CONTEXT
        };
        let source = get_record(
            db,
            round.project(),
            family,
            required(&record.body, "source_id")?,
        )
        .await?;
        attention.push(record.body);
        let mut source = source.body;
        if source["kind"] == "project_approval" {
            source["body"] = json!(super::project_context::display(&source["approved_context"]));
        }
        sources.push(source);
    }
    Ok((attention, sources))
}
