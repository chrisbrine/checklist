use super::{draft_target, manifest, parts, preview};
use crate::{
    ATTENTION, Admission, CONTEXT, Fault, ITEM, ROUND, Record, TARGET, array, get_record,
    insert_record, lists, reads,
    records::{Row, child, decode, from_arg, new_record, required, select},
    replace_head,
};
use crate::{canonical::signature, schema::Definition};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::{BTreeMap, BTreeSet};

#[derive(sqlx::FromRow)]
struct ReadyMember {
    item_id: String,
    item_revision: i64,
    target_id: String,
    target_revision: i64,
    ready: Option<bool>,
}

pub struct ReadySet {
    pub count: u64,
    pub digest: Digest,
}

pub struct ReadySetHash(Context);

impl Default for ReadySetHash {
    fn default() -> Self {
        Self::new()
    }
}

impl ReadySetHash {
    pub fn new() -> Self {
        Self(Context::new(&SHA256))
    }

    pub fn push(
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

    pub fn finish(self) -> Result<Digest, Error> {
        Ok(Digest::from_slice(self.0.finish().as_ref())?)
    }
}

pub(super) async fn ready_set(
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

pub(super) async fn round_view(
    db: &mut PgConnection,
    round: &Record,
    auth: &Admission,
) -> Result<Value, Fault> {
    if auth.owner {
        reads::owner_header(db, round, auth).await
    } else {
        let mut access = lists::PageAccess {
            auth,
            snapshots: lists::SnapshotStorage::Inline,
        };
        reads::worker_round(db, round, &json!({}), &mut access).await
    }
}

pub(super) async fn sources_for(
    db: &mut PgConnection,
    round: &Record,
) -> Result<Vec<Record>, Fault> {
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

pub(super) async fn snapshot(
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

pub(crate) async fn context_sources(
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

pub(super) async fn effective_signature(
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
            if item_targets_changed(db, &item, (&draft, published.as_ref()), old, new, context)
                .await?
            {
                return Ok(true);
            }
        }
    }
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
            crate::id(id)?,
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
