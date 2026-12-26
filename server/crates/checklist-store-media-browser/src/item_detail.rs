use crate::{
    MediaReply, MediaScope, build_media_task, clip_chars,
    fence::PreparedRead,
    items_advice::{AdviceSummary, project_advice, project_decision},
    items_files::{ItemFiles, ItemFilesInput, load_files_batch},
    items_hydrate::{
        LayoutInfo, cap_total_texts, dismissed_set, hint_text, project_texts, total_text_json_bytes,
    },
    json_bytes,
};
use checklist_domain::protocol::dto::{MediaDecision, MediaFollowUp, MediaItem, MediaItemDetail};
use checklist_store_core::Error;
use serde_json::{Value, json};
use sqlx::PgConnection;

#[derive(sqlx::FromRow)]
struct SingleItemRow {
    id: String,
    project_id: String,
    round_id: String,
    revision: String,
    target_id: String,
    published: bool,
    ready: bool,
    title: String,
    item_order: i64,
    disposition: String,
    round_title: String,
    schema: Value,
    dismissed: Value,
    target_body: Value,
    candidates_json: Value,
    decision_id: Option<String>,
    decision_body: Option<Value>,
    decision_created_at: Option<String>,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    task_status_name: Option<String>,
}

#[derive(sqlx::FromRow)]
struct AdviceRow {
    id: String,
    created_at: String,
    body: Value,
}

#[derive(sqlx::FromRow)]
struct FollowUpRow {
    kind: String,
    task_id: Option<String>,
    task_key: Option<String>,
    task_title: Option<String>,
    task_status_name: Option<String>,
    reason: Option<String>,
}

pub(crate) async fn read(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    item_id: &str,
    prep: &PreparedRead<'_>,
) -> Result<MediaReply, Error> {
    let row: SingleItemRow = sqlx::query_as(include_str!("sql/item_single.sql"))
        .bind(scope.project)
        .bind(round_id)
        .bind(item_id)
        .bind(scope.can_read_tickets)
        .fetch_optional(&mut *db)
        .await?
        .ok_or(Error::NotFound)?;
    let detail = hydrate_single(db, scope, round_id, item_id, row).await?;
    let data = fit_item_detail(detail, scope.kind.byte_limit(scope.query))?;
    MediaReply::json(scope, data, Some(prep.plain.clone()))
}

fn fit_item_detail(mut detail: MediaItemDetail, cap: usize) -> Result<Value, Error> {
    loop {
        let data = json!({"schema_version": 1, "item": &detail});
        let total = json_bytes(&json!({"data": &data}))?;
        if total <= cap {
            return Ok(data);
        }
        let cur_texts = total_text_json_bytes(&detail.summary.texts);
        let floor = detail.summary.texts.len() * 2;
        if cur_texts <= floor {
            return Err(Error::ResultTooLarge);
        }
        let excess = total - cap;
        let next_cap = cur_texts.saturating_sub(excess).max(floor);
        cap_total_texts(&mut detail.summary.texts, next_cap);
        if total_text_json_bytes(&detail.summary.texts) >= cur_texts {
            return Err(Error::ResultTooLarge);
        }
    }
}

async fn hydrate_single(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    round_id: &str,
    item_id: &str,
    row: SingleItemRow,
) -> Result<MediaItemDetail, Error> {
    let layout = LayoutInfo::from_schema(&row.schema);
    let cands = row.candidates_json.as_array().cloned().unwrap_or_default();
    let files = load_files_batch(
        db,
        scope.project,
        &layout,
        &[ItemFilesInput {
            target_id: &row.target_id,
            target_body: &row.target_body,
            candidates: &cands,
        }],
    )
    .await?
    .into_iter()
    .next()
    .ok_or(Error::Conflict)?;
    let advice_rows: Vec<AdviceRow> = sqlx::query_as(include_str!("sql/item_advice.sql"))
        .bind(scope.project)
        .bind(round_id)
        .bind(item_id)
        .fetch_all(&mut *db)
        .await?;
    let suggestions: Vec<Value> = advice_rows
        .into_iter()
        .map(|a| json!({"id": a.id, "created_at": a.created_at, "body": a.body}))
        .collect();
    let dismissed = dismissed_set(&row.dismissed);
    let adv = project_advice(
        &row.round_title,
        &row.target_id,
        &layout,
        &row.target_body,
        &suggestions,
        &dismissed,
    );
    let decision = project_decision(
        row.decision_body.as_ref(),
        row.decision_created_at.as_deref(),
        &row.target_body,
        row.published,
    );
    let follow_up = load_follow_up(db, scope, &row, decision.as_ref()).await?;
    Ok(assemble_detail(
        row,
        &layout,
        &cands,
        files,
        (adv, decision, follow_up),
    ))
}

fn assemble_detail(
    row: SingleItemRow,
    layout: &LayoutInfo,
    cands: &[Value],
    files: ItemFiles,
    (adv, decision, follow_up): (AdviceSummary, Option<MediaDecision>, Option<MediaFollowUp>),
) -> MediaItemDetail {
    let metadata = &row.target_body["metadata"];
    let summary = MediaItem {
        id: row.id,
        project_id: row.project_id,
        round_id: row.round_id,
        revision: row.revision,
        target_id: Some(row.target_id),
        title: clip_chars(&row.title, 512),
        order: row.item_order.to_string(),
        disposition: row.disposition,
        published: row.published,
        ready: row.ready,
        metadata: layout.metadata_facts(metadata, None),
        group_path: Vec::new(),
        hint: hint_text(metadata),
        task: build_media_task(
            row.task_id,
            row.task_key,
            row.task_title,
            row.task_status_name,
        ),
        review: adv.review,
        advice_count: adv.advice_count,
        advised_candidates: adv.advised_candidates,
        originals: files.originals,
        missing: files.missing,
        texts: project_texts(cands, layout, None),
        decision,
    };
    MediaItemDetail {
        summary,
        advice: adv.advice,
        follow_up,
    }
}

async fn load_follow_up(
    db: &mut PgConnection,
    scope: &MediaScope<'_>,
    row: &SingleItemRow,
    decision: Option<&MediaDecision>,
) -> Result<Option<MediaFollowUp>, Error> {
    let eligible = decision.is_some_and(|d| {
        d.current && matches!(d.disposition.as_str(), "changes_requested" | "needs_look")
    });
    let decision_id = eligible
        .then_some(row.decision_id.as_deref())
        .flatten()
        .unwrap_or("");
    let found: Option<FollowUpRow> = sqlx::query_as(include_str!("sql/item_follow_up.sql"))
        .bind(scope.project)
        .bind(&row.id)
        .bind(decision_id)
        .fetch_optional(&mut *db)
        .await?;
    let Some(link) = found else {
        return Ok(None);
    };
    if link.kind == "ticket" {
        if !scope.can_read_tickets {
            return Ok(None);
        }
        let task = build_media_task(
            link.task_id,
            link.task_key,
            link.task_title,
            link.task_status_name,
        );
        return Ok(task.map(|task| MediaFollowUp {
            kind: "ticket".into(),
            task: Some(task),
            reason: None,
        }));
    }
    Ok(Some(MediaFollowUp {
        kind: "worker_reason".into(),
        task: None,
        reason: link.reason.map(|r| clip_chars(&r, 16_000)),
    }))
}
