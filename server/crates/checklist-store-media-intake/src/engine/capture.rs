use super::{Admission, Fault, Record, array, files, get, media, record, rule, signature, stored};
use serde_json::{Value, json};
use sqlx::PgConnection;
use std::collections::BTreeMap;

type ChunkResult = (Vec<String>, Vec<String>);

pub(super) async fn rows(
    db: &mut PgConnection,
    scope: Scope<'_>,
    rows: &mut [Record],
    selected: Vec<usize>,
) -> Result<ChunkResult, Fault> {
    let mut groups = groups(rows)?;
    let mut committed = Vec::new();
    let mut failed = Vec::new();
    for index in selected {
        match capture_row(db, &scope, rows, index, &mut groups).await? {
            Outcome::Skipped => (),
            Outcome::Committed(id) => committed.push(id),
            Outcome::Failed(id) => failed.push(id),
        }
    }
    Ok((committed, failed))
}

#[derive(Default)]
struct Group {
    by_slot: BTreeMap<String, usize>,
    by_index: BTreeMap<usize, usize>,
    candidates: BTreeMap<usize, Value>,
    item: Option<Value>,
}

fn slot(row: &Record) -> Result<Value, Fault> {
    let row = &row.body;
    let mut slot = json!({"slot_id":row["slot_id"],"sha256":row["sha256"]});
    if row["media_kind"] == "text" && row["object_required"] != true {
        slot["text"] = json!(stored(&row["text"])?);
        slot["encoding"] = json!("utf-8-exact-v1");
    } else {
        slot["attachment_id"] = json!(stored(&row["object_id"])?);
        for key in [
            "object_id",
            "object_version",
            "object_ticket_id",
            "media_kind",
            "size",
        ] {
            slot[key] = row[key].clone();
        }
        if row["media_kind"] == "text" {
            slot["encoding"] = json!("utf-8-exact-v1");
        }
    }
    Ok(slot)
}

pub(super) async fn target_candidates(
    db: &mut PgConnection,
    item: &Record,
    target: &Record,
) -> Result<Vec<Record>, Fault> {
    let mut candidates = Vec::new();
    for id in array(&target.body["candidate_ids"]) {
        candidates.push(super::child(db, item, media::CANDIDATE, id, "item_id").await?);
    }
    Ok(candidates)
}

pub(super) async fn save_target(
    db: &mut PgConnection,
    item: &Record,
    shape: Value,
    candidates: &[Record],
    previous: Option<&Record>,
    auth: &Admission,
) -> Result<Record, Fault> {
    let target = media::targets::save_target(db, item, shape, previous, auth).await?;
    files::attach_target(db, &target, &slots(candidates)).await?;
    Ok(target)
}

pub(super) fn slots(candidates: &[Record]) -> Vec<&Value> {
    candidates
        .iter()
        .flat_map(|candidate| array(&candidate.body["slots"]))
        .collect()
}

pub(super) async fn effective_signature(
    db: &mut PgConnection,
    context: &Record,
    item: &str,
) -> Result<String, Fault> {
    let mut signatures = Vec::new();
    for id in array(&context.body["source_ids"]) {
        let source = get(db, context.project(), media::CONTEXT, id).await?;
        let body = &source.body;
        if !matches!(
            body["kind"].as_str(),
            Some("project_approval" | "instruction")
        ) {
            return Err(rule("CANONICAL_RECORD_INVALID"));
        }
        if (!body["type_id"].is_string() || body["type_id"] == context.body["type_id"])
            && (!body["round_id"].is_string() || body["round_id"] == context.body["round_id"])
            && (array(&body["item_ids"]).is_empty()
                || array(&body["item_ids"]).iter().any(|id| id == item))
        {
            signatures.push(stored(&body["signature"])?.to_owned());
        }
    }
    signatures.sort_unstable();
    Ok(signature(&json!(signatures)))
}

