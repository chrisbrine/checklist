use super::{
    ATTENTION, Admission, CONTEXT, DEFINITION, Fault, ITEM, MANIFEST, Method, ROUND, Record,
    TARGET, TYPE, array, current_type, get_record, id, insert_record, manifest, pick,
    records::{Row, child, decode, from_arg, new_record, required, select, visible_round},
    replace_head, revision,
    targets::{
        ShapeInput, candidates, save_target, target_candidates, target_preview, target_shape,
    },
    text, types,
};
use super::{canonical::signature, schema::Definition};
use crate::Error;
use checklist_domain::identity::Digest;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

pub(super) async fn write(
    db: &mut PgConnection,
    method: Method,
    project: &str,
    args: &Value,
    auth: &Admission,
) -> Result<Value, Fault> {
    use Method::*;
    if method == RoundCreate {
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
        return round_view(db, &round, auth).await;
    }
    if matches!(method, ItemCreate | ItemUpdate) {
        return edit_item(db, method, project, args, auth).await;
    }
    let mut round = visible_round(db, project, &args["round_id"]).await?;
    if method == ItemLinkTask {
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
        require_open(&round)?;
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
            return super::reads::owner_item(db, &round, &item).await;
        }
        let mut result = pick(
            &item.body,
            &["id", "round_id", "revision", "task_id", "task_linked_by"],
        );
        result["task"] = task(db, &item).await?;
        return Ok(result);
    }
    revision(args, &round.body)?;
    match method {
        RoundLinkTask => {
            require_open(&round)?;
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
            require_open(&round)?;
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

fn require_open(round: &Record) -> Result<(), Fault> {
    if !round.body["state"]
        .as_str()
        .is_some_and(checklist_domain::media_authoring::draft_or_open)
    {
        return Err(Fault::rule("MEDIA_ROUND_CLOSED"));
    }
    Ok(())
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

pub(super) async fn task(db: &mut PgConnection, record: &Record) -> Result<Value, Fault> {
    let Some(id) = record.body["task_id"].as_str() else {
        return Ok(Value::Null);
    };
    Ok(sqlx::query_scalar("SELECT jsonb_build_object('id',t.id,'key',t.key,'title',t.title,
        'status_name',COALESCE(s.name,'')) FROM checklist.tickets t LEFT JOIN checklist.statuses s
        ON (t.project_id,t.status_id)=(s.project_id,s.id) WHERE t.project_id=$1 AND t.id=$2 AND NOT t.purged")
        .bind(record.project()).bind(id).fetch_optional(db).await?.unwrap_or_else(|| json!({"id":id,"key":null})))
}

pub(super) fn safe_send(sent: &Value) -> Value {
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
    let (mut item, mut round, previous) = if method == Method::ItemCreate {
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
    };
    require_open(&round)?;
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

pub(crate) async fn parts(
    db: &mut PgConnection,
    round: &Record,
) -> Result<(Record, Record), Fault> {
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

pub(crate) async fn draft_target(db: &mut PgConnection, item: &Record) -> Result<Record, Fault> {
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

pub(crate) async fn preview(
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

pub(crate) async fn token(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<String, Fault> {
    Ok(token_and_ready_set(db, round, auth).await?.0)
}

pub(crate) async fn token_and_ready_set(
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

pub(crate) async fn token_basis(
    db: &mut PgConnection,
    round: &Record,
) -> Result<Vec<Value>, Fault> {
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

pub(crate) fn context_token(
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

#[derive(sqlx::FromRow)]
struct ReadyMember {
    item_id: String,
    item_revision: i64,
    target_id: String,
    target_revision: i64,
    ready: Option<bool>,
}

pub(crate) struct ReadySet {
    pub(crate) count: u64,
    pub(crate) digest: Digest,
}

pub(crate) struct ReadySetHash(Context);

impl ReadySetHash {
    pub(crate) fn new() -> Self {
        Self(Context::new(&SHA256))
    }

    pub(crate) fn push(
        &mut self,
        item: &str,
        item_revision: i64,
        target: &str,
        target_revision: i64,
    ) -> Result<(), Error> {
        let tuple = Digest::canonical(&(item, item_revision, target, target_revision))?;
        self.0.update(tuple.as_bytes());
        Ok(())
    }

    pub(crate) fn finish(self) -> Result<Digest, Error> {
        Ok(Digest::from_slice(self.0.finish().as_ref())?)
    }
}

async fn ready_set(
    db: &mut PgConnection,
    round: &Record,
    definition: &Record,
    context: &Record,
) -> Result<ReadySet, Fault> {
    let mut count = 0;
    let mut digest = ReadySetHash::new();
    let mut after = String::new();
    loop {
        let members = sqlx::query_as::<_, ReadyMember>(
            "SELECT item.id::text AS item_id,item.revision::bigint AS item_revision,
                    target.id::text AS target_id,target.revision::bigint AS target_revision,
                    CASE WHEN target.details->>'type_revision_id'=$3
                         THEN (target.details->>'publication_ready')::boolean END AS ready
             FROM checklist.media_records item
             JOIN checklist.media_records target ON (target.project_id,target.item_id,target.id)=
                  (item.project_id,item.id,item.details->>'draft_target_id')
                  AND target.family='media_item_target'
             WHERE item.project_id=$1 AND item.round_id=$2 AND item.family='media_item'
               AND COALESCE(item.state,'') NOT IN ('deleting','deleted','tombstone')
               AND item.id COLLATE \"C\" > $4
             ORDER BY item.id COLLATE \"C\" LIMIT 128",
        )
        .bind(round.project())
        .bind(round.id())
        .bind(definition.id())
        .bind(&after)
        .fetch_all(&mut *db)
        .await?;
        if members.is_empty() {
            break;
        }
        for member in members {
            let ready = if let Some(ready) = member.ready {
                ready
            } else {
                let item = get_record(db, round.project(), ITEM, &member.item_id).await?;
                let target = draft_target(db, &item).await?;
                preview(db, &item, &target, definition, context).await?["publication_ready"] == true
            };
            if ready {
                digest.push(
                    &member.item_id,
                    member.item_revision,
                    &member.target_id,
                    member.target_revision,
                )?;
                count += 1;
            }
            after = member.item_id;
        }
    }
    Ok(ReadySet {
        count,
        digest: digest.finish()?,
    })
}

async fn round_view(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    if auth.owner {
        super::reads::owner_header(db, round, auth).await
    } else {
        let mut access = super::lists::PageAccess {
            auth,
            snapshots: super::lists::SnapshotStorage::Inline,
        };
        super::reads::worker_round(db, round, &json!({}), &mut access).await
    }
}

async fn sources_for(db: &mut PgConnection, round: &Record) -> Result<Vec<Record>, Fault> {
    let rows = sqlx::query_as::<_,Row>(sqlx::AssertSqlSafe(format!(
        "{} WHERE project_id=$1 AND family='media_review_context'
        AND (id=(SELECT id FROM checklist.media_records WHERE project_id=$1 AND family='media_review_context'
            AND details->>'kind'='project_approval' ORDER BY storage_order DESC LIMIT 1)
        OR id IN (SELECT DISTINCT ON (details->>'instruction_id') id FROM checklist.media_records
            WHERE project_id=$1 AND family='media_review_context' AND details->>'kind'='instruction'
            ORDER BY details->>'instruction_id',storage_order DESC)) ORDER BY (details->>'kind'='project_approval') DESC,id",select())))
        .bind(round.project()).fetch_all(&mut *db).await?;
    let mut sources = Vec::new();
    for row in rows {
        let source = decode(db, CONTEXT, row).await?;
        if covers(&source.body, &round.body["type_id"], round.id(), None) {
            sources.push(source);
        }
    }
    Ok(sources)
}

fn covers(source: &Value, type_id: &Value, round: &str, item: Option<&str>) -> bool {
    (!source["type_id"].is_string() || source["type_id"] == *type_id)
        && (!source["round_id"].is_string() || source["round_id"] == round)
        && item.is_none_or(|item| {
            array(&source["item_ids"]).is_empty()
                || array(&source["item_ids"]).iter().any(|id| id == item)
        })
}

async fn snapshot(
    db: &mut PgConnection,
    round: &Record,
    definition: &Record,
    sources: &[Record],
    prior: Option<&Record>,
    auth: &Admission,
) -> Result<Record, Fault> {
    let signatures = sources
        .iter()
        .map(|s| required(&s.body, "signature"))
        .collect::<Result<Vec<_>, _>>()?;
    let mut refs = vec![round.reference(), definition.reference()];
    refs.extend(sources.iter().map(Record::reference));
    refs.extend(prior.map(Record::reference));
    let context = new_record(
        CONTEXT,
        round.project(),
        json!({"kind":"snapshot","round_id":round.id(),
        "type_id":round.body["type_id"],"type_revision_id":definition.id(),
        "source_ids":sources.iter().map(Record::id).collect::<Vec<_>>(),"signature":signature(&json!(signatures))}),
        refs,
        auth,
    );
    insert_record(db, &context, auth.proof).await?;
    Ok(context)
}

pub(super) async fn context_sources(
    db: &mut PgConnection,
    context: &Record,
) -> Result<Vec<Record>, Fault> {
    let mut sources = Vec::new();
    for source in array(&context.body["source_ids"]) {
        let record = from_arg(db, context.project(), CONTEXT, source).await?;
        if !matches!(
            record.body["kind"].as_str(),
            Some("project_approval" | "instruction")
        ) {
            return Err(Fault::rule("CANONICAL_RECORD_INVALID"));
        }
        sources.push(record);
    }
    Ok(sources)
}

async fn effective_signature(
    db: &mut PgConnection,
    context: &Record,
    item: &str,
) -> Result<String, Fault> {
    let sources = context_sources(db, context).await?;
    let mut signatures = Vec::new();
    for source in &sources {
        if covers(
            &source.body,
            &context.body["type_id"],
            required(&context.body, "round_id")?,
            Some(item),
        ) {
            signatures.push(required(&source.body, "signature")?);
        }
    }
    signatures.sort_unstable();
    Ok(signature(&json!(signatures)))
}

pub(super) async fn observe_type_adoption(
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
            select()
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
            let (prior, context) = parts(db, &round).await?;
            let prior_schema = Definition::parse(&prior.body["schema"], type_record.id())?;
            let new_schema = Definition::parse(&new.body["schema"], type_record.id())?;
            let pending: bool = sqlx::query_scalar(
                "SELECT EXISTS (SELECT 1 FROM checklist.media_records
                WHERE project_id=$1 AND family='media_context_attention' AND round_id=$2
                AND state='pending' AND details->>'proposed_type_revision_id' IS NOT NULL)",
            )
            .bind(round.project())
            .bind(round.id())
            .fetch_one(&mut *db)
            .await?;
            let mut relevant = pending
                || prior.body["rubric"] != new.body["rubric"]
                || !array(&type_record.body["adoptions"])
                    .iter()
                    .any(|a| a["type_revision_id"] == prior.id())
                || prior_schema.material_definition(&BTreeSet::new(), &BTreeSet::new())
                    != new_schema.material_definition(&BTreeSet::new(), &BTreeSet::new());
            if !relevant && prior.id() != new.id() {
                relevant = used_basis_changes(db, &round, &prior, new, &context).await?;
            }
            if relevant {
                note_attention(db, &mut round, new, &context, auth).await?;
            }
        }
    }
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
            select()
        )))
        .bind(round.project())
        .bind(round.id())
        .bind(&after)
        .fetch_all(&mut *db)
        .await?;
        if rows.is_empty() {
            return Ok(false);
        }
        for row in rows {
            let item = decode(db, ITEM, row).await?;
            after = item.id().to_owned();
            let draft = draft_target(db, &item).await?;
            let paged_member = match &entries {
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
                Some(id) => {
                    Some(child(db, item.project(), TARGET, id, "item_id", item.id()).await?)
                }
                None => None,
            };
            for target in std::iter::once(&draft).chain(published.as_ref()) {
                let before = preview(db, &item, target, old, context).await?;
                match preview(db, &item, target, new, context).await {
                    Err(Fault::Rule("INVALID_INPUT", _)) => return Ok(true),
                    Err(error) => return Err(error),
                    Ok(after)
                        if after["review_basis_signature"] != before["review_basis_signature"] =>
                    {
                        return Ok(true);
                    }
                    Ok(_) => (),
                }
            }
        }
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

async fn migrate_type_attention(
    db: &mut PgConnection,
    round: &mut Record,
    type_revision: &Record,
    prior: &Record,
    auth: &Admission,
) -> Result<(), Fault> {
    let mut attention = Vec::new();
    let mut retained = Vec::new();
    for id in array(&round.body["attention_ids"]) {
        let record = child(
            db,
            round.project(),
            ATTENTION,
            super::id(id)?,
            "round_id",
            round.id(),
        )
        .await?;
        if record.body["proposed_type_revision_id"].is_string() {
            attention.push(record);
        } else {
            retained.push(id.clone());
        }
    }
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
