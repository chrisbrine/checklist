mod attention;
pub(crate) use attention::observe_type_adoption;

use super::{draft_target, preview};
use crate::{
    Admission, CONTEXT, Fault, ITEM, Record, array,
    canonical::signature,
    get_record, insert_record, lists, reads,
    records::{Row, SELECT, decode, from_arg, new_record, required},
};
use checklist_domain::identity::Digest;
use checklist_store_core::Error;
use ring::digest::{Context, SHA256};
use serde_json::{Value, json};
use sqlx::PgConnection;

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
        let members = sqlx::query_as::<_, ReadyMember>(include_str!("basis/ready_set.sql"))
            .bind(round.project())
            .bind(round.id())
            .bind(definition.id())
            .bind(&after)
            .fetch_all(&mut *db)
            .await?;
        if members.is_empty() {
            break;
        }
        after = collect_ready_members(
            db,
            round,
            members,
            (definition, context),
            (&mut digest, &mut count),
        )
        .await?;
    }
    Ok(ReadySet {
        count,
        digest: digest.finish()?,
    })
}

async fn collect_ready_members(
    db: &mut PgConnection,
    round: &Record,
    members: Vec<ReadyMember>,
    (definition, context): (&Record, &Record),
    (digest, count): (&mut ReadySetHash, &mut u64),
) -> Result<String, Fault> {
    let mut after = String::new();
    for member in members {
        let ready = member_publication_ready(db, round, &member, definition, context).await?;
        if ready {
            digest.push(
                &member.item_id,
                member.item_revision,
                &member.target_id,
                member.target_revision,
            )?;
            *count += 1;
        }
        after = member.item_id;
    }
    Ok(after)
}

async fn member_publication_ready(
    db: &mut PgConnection,
    round: &Record,
    member: &ReadyMember,
    definition: &Record,
    context: &Record,
) -> Result<bool, Fault> {
    if let Some(ready) = member.ready {
        return Ok(ready);
    }
    let item = get_record(db, round.project(), ITEM, &member.item_id).await?;
    let target = draft_target(db, &item).await?;
    Ok(preview(db, &item, &target, definition, context).await?["publication_ready"] == true)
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
            ORDER BY details->>'instruction_id',storage_order DESC)) ORDER BY (details->>'kind'='project_approval') DESC,id",SELECT)))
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