pub(super) struct Scope<'a> {
    pub(super) intake: &'a Record,
    pub(super) round: &'a Record,
    pub(super) definition: &'a Record,
    pub(super) context: &'a Record,
    pub(super) auth: &'a Admission,
}
enum Outcome {
    Skipped,
    Committed(String),
    Failed(String),
}
#[derive(Clone, Copy)]
struct Position {
    rank: usize,
    first: usize,
    first_at_rank: usize,
}
fn groups(rows: &[Record]) -> Result<BTreeMap<String, Group>, Fault> {
    let mut groups = BTreeMap::<String, Group>::new();
    for (index, row) in rows
        .iter()
        .enumerate()
        .filter(|(_, row)| row.body["disposition"] == "include")
    {
        let group = stored(&row.body["group_id"])?;
        let slot = stored(&row.body["slot_id"])?;
        let group = groups.entry(group.to_owned()).or_default();
        let rank = group.by_slot.entry(slot.to_owned()).or_default();
        group.by_index.insert(index, *rank);
        *rank += 1;
        if row.body["capture_state"] == "committed" {
            group.item = Some(row.body["item_id"].clone());
            group
                .candidates
                .insert(group.by_index[&index], row.body["candidate_id"].clone());
        }
    }

    Ok(groups)
}
fn position(group: &Group, index: usize) -> Result<Position, Fault> {
    let rank = group.by_index[&index];
    let first = *group
        .by_index
        .keys()
        .next()
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    let first_at_rank = group
        .by_index
        .iter()
        .find_map(|(&i, &r)| (r == rank).then_some(i))
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    Ok(Position {
        rank,
        first,
        first_at_rank,
    })
}
async fn capture_row(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    rows: &mut [Record],
    index: usize,
    groups: &mut BTreeMap<String, Group>,
) -> Result<Outcome, Fault> {
    if let Some(outcome) = validate_row(db, scope, rows, index).await? {
        return Ok(outcome);
    }
    let row = &rows[index];
    let group = groups
        .get_mut(stored(&row.body["group_id"])?)
        .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
    let position = position(group, index)?;
    let Position { rank, .. } = position;
    let (mut item, previous) = item_basis(db, scope, rows, group, position.first).await?;
    let CandidateBasis {
        candidate,
        candidate_id,
        candidates,
        joined,
    } = candidate(
        db,
        scope,
        CandidateInput {
            rows,
            index,
            group,
            position,
            item: &item,
            previous: previous.as_ref(),
        },
    )
    .await?;
    let target = item_target(
        db,
        scope,
        &rows[index],
        &mut item,
        previous.as_ref(),
        &candidates,
    )
    .await?;
    let id = commit_row(
        db,
        rows,
        index,
        Captured {
            item: &item,
            target: &target,
            candidate: &candidate,
            candidate_id: candidate_id.clone(),
            joined,
        },
    )
    .await?;
    group.item = Some(item.body["id"].clone());
    group.candidates.insert(rank, candidate_id);
    Ok(Outcome::Committed(id))
}
async fn item_basis(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    rows: &[Record],
    group: &Group,
    first: usize,
) -> Result<(Record, Option<Record>), Fault> {
    let Scope {
        intake,
        round,
        auth,
        ..
    } = *scope;
    let item = match &group.item {
        Some(id) => get(db, intake.project(), media::ITEM, id).await?,
        None => record(
            media::ITEM,
            intake.project(),
            json!({
                "round_id":round.id(),"intake_id":intake.id(),"state":"draft",
                "title":rows[first].body["title"],"order":rows[first].body["order"],
            }),
            vec![round.reference(), intake.reference()],
            auth,
        ),
    };
    let previous = if group.item.is_some() {
        let previous = super::child(
            db,
            &item,
            media::TARGET,
            &item.body["draft_target_id"],
            "item_id",
        )
        .await?;
        if previous.body["published_from_target_id"].is_string() {
            return Err(rule("MEDIA_PLAN_REQUIRED"));
        }
        Some(previous)
    } else {
        None
    };

    Ok((item, previous))
}
struct CandidateInput<'a> {
    rows: &'a [Record],
    index: usize,
    group: &'a Group,
    position: Position,
    item: &'a Record,
    previous: Option<&'a Record>,
}
struct CandidateBasis {
    candidate: Record,
    candidate_id: Value,
    candidates: Vec<Record>,
    joined: Option<Value>,
}
async fn candidate(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    input: CandidateInput<'_>,
) -> Result<CandidateBasis, Fault> {
    let Scope {
        intake,
        round,
        auth,
        ..
    } = *scope;
    let CandidateInput {
        rows,
        index,
        group,
        position,
        item,
        previous,
    } = input;
    let Position {
        rank,
        first_at_rank,
        ..
    } = position;
    let row = &rows[index];
    let mut candidates = match previous {
        Some(previous) => target_candidates(db, item, previous).await?,
        None => Vec::new(),
    };
    let mut slots = vec![slot(row)?];
    let mut refs = vec![item.reference(), row.reference()];
    let joined = group.candidates.get(&rank).cloned();
    if let Some(old) = &joined {
        let position = candidates
            .iter()
            .position(|candidate| candidate.body["id"] == *old)
            .ok_or_else(|| rule("CANONICAL_RECORD_INVALID"))?;
        let original = candidates.remove(position);
        slots.extend(array(&original.body["slots"]).iter().cloned());
        refs.push(original.reference());
    }
    slots.sort_by(|a, b| a["slot_id"].as_str().cmp(&b["slot_id"].as_str()));
    let slots = json!(slots);
    let candidate = record(
        media::CANDIDATE,
        intake.project(),
        json!({
            "round_id":round.id(),"item_id":item.id(),"slots":slots,"content_signature":signature(&slots),
            "source_name":rows[first_at_rank].body["name"],"intake_row_id":rows[first_at_rank].id(),
        }),
        refs,
        auth,
    );
    let candidate_id = candidate.body["id"].clone();
    media::insert_record(db, &candidate, auth.proof).await?;
    candidates.push(candidate.clone());
    candidates.sort_by(|a, b| a.id().cmp(b.id()));
    Ok(CandidateBasis {
        candidate,
        candidate_id,
        candidates,
        joined,
    })
}
async fn item_target(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    row: &Record,
    item: &mut Record,
    previous: Option<&Record>,
    candidates: &[Record],
) -> Result<Record, Fault> {
    let Scope {
        definition,
        context,
        auth,
        ..
    } = *scope;
    let context_signature = effective_signature(db, context, item.id()).await?;
    let shape = media::target_shape(media::ShapeInput {
        item_id: item.id(),
        title: stored(&item.body["title"])?,
        metadata: &row.body["metadata"],
        candidates,
        definition,
        context,
        context_signature: &context_signature,
        references: &json!([]),
    })?;
    let target = save_target(db, item, shape, candidates, previous, auth).await?;
    if let Some(previous) = previous {
        files::release(db, previous).await?;
    }
    item.body["draft_target_id"] = json!(target.id());
    item.append_reference(&target)?;
    if previous.is_some() {
        media::replace_head(db, item).await?;
    } else {
        media::insert_record(db, item, auth.proof).await?;
    }

    Ok(target)
}
struct Captured<'a> {
    item: &'a Record,
    target: &'a Record,
    candidate: &'a Record,
    candidate_id: Value,
    joined: Option<Value>,
}
async fn commit_row(
    db: &mut PgConnection,
    rows: &mut [Record],
    index: usize,
    captured: Captured<'_>,
) -> Result<String, Fault> {
    let Captured {
        item,
        target,
        candidate,
        candidate_id,
        joined,
    } = captured;
    if let Some(old) = joined {
        for peer in rows
            .iter_mut()
            .filter(|peer| peer.body["candidate_id"] == old)
        {
            peer.body["candidate_id"] = candidate_id.clone();
            media::replace_head(db, peer).await?;
        }
    }
    let row = &mut rows[index];
    row.body["capture_state"] = json!("committed");
    row.body["item_id"] = json!(item.id());
    row.body["target_id"] = json!(target.id());
    row.body["candidate_id"] = candidate_id.clone();
    row.body
        .as_object_mut()
        .expect("row")
        .remove("capture_error");
    row.append_reference(item)?;
    row.append_reference(target)?;
    row.append_reference(candidate)?;
    // The shared head writer preserves canonical relation columns. Set the
    // row's newly attached item relation before replacing the same revision.
    sqlx::query(
        "UPDATE checklist.media_records SET item_id=$1 WHERE project_id=$2 AND id=$3 AND family=$4",
    )
    .bind(item.id())
    .bind(row.project())
    .bind(row.id())
    .bind(row.family)
    .execute(&mut *db)
    .await?;
    media::replace_head(db, row).await?;
    files::release(db, row).await?;
    Ok(row.id().to_owned())
}

async fn validate_row(
    db: &mut PgConnection,
    scope: &Scope<'_>,
    rows: &mut [Record],
    index: usize,
) -> Result<Option<Outcome>, Fault> {
    let Scope { round, auth, .. } = *scope;
    let row = &rows[index];
    if row.body["capture_state"] == "committed" {
        return Ok(Some(Outcome::Skipped));
    }
    if let Some(code) = files::validate_capture(db, row, round, auth).await? {
        let row = &mut rows[index];
        row.body["capture_state"] = json!("failed");
        row.body["capture_error"] =
            json!({"code":code,"message":"The frozen source was not captured."});
        media::replace_head(db, row).await?;
        return Ok(Some(Outcome::Failed(row.id().to_owned())));
    }
    Ok(None)
}
