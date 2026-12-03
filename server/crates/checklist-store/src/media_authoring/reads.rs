use super::canonical::canonical;
use super::{
    ATTENTION, Admission, CONTEXT, DEFINITION, Fault, ITEM, Method, ROUND, Record, STATES,
    SUGGESTION, TARGET, TYPE, array, get_record, id,
    lists::PageAccess,
    manifest as membership, pick,
    records::{Row, child, decode, from_arg, required, select, visible_round},
    rounds::{context_sources, draft_target, manifest, parts, preview, safe_send, task, token},
    targets::target_candidates,
    types,
};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use checklist_domain::media_authoring::MAX_MEDIA_CURSOR_BYTES;
use ring::{
    aead,
    rand::{SecureRandom, SystemRandom},
};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeSet;
use time::OffsetDateTime;
use uuid::Uuid;

const DECISION: &str = "media_owner_decision";

pub(crate) async fn read(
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
    let states: Vec<&str> = match args.get("state") {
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
    };
    let task_id = match args.get("task_id") {
        Some(value) => {
            let value = id(value)?;
            Some(sqlx::query_scalar::<_,String>(
                "SELECT id::text FROM checklist.tickets WHERE project_id=$1 AND (id=$2 OR key=$2)
                 AND NOT purged ORDER BY (id=$2) DESC LIMIT 1")
                .bind(project).bind(value).fetch_optional(&mut *db).await?.ok_or(crate::Error::NotFound)?)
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

pub(super) async fn owner_item(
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
    result["disposition"] = json!(match &decision {
        Some(d) if d.body["disposition"] == "withdrawn" => "pending",
        Some(d) if d.body["review_basis_signature"] == target.body["review_basis_signature"] =>
            required(&d.body, "disposition")?,
        Some(_) => "stale",
        None if published && item.body["stale_predecessor_decision_id"].is_string() => "stale",
        None => "pending",
    });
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
    let prospective = if round.body["state"] == "draft"
        && (target.body["context_id"] != round.body["context_id"]
            || target.body["type_revision_id"] != round.body["type_revision_id"])
    {
        let (definition, context) = parts(db, round).await?;
        Some(preview(db, item, &target, &definition, &context).await?)
    } else {
        None
    };
    result["target"] = target.body;
    if let Some(shape) = prospective {
        // The Draft identity and originals are retained. The owner inspects
        // the basis that the current round would actually publish.
        result["target"]["stored_review_basis_signature"] =
            result["target"]["review_basis_signature"].clone();
        for (field, value) in shape
            .as_object()
            .ok_or_else(|| Fault::rule("CANONICAL_RECORD_INVALID"))?
        {
            result["target"][field] = value.clone();
        }
    } else if published {
        result["target"]["manifest_id"] = round.body["manifest_id"].clone();
    }
    Ok(result)
}

pub(crate) async fn selected_target(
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

pub(super) async fn exact_target(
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

async fn current_rework(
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
    Ok(sqlx::query_scalar(
        "SELECT jsonb_strip_nulls(jsonb_build_object('link_id',r.id,
            'kind',CASE WHEN t.id IS NULL THEN 'worker_reason' ELSE 'ticket' END,
            'task_id',t.id,'task_key',t.key,'reason',CASE WHEN t.id IS NULL THEN r.details->>'follow_up_reason' END))
         FROM checklist.media_records r LEFT JOIN checklist.tickets t
           ON (t.project_id,t.id)=(r.project_id,r.task_id) AND NOT t.trashed AND NOT t.purged
         WHERE r.project_id=$1 AND r.item_id=$2 AND r.family='media_rework_link' AND r.details->>'decision_id'=$3
           AND (t.id IS NOT NULL OR (r.task_id IS NULL AND r.state='worker_reason'))
         ORDER BY (t.id IS NOT NULL) DESC,r.storage_order LIMIT 1",
    ).bind(item.project()).bind(item.id()).bind(decision.id()).fetch_optional(db).await?)
}

async fn originals(
    db: &mut PgConnection,
    target: &Record,
    candidates: &[Record],
) -> Result<Vec<Value>, Fault> {
    let mut result = Vec::new();
    for value in array(&target.body["attachment_reference_ids"]) {
        let reference = id(value)?;
        let original: Option<Value> = sqlx::query_scalar(
            "SELECT jsonb_build_object('reference_id',$2::text,'attachment_id',h.attachment_id,
                'name',o.display_name,'size',o.size,'sha256',encode(o.sha256,'hex'),
                'object_version',o.object_version,
                'availability',CASE WHEN o.state='available' AND o.provider_version IS NULL
                    AND NOT EXISTS (SELECT FROM checklist.object_removal_intents d
                                    WHERE d.object_id=o.id AND d.state='admitted')
                    THEN 'available' ELSE 'unavailable' END)
             FROM checklist.storage_holds h
             JOIN checklist.objects o ON o.id=h.object_id AND o.project_id=h.project_id
             WHERE h.project_id=$1 AND h.id=$2 AND h.owner_reference_id=$3
               AND h.state='active' AND (h.expires_at IS NULL OR h.expires_at>clock_timestamp())
               AND o.bucket_role='managed' AND h.attachment_id IS NOT NULL",
        )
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

pub(crate) fn managed_slots(candidates: &[Record]) -> impl Iterator<Item = &Value> {
    candidates
        .iter()
        .flat_map(|candidate| array(&candidate.body["slots"]))
        .filter(|slot| slot["object_id"].is_string())
}

#[derive(sqlx::FromRow)]
pub(crate) struct ManagedOriginal {
    pub(crate) id: Uuid,
    pub(crate) bucket: String,
    pub(crate) key: String,
    pub(crate) version: i64,
    pub(crate) name: String,
    pub(crate) size: i64,
    pub(crate) sha256: String,
}

pub(crate) async fn managed_original(
    db: &mut PgConnection,
    target: &Record,
    slot: &Value,
) -> Result<Option<ManagedOriginal>, Fault> {
    let object: Uuid = required(slot, "object_id")?
        .parse()
        .map_err(|_| Fault::rule("CANONICAL_RECORD_INVALID"))?;
    Ok(sqlx::query_as(
        "SELECT o.id,o.bucket,o.object_key AS key,o.object_version::bigint AS version,
                o.display_name AS name,o.size::bigint,encode(o.sha256,'hex') AS sha256
         FROM checklist.object_references r JOIN checklist.objects o ON o.id=r.object_id
         WHERE r.project_id=$1 AND r.ref_kind='media_item_target' AND r.ref_id=$2
           AND r.representation='original' AND r.active AND r.object_id=$3
           AND o.project_id=r.project_id AND o.ticket_id IS NOT DISTINCT FROM r.ticket_id
           AND o.ticket_id IS NOT DISTINCT FROM $4::text
           AND o.object_version=$5 AND o.size=$6 AND encode(o.sha256,'hex')=$7
           AND o.bucket_role='managed' AND o.kind='media' AND o.state='available' AND o.provider_version IS NULL
           AND NOT EXISTS (SELECT 1 FROM checklist.object_removal_intents d
                           WHERE d.object_id=o.id AND d.state='admitted')
         FOR SHARE OF o,r",
    )
    .bind(target.project()).bind(target.id()).bind(object).bind(slot["object_ticket_id"].as_str())
    .bind(slot["object_version"].as_i64()).bind(slot["size"].as_i64()).bind(slot["sha256"].as_str())
    .fetch_optional(db).await?)
}

pub(super) async fn worker_round(
    db: &mut PgConnection,
    round: &Record,
    args: &Value,
    access: &mut PageAccess<'_>,
) -> Result<Value, Fault> {
    let auth = access.auth;
    let manifest = manifest(db, round).await?;
    let mut result = pick(
        &round.body,
        &[
            "id",
            "project_id",
            "type_id",
            "title",
            "state",
            "revision",
            "origin",
            "created_at",
            "task_id",
        ],
    );
    if round.body["origin"] == "agent" {
        result["author"] = round.body["author"].clone();
        result["author_session_id"] = round.body["author_session_id"].clone();
    }
    if let Some(closure) = round.body.get("closure") {
        result["closure"] = pick(
            closure,
            &[
                "counts",
                "total",
                "closed_at",
                "follow_ups",
                "outcomes",
                "needs_look_item_ids",
            ],
        );
    }
    if let Some(sent) = round.body.get("last_result_sent") {
        result["last_result_sent"] = safe_send(sent);
    }
    result["task"] = task(db, round).await?;
    result["observed_context_token"] = json!(token(db, round, auth).await?);
    result["context_attention"] = json!(!array(&round.body["attention_ids"]).is_empty());
    result["manifest"] = manifest
        .as_ref()
        .map(|r| pick(&r.body, &["id", "digest"]))
        .unwrap_or_else(|| json!({}));
    let (definition, context) = parts(db, round).await?;
    let active = matches!(round.body["state"].as_str(), Some("draft" | "open"));
    let super::lists::ItemPage { mut summary, rows } = super::lists::page(
        db,
        round,
        manifest.as_ref(),
        &definition,
        args,
        access,
        Method::RoundGet,
    )
    .await?;
    let mut items = Vec::new();
    for super::lists::ItemRow {
        reference: row,
        item,
        target,
        task,
    } in rows
    {
        let mut value = pick(
            &target.body,
            &[
                "title",
                "metadata",
                "review_basis_signature",
                "candidate_ids",
                "publication_ready",
            ],
        );
        value["id"] = json!(item.id());
        value["item_id"] = json!(item.id());
        value["revision"] = row["revision"].clone();
        value["expected_revision"] = row["revision"].clone();
        value["target_id"] = json!(target.id());
        value["task"] = task;
        value["disposition"] = row["disposition"].clone();
        if let Some(id) = item.body.get("task_id") {
            value["task_id"] = id.clone();
        }
        if active {
            let draft;
            let selected_draft = if item.body["draft_target_id"] == target.id() {
                &target
            } else {
                draft = draft_target(db, &item).await?;
                &draft
            };
            let projected = preview(db, &item, selected_draft, &definition, &context).await?;
            value["publication_preview"] =
                pick(&projected, &["review_basis_signature", "publication_ready"]);
            value["publication_preview"]["target_id"] = json!(selected_draft.id());
        }
        if let Some(id) = row["decision_id"].as_str().filter(|v| !v.is_empty()) {
            let decision = child(db, item.project(), DECISION, id, "item_id", item.id()).await?;
            if active && let Some(link) = current_rework(db, &item, &target, &decision).await? {
                value["rework_link"] = link;
            }
            let mut safe = pick(
                &decision.body,
                &[
                    "id",
                    "project_id",
                    "round_id",
                    "item_id",
                    "target_id",
                    "disposition",
                    "winner_id",
                    "none_fit",
                    "note",
                    "created_at",
                    "supersedes_decision_id",
                    "withdraws_decision_id",
                ],
            );
            safe["decision_id"] = json!(decision.id());
            safe["decided_at"] = decision.body["created_at"].clone();
            for (key, val) in pick(
                &safe,
                &["decision_id", "decided_at", "winner_id", "none_fit", "note"],
            )
            .as_object()
            .expect("closed decision")
            {
                value[key] = val.clone();
            }
            value["decision"] = safe;
        }
        value["agent_suggestions"] = json!(suggestions(db, round, &item, &target).await?.1);
        items.push(value);
    }
    result["items"] = json!(items);
    summary["rows"] = json!(items);
    for (key, value) in pick(
        &summary,
        &[
            "rows",
            "total",
            "counts",
            "snapshot",
            "has_more",
            "next_cursor",
            "requires_current_observation",
        ],
    )
    .as_object()
    .expect("projected page")
    {
        result[key] = value.clone();
    }
    Ok(result)
}

pub(super) async fn suggestions(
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
